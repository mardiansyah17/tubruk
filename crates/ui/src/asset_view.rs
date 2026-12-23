//! Binary asset tab: images are shown directly (fit to the tab or zoomed, Ctrl+scroll to
//! zoom; decoded by [`PictureLoader`]), video and audio play inside the tab via [`platform::video::Player`] (video frames
//! drawn as `RenderImage`, audio played by the OS), Lottie animations (`.lottie`, or `.json`
//! whose contents are Lottie) are rendered by the `lottie` crate (ThorVG in a worker process) on the background executor
//! and played in a loop. SVG files open as text; their preview tab ([`AssetView::svg_preview`]) draws the editor's
//! contents on the same stage as images. Other files that aren't text get a card saying so.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Asset, Bounds, BoxShadow, ElementId, Rgba, Transformation, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla, ImageAssetLoader, KeyDownEvent, ParsedSvg, MouseButton,
    BackgroundExecutor, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, Render, RenderImage, Resource, ScrollEvent, ScrollHandle, SharedString, Size, Stateful, StyledImage, Subscription, SvgRenderer, SvgSize, Task,
    Window, canvas, div, img, point, prelude::*, px, rgba,
};
use platform::audio::{Source, Tap};
use platform::video::{Player, Status};
use theme::Theme;

use crate::anim;
use crate::editor_view::EditorView;
use crate::icons::{self, Icon, icon};
use crate::media::{BANDS, ember_track, flicker, glow_shadow, spectrum, spectrum_levels};

/// Asset kinds opened as an [`AssetView`] tab, not a text editor.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    Image,
    Media,
    Lottie,
    /// Preview of an SVG document open in an editor; never returned by [`kind`].
    Svg,
    /// Not text and not something we can show: a card instead of an editor.
    Binary,
}

/// Asks the workspace to open this tab's file as text (Lottie JSON to be edited).
pub(crate) struct OpenAsText;

impl EventEmitter<OpenAsText> for AssetView {}

/// Files for the OS player. Some only play with a codec installed on the machine (MPEG-2, HEVC) or on
/// macOS (AIFF, CAF); otherwise the tab says the format isn't supported.
const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "qt", "webm", "mkv", "mk3d", "avi", "divx", "xvid", "wmv", "asf", "flv", "f4v", "gifv", "3gp", "3g2", "ogv", "ogm", "ogx", "ismv", "m2ts", "m2t", "tp", "trp", "mpg", "mpeg", "mpe",
    "m1v", "m2v", "m2p", "mpv", "vob", "mp3", "mp2", "mpa", "wav", "wave", "rf64", "ogg", "oga", "opus", "weba", "flac", "m4a", "m4b", "m4p", "m4r", "alac", "mka", "aac", "adts", "wma", "amr", "dts", "ac3", "eac3",
    "ec3", "aif", "aiff", "aifc", "caf", "au",
];

/// TypeScript or an MPEG transport stream, depending on the contents.
const TS_EXTENSIONS: &[&str] = &["ts", "mts"];

/// Image formats beyond GPUI's: other names for the same formats, and formats read by the OS codecs.
const IMAGE_EXTENSIONS: &[&str] = &["apng", "jpe", "jfif", "jif", "pjpeg", "pjp", "jps", "mpo", "dib", "rle", "ptif", "pnm", "cur", "avifs", "heic", "heif", "hif", "jxr", "wdp", "hdp", "jxl"];

/// Camera RAW. Most are TIFF containers whose first image is a small preview, so the OS codec goes first.
const RAW_EXTENSIONS: &[&str] = &["dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "sr2", "srf", "orf", "rw2", "raf", "pef", "srw", "erf", "kdc", "dcr", "mrw", "3fr", "mef", "iiq", "rwl"];

/// Truevision TGA has no signature, only the extension tells.
const TGA_EXTENSIONS: &[&str] = &["tga", "icb", "vda", "vst", "targa"];

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Asset kind from the file extension; `None` = opened as text. SVG stays text (like VS Code),
/// since it is usually edited.
pub(crate) fn kind(path: &Path) -> Option<Kind> {
    let ext = extension(path);
    let is = |list: &[&str]| list.contains(&ext.as_str());
    if ext != "svg" && is(gpui::Img::extensions()) {
        Some(Kind::Image)
    } else if is(IMAGE_EXTENSIONS) || is(RAW_EXTENSIONS) || is(TGA_EXTENSIONS) {
        (!is_text(&head(path))).then_some(Kind::Image)
    } else if is(MEDIA_EXTENSIONS) {
        (!is_text(&head(path))).then_some(Kind::Media)
    } else if is(TS_EXTENSIONS) && is_transport_stream(&head(path)) {
        Some(Kind::Media)
    } else if ext == "lottie" || ext == "json" && is_lottie_json(path) {
        Some(Kind::Lottie)
    } else {
        None
    }
}

/// Checks the start of a `.json` file's contents; plain JSON is still opened as text.
fn is_lottie_json(path: &Path) -> bool {
    lottie::looks_like_lottie(&String::from_utf8_lossy(&head(path)))
}

/// The first 2 KB of a file; empty if it can't be read.
fn head(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(2048).read_to_end(&mut head)).ok();
    head
}

/// Larger files aren't opened as text.
const MAX_TEXT: u64 = 512 << 20;

/// Whether the file can be read into an editor. Looks at its start only: reading all of a disk image or a
/// database to find out would freeze the window and could run out of memory.
pub(crate) fn opens_as_text(path: &Path) -> bool {
    let head = head(path);
    (head.is_empty() || is_text(&head)) && std::fs::metadata(path).is_ok_and(|m| m.len() <= MAX_TEXT)
}

/// Some extensions are shared with text formats (`.dts` is also a device tree source, `.rle` a Life
/// pattern), and Git LFS leaves text pointers in place of media files.
fn is_text(head: &[u8]) -> bool {
    // An error without a length is a character cut off by the end of `head`.
    !head.is_empty() && !head.contains(&0) && std::str::from_utf8(head).map_or_else(|e| e.error_len().is_none(), |_| true)
}

/// MPEG-TS packets start with `G` every 188 bytes (192 with timestamps in front, as in AVCHD).
fn is_transport_stream(head: &[u8]) -> bool {
    [(0, 188), (4, 192)].iter().any(|&(start, packet)| (0..4).all(|i| head.get(start + i * packet) == Some(&0x47)))
}

/// Side limit of a GPU texture; larger images are scaled down to it, otherwise they aren't drawn at all.
const MAX_SIDE: u32 = 16384;

/// Decoded image of an image tab.
#[derive(Clone)]
struct Picture {
    image: Arc<RenderImage>,
    /// Size of the file's image in pixels (`image` may be scaled down, see [`MAX_SIDE`]).
    size: (f32, f32),
    /// The file's bytes when it is an animation; played by [`AnimatedImage`].
    animation: Option<Arc<[u8]>>,
}

/// Frames of a GIF, animated WebP or APNG, decoded one by one; `None` = a still image.
fn animation_frames(bytes: &[u8]) -> Option<image::Frames<'_>> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    use image::{AnimationDecoder, ImageFormat};
    let reader = std::io::Cursor::new(bytes);
    match image::guess_format(bytes).ok()? {
        ImageFormat::Gif => Some(GifDecoder::new(reader).ok()?.into_frames()),
        ImageFormat::WebP => Some(WebPDecoder::new(reader).ok()?).filter(|d| d.has_animation()).map(|d| d.into_frames()),
        ImageFormat::Png => Some(PngDecoder::new(reader).ok()?).filter(|d| d.is_apng().unwrap_or(false)).and_then(|d| d.apng().ok()).map(|d| d.into_frames()),
        _ => None,
    }
}

fn render_image(frame: image::Frame) -> Arc<RenderImage> {
    let mut pixels = frame.into_buffer();
    pixels.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
}

/// First frame of an animation with at least two frames. GPUI's own decoder keeps every frame in
/// memory (a 700 KB GIF can take 600 MB), so animations never go through it.
fn animated_picture(bytes: Vec<u8>) -> Option<Picture> {
    let mut frames = animation_frames(&bytes)?;
    let first = frames.next()?.ok()?;
    frames.next()?.ok()?;
    drop(frames);
    let (w, h) = first.buffer().dimensions();
    let mut picture = fit_texture(render_image(first), MAX_SIDE)?;
    picture.animation = (w <= MAX_SIDE && h <= MAX_SIDE).then(|| bytes.into());
    Some(picture)
}

/// A playing animation. Its thread decodes in a loop and waits as soon as two frames are ready, so memory
/// doesn't depend on the length and a hidden tab, which takes no frames, costs nothing.
struct AnimatedImage {
    frames: mpsc::Receiver<(Arc<RenderImage>, Duration)>,
    frame: Option<Arc<RenderImage>>,
    /// When the next frame is shown.
    due: Instant,
    /// The next frame is already scheduled.
    scheduled: bool,
}

impl AnimatedImage {
    fn new(bytes: Arc<[u8]>) -> Self {
        let (tx, frames) = mpsc::sync_channel(2);
        let decode = move || {
            loop {
                let mut empty = true;
                for frame in animation_frames(&bytes).into_iter().flatten().map_while(Result::ok) {
                    let delay = frame_delay(frame.delay().into());
                    if tx.send((render_image(frame), delay)).is_err() {
                        return;
                    }
                    empty = false;
                }
                if empty {
                    return;
                }
            }
        };
        // Without a thread the first frame stays.
        std::thread::Builder::new().name("animation".into()).spawn(decode).ok();
        Self { frames, frame: None, due: Instant::now(), scheduled: false }
    }
}

/// Like browsers: frames without a usable delay are shown for 100 ms.
fn frame_delay(delay: Duration) -> Duration {
    if delay < Duration::from_millis(20) { Duration::from_millis(100) } else { delay }
}

/// Reads an image file with GPUI's decoders, falling back to TGA and the OS codecs.
enum PictureLoader {}

impl Asset for PictureLoader {
    type Source = Arc<Path>;
    type Output = Result<Picture, SharedString>;

    fn load(path: Arc<Path>, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let gpui = ImageAssetLoader::load(Resource::Path(path.clone()), cx);
        async move {
            let ext = extension(&path);
            let is = |list: &[&str]| list.contains(&ext.as_str());
            if is(&["gif", "webp", "png", "apng"])
                && let Some(picture) = std::fs::read(&path).ok().and_then(animated_picture)
            {
                return Ok(picture);
            }
            let image = if is(TGA_EXTENSIONS) {
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Tga).map_err(|e| e.to_string())?;
                render_image(image::Frame::new(image.into_rgba8()))
            } else if is(RAW_EXTENSIONS) {
                match os_decode(&path) {
                    Ok(image) => image,
                    Err(e) => gpui.await.map_err(|_| e)?,
                }
            } else {
                match gpui.await {
                    Ok(image) => image,
                    Err(_) => os_decode(&path)?,
                }
            };
            fit_texture(image, MAX_SIDE).ok_or_else(|| "The image is empty".into())
        }
    }
}

fn os_decode(path: &Path) -> Result<Arc<RenderImage>, String> {
    let platform::image::Image { width, height, bgra } = platform::image::decode(path)?;
    let buffer = image::RgbaImage::from_raw(width, height, bgra).ok_or("Failed to decode image")?;
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Scale `image` down when a side is over `max`; `None` = no pixels.
fn fit_texture(image: Arc<RenderImage>, max: u32) -> Option<Picture> {
    if image.frame_count() == 0 {
        return None;
    }
    let size = image.size(0);
    let (w, h) = (size.width.0 as u32, size.height.0 as u32);
    if w == 0 || h == 0 {
        return None;
    }
    let size = (w as f32, h as f32);
    if w <= max && h <= max {
        return Some(Picture { image, size, animation: None });
    }
    let scale = max as f32 / w.max(h) as f32;
    let side = |n: u32| ((n as f32 * scale).round() as u32).clamp(1, max);
    let full = image::RgbaImage::from_raw(w, h, image.as_bytes(0)?.to_vec())?;
    let small = image::imageops::thumbnail(&full, side(w), side(h));
    Some(Picture { image: Arc::new(RenderImage::new(vec![image::Frame::new(small)])), size, animation: None })
}

/// The tab's Lottie animation: played in a loop, frames rendered at the size of the tab area.
struct LottiePlayer {
    anim: Result<Arc<lottie::Animation>, String>,
    playing: bool,
    /// Composition frame currently shown (fractional, so motion is smooth beyond the animation frame rate).
    frame: f32,
    /// Playback clock: frame `anchor.1` at time `anchor.0`; following frames are computed from here.
    anchor: (Instant, f32),
    /// Bumped on every play/pause/seek, so frames rendered for an old schedule are discarded.
    epoch: u64,
    /// Last time this tab was drawn; a tab that isn't drawn doesn't render frames.
    drawn: Instant,
    image: Option<Arc<RenderImage>>,
    bar: Rc<Cell<Bounds<Pixels>>>,
    _task: Task<()>,
}

/// Display interval between Lottie frames (60 Hz).
const FRAME: Duration = Duration::from_millis(16);

/// What the Lottie player currently needs to render.
struct Plan {
    anim: Arc<lottie::Animation>,
    size: (u32, u32),
    epoch: u64,
    anchor: (Instant, f32),
    playing: bool,
}

/// A frame being rendered in the background, shown at `due`.
struct Job {
    epoch: u64,
    size: (u32, u32),
    frame: f32,
    due: Instant,
    task: Task<(Result<Vec<u8>, String>, Duration)>,
}

impl Job {
    fn spawn(executor: &BackgroundExecutor, plan: &Plan, frame: f32, due: Instant) -> Self {
        let (anim, (w, h)) = (plan.anim.clone(), plan.size);
        let task = executor.spawn(async move {
            let start = Instant::now();
            (anim.render(frame, w, h), start.elapsed())
        });
        Self { epoch: plan.epoch, size: plan.size, frame, due, task }
    }
}

/// Lottie frames sent ahead for rendering: one per ThorVG worker (`lottie::workers`)
/// plus one queued. More only makes GPUI background threads wait their turn.
fn ahead() -> usize {
    lottie::workers() + 1
}

impl LottiePlayer {
    /// Start the playback clock from `frame` now and discard frames rendered for an old schedule.
    fn restart(&mut self, frame: f32) {
        self.frame = frame;
        self.anchor = (Instant::now(), frame);
        self.epoch += 1;
    }
}

/// The tab's video/audio player, with the last state already read by the UI.
struct Playback {
    player: Player,
    status: Status,
    /// Last video frame; the old one is evicted from the GPU atlas when replaced.
    frame: Option<Arc<RenderImage>>,
    muted: bool,
    /// Volume 0..1 (slider in the control bar).
    volume: f32,
    /// Volume slider position at the last frame.
    volume_bar: Rc<Cell<Bounds<Pixels>>>,
    /// Timeline bar position at the last frame, for turning clicks into time.
    bar: Rc<Cell<Bounds<Pixels>>>,
    /// Audio tap of the editor process for the audio file spectrum; only alive while playing.
    tap: Option<Tap>,
    _poll: Task<()>,
}

/// Largest SVG raster in pixels (64 MB).
const MAX_SVG_PIXELS: f32 = 16. * 1024. * 1024.;

/// Wait for a pause in typing or zooming before an SVG that is already shown is drawn again.
pub(crate) const SVG_PAUSE: Duration = Duration::from_millis(80);

/// An SVG drawn from the contents of an editor.
struct SvgPreview {
    source: Entity<EditorView>,
    /// Document version and scale of the last attempt; anything else on render starts a new one.
    drawn: Option<(u64, f32)>,
    /// Parsed document and its size, kept so zooming doesn't parse again.
    parsed: Option<(u64, Arc<ParsedSvg>, (f32, f32))>,
    /// Why the current contents can't be drawn; the last good picture stays.
    error: Option<SharedString>,
    /// The attempt in progress, one at a time.
    task: Option<Task<()>>,
    _observe: Subscription,
}

/// Raster scale of an SVG of `dims` shown at `scale` (device pixels per unit), within the texture and memory limits.
// ponytail: the whole document is one texture, so it softens when zoomed far in; draw only the visible part if that matters.
pub(crate) fn svg_scale(dims: (f32, f32), scale: f32) -> f32 {
    scale.min(8192. / dims.0.max(dims.1)).min((MAX_SVG_PIXELS / (dims.0 * dims.1)).sqrt())
}

pub(crate) type SvgDrawing = (Arc<ParsedSvg>, (f32, f32), f32, Arc<RenderImage>);

/// Parse `text` (unless `parsed` is given) and draw it at the scale `shown_at` returns for its size, on a thread of
/// its own: usvg and resvg recurse per nesting level (up to 1024), which overflows the stack of a pool thread.
pub(crate) fn draw_svg(renderer: SvgRenderer, parsed: Option<(Arc<ParsedSvg>, (f32, f32))>, text: String, shown_at: impl FnOnce((f32, f32)) -> f32 + Send + 'static) -> impl Future<Output = Result<SvgDrawing, String>> {
    let draw = move || {
        let (parsed, dims) = match parsed {
            Some(parsed) => parsed,
            None => {
                let size = usvg::Tree::from_str(&text, &usvg::Options::default()).map_err(|e| e.to_string())?.size();
                (Arc::new(renderer.parse_svg(text.as_bytes()).map_err(|e| e.to_string())?), (size.width(), size.height()))
            }
        };
        let scale = svg_scale(dims, shown_at(dims));
        let side = |s: f32| gpui::DevicePixels((s * scale).round().max(1.) as i32);
        let image = renderer.render_parsed(&parsed, SvgSize::ExactSize(gpui::size(side(dims.0), side(dims.1)))).map_err(|e| e.to_string())?;
        Ok((parsed, dims, scale, image))
    };
    let (done, result) = futures::channel::oneshot::channel();
    let thread = std::thread::Builder::new().name("svg".into()).stack_size(64 << 20).spawn(move || done.send(draw()).ok());
    async move {
        thread.map_err(|e| e.to_string())?;
        result.await.unwrap_or_else(|_| Err("This SVG could not be drawn".into()))
    }
}

pub(crate) struct AssetView {
    path: PathBuf,
    kind: Kind,
    /// File size in bytes (read when opened).
    bytes: Option<u64>,
    /// Image scale; `None` = fit to the tab (not enlarged beyond the original size).
    zoom: Option<f32>,
    /// Image size in pixels, once loaded. Kept here because event handlers may not touch the asset
    /// cache: `Window::use_asset` panics outside rendering.
    native: Option<(f32, f32)>,
    /// Image drawn by the last render, still held by the GPU.
    shown: Option<Arc<RenderImage>>,
    animation: Option<AnimatedImage>,
    /// When this tab was last rendered.
    pub(crate) drawn: Instant,
    /// Scroll position of a zoomed image.
    scroll: ScrollHandle,
    /// Image area size at the last frame, for computing the "fit" scale.
    area: Rc<Cell<Size<gpui::Pixels>>>,
    playback: Option<Playback>,
    lottie: Option<LottiePlayer>,
    svg: Option<SvgPreview>,
    /// Stage backdrop for images and Lottie.
    backdrop: Backdrop,
    theme: Theme,
    focus: FocusHandle,
}

impl AssetView {
    pub(crate) fn new(path: PathBuf, kind: Kind, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Drop the old image cache, so a file changed on disk shows its latest version when reopened.
        cx.remove_asset::<PictureLoader>(&path.as_path().into());
        cx.on_release(|this, cx| this.unload(cx)).detach();
        let bytes = std::fs::metadata(&path).ok().map(|m| m.len());
        let playback = (kind == Kind::Media).then(|| Playback {
            player: Player::open(&path),
            status: Status::default(),
            frame: None,
            muted: false,
            volume: 1.,
            volume_bar: Rc::default(),
            bar: Rc::default(),
            tap: None,
            // ponytail: 60 Hz polling while the tab is open (also while paused); replace with a signal from
            // the player thread if it shows up in CPU usage.
            _poll: cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                    if this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_err() {
                        break;
                    }
                }
            }),
        });
        let lottie = (kind == Kind::Lottie).then(|| {
            let anim = lottie::Animation::load(&path).map(Arc::new);
            let frame = anim.as_ref().map_or(0., |a| a.in_point);
            LottiePlayer {
                frame,
                anchor: (Instant::now(), frame),
                epoch: 0,
                drawn: Instant::now(),
                anim,
                playing: true,
                image: None,
                bar: Rc::default(),
                // Upcoming frames are rendered before their turn to show, each for its own
                // display schedule. ponytail: renders every 16 ms even above the animation's frame
                // rate; skip identical frames if CPU becomes a problem.
                _task: cx.spawn_in(window, async move |this, cx| {
                    let mut queue: VecDeque<Job> = VecDeque::new();
                    // Estimated render time of one frame (moving average).
                    let mut cost = FRAME;
                    // Still frame (paused) already shown: (epoch, size).
                    let mut still = None;
                    loop {
                        let Ok(plan) = this.update_in(cx, |this, window, _| this.lottie_plan(window)) else { break };
                        let Some(plan) = plan else {
                            queue.clear();
                            cx.background_executor().timer(FRAME).await;
                            continue;
                        };
                        queue.retain(|j| j.epoch == plan.epoch && j.size == plan.size);
                        let executor = cx.background_executor().clone();
                        let job = if plan.playing {
                            still = None;
                            let now = Instant::now();
                            while queue.len() < ahead() {
                                // Shown one FRAME after the previous frame, but not before its render
                                // is roughly done: if behind, the schedule jumps forward instead of piling up.
                                let due = queue.back().map_or(now, |j| j.due + FRAME).max(now + cost);
                                let (t0, f0) = plan.anchor;
                                let frame = wrap_frame(f0 + due.saturating_duration_since(t0).as_secs_f32() * plan.anim.frame_rate, plan.anim.in_point, plan.anim.out_point);
                                queue.push_back(Job::spawn(&executor, &plan, frame, due));
                            }
                            queue.pop_front().expect("queue was just filled")
                        } else {
                            queue.clear();
                            if still == Some((plan.epoch, plan.size)) {
                                cx.background_executor().timer(FRAME).await;
                                continue;
                            }
                            still = Some((plan.epoch, plan.size));
                            Job::spawn(&executor, &plan, plan.anchor.1, Instant::now())
                        };
                        let (bgra, took) = job.task.await;
                        // Rise immediately, fall slowly: an estimate that is too small makes frames late.
                        cost = if took > cost { took } else { (cost * 7 + took) / 8 };
                        if let Some(rest) = job.due.checked_duration_since(Instant::now()) {
                            cx.background_executor().timer(rest).await;
                        }
                        let (epoch, frame, (w, h)) = (job.epoch, job.frame, job.size);
                        if this.update_in(cx, |this, window, cx| this.lottie_show(epoch, frame, bgra, w, h, window, cx)).is_err() {
                            break;
                        }
                    }
                }),
            }
        });
        Self { path, kind, bytes, zoom: None, native: None, shown: None, animation: None, drawn: Instant::now(), scroll: ScrollHandle::new(), area: Rc::default(), playback, lottie, svg: None, backdrop: Backdrop::Checker, theme: theme.clone(), focus: cx.focus_handle() }
    }

    /// Preview of the SVG in `source`, following its unsaved contents.
    pub(crate) fn svg_preview(source: &Entity<EditorView>, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = source.read(cx).editor.path().unwrap_or_default();
        let mut this = Self::new(path, Kind::Svg, theme, window, cx);
        this.set_source(source, cx);
        this
    }

    /// The editor an SVG preview is drawn from; may no longer have a tab (closed by the user).
    pub(crate) fn source(&self) -> Option<&Entity<EditorView>> {
        self.svg.as_ref().map(|s| &s.source)
    }

    /// Replace the source editor (another tab of the same document, when its source tab is closed).
    pub(crate) fn set_source(&mut self, source: &Entity<EditorView>, cx: &mut Context<Self>) {
        let _observe = cx.observe(source, |this, _, cx| this.refresh(cx));
        let old = self.svg.take();
        let (drawn, parsed, error) = old.map_or((None, None, None), |s| (s.drawn, s.parsed, s.error));
        self.svg = Some(SvgPreview { source: source.clone(), drawn, parsed, error, task: None, _observe });
        cx.notify();
    }

    /// Render again if the source document changed. Also called by the workspace when any editor changes, because
    /// typing in another split of the same document doesn't notify this source editor.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(svg) = &self.svg else { return };
        let editor = &svg.source.read(cx).editor;
        let path = editor.path().filter(|p| *p != self.path);
        if path.is_some() || svg.drawn.is_none_or(|(version, _)| version != editor.version()) {
            self.path = path.unwrap_or_else(|| self.path.clone());
            cx.notify();
        }
    }

    pub(crate) fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.theme = theme.clone();
        cx.notify();
    }

    /// Draw the SVG again in the background when its text or the scale it is shown at changed. Called on
    /// render, so a hidden tab does nothing.
    fn update_svg(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dpr = window.scale_factor();
        let Some(svg) = &self.svg else { return };
        let version = svg.source.read(cx).editor.version();
        let current = svg.drawn.is_some_and(|(v, scale)| v == version && (svg.error.is_some() || self.native.is_some_and(|d| svg_scale(d, self.scale(d) * dpr) == scale)));
        if current || svg.task.is_some() {
            return;
        }
        let pause = if self.shown.is_some() { SVG_PAUSE } else { Duration::ZERO };
        let task = cx.spawn_in(window, async move |this, cx| {
            if !pause.is_zero() {
                cx.background_executor().timer(pause).await;
            }
            let Ok(Some((version, job))) = this.update_in(cx, |this, window, cx| {
                let svg = this.svg.as_ref()?;
                let (zoom, area, dpr) = (this.zoom, this.area.get(), window.scale_factor());
                let view = svg.source.read(cx);
                let version = view.editor.version();
                let parsed = svg.parsed.clone().filter(|p| p.0 == version);
                let text = if parsed.is_none() { view.text() } else { String::new() };
                let scale = move |dims| zoom.unwrap_or_else(|| fit_scale(dims, (area.width.into(), area.height.into()))) * dpr;
                Some((version, draw_svg(cx.svg_renderer(), parsed.map(|(_, parsed, dims)| (parsed, dims)), text, scale)))
            }) else {
                return;
            };
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                let Some(svg) = &mut this.svg else { return };
                svg.task = None;
                match result {
                    Ok((parsed, dims, scale, image)) => {
                        svg.drawn = Some((version, scale));
                        svg.parsed = Some((version, parsed, dims));
                        svg.error = None;
                        this.native = Some(dims);
                        if let Some(old) = this.shown.replace(image) {
                            window.drop_image(old).ok();
                        }
                    }
                    Err(error) => {
                        svg.drawn = Some((version, 0.));
                        svg.error = Some(error.into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(svg) = &mut self.svg {
            svg.task = Some(task);
        }
    }

    /// Memory of the decoded image, zero when none is loaded.
    pub(crate) fn image_bytes(&self) -> usize {
        self.shown.as_ref().map_or(0, |i| i.size(0).width.0 as usize * i.size(0).height.0 as usize * 4)
    }

    /// Free the decoded image and everything on the GPU; the next render loads the image again. GPUI keeps
    /// both until told otherwise (a 24 MP photo is 96 MB each).
    pub(crate) fn unload(&mut self, cx: &mut App) {
        cx.remove_asset::<PictureLoader>(&self.path.as_path().into());
        let frames = [self.shown.take(), self.animation.take().and_then(|a| a.frame), self.playback.as_mut().and_then(|p| p.frame.take()), self.lottie.as_mut().and_then(|l| l.image.take())];
        for image in frames.into_iter().flatten() {
            cx.drop_image(image, None);
        }
        if let Some(svg) = &mut self.svg {
            (svg.drawn, svg.parsed, svg.task) = (None, None, None);
        }
    }

    /// Show the next frame of the animation when it is due. Called on render, so a tab that isn't drawn stops.
    fn schedule_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(animation) = &mut self.animation else { return };
        if std::mem::replace(&mut animation.scheduled, true) {
            return;
        }
        let wait = animation.due.saturating_duration_since(Instant::now());
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            while let Ok(false) = this.update_in(cx, |this, window, cx| this.next_frame(window, cx)) {
                cx.background_executor().timer(Duration::from_millis(5)).await;
            }
        })
        .detach();
    }

    /// `false` = the frame isn't decoded yet.
    fn next_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(animation) = &mut self.animation else { return true };
        let (frame, delay) = match animation.frames.try_recv() {
            Ok(next) => next,
            Err(e) => return e == mpsc::TryRecvError::Disconnected,
        };
        if let Some(old) = animation.frame.replace(frame) {
            window.drop_image(old).ok();
        }
        animation.due = (animation.due + delay).max(Instant::now());
        animation.scheduled = false;
        cx.notify();
        true
    }

    /// Player state for the render loop; `None` = nothing needs rendering (animation failed
    /// to open, or playing but the tab isn't drawn).
    fn lottie_plan(&self, window: &Window) -> Option<Plan> {
        let area = self.area.get();
        let scale = window.scale_factor();
        let lt = self.lottie.as_ref()?;
        let anim = lt.anim.as_ref().ok()?.clone();
        if lt.playing && lt.drawn.elapsed() > FRAME * 15 {
            return None;
        }
        let (aw, ah): (f32, f32) = (area.width.into(), area.height.into());
        let size = lottie_size((anim.width, anim.height), (aw * scale, ah * scale));
        Some(Plan { anim, size, epoch: lt.epoch, anchor: lt.anchor, playing: lt.playing })
    }

    #[allow(clippy::too_many_arguments)]
    fn lottie_show(&mut self, epoch: u64, frame: f32, bgra: Result<Vec<u8>, String>, w: u32, h: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lt) = &mut self.lottie else { return };
        if lt.epoch != epoch {
            return;
        }
        lt.frame = frame;
        // A render error (animation rejected by ThorVG, or its worker crashed) stops the player and
        // shows in the tab; reopen the file to try again.
        let bgra = match bgra {
            Ok(bgra) => bgra,
            Err(error) => {
                lt.anim = Err(error);
                cx.notify();
                return;
            }
        };
        if let Some(buffer) = image::RgbaImage::from_raw(w, h, bgra) {
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
            if let Some(old) = lt.image.replace(image) {
                window.drop_image(old).ok();
            }
        }
        cx.notify();
    }

    /// Jump to the frame under the mouse on the Lottie timeline.
    fn lottie_seek(&mut self, position: Point<Pixels>) {
        let Some(lt) = &mut self.lottie else { return };
        let Ok(anim) = &lt.anim else { return };
        if let Some(f) = fraction_at(lt.bar.get(), position.x) {
            let frame = wrap_frame(anim.in_point + f * (anim.out_point - anim.in_point), anim.in_point, anim.out_point);
            lt.restart(frame);
        }
    }

    /// Step forward/back one frame and stop, for inspecting the animation frame by frame.
    fn lottie_step(&mut self, frames: f32, cx: &mut Context<Self>) {
        let Some(lt) = &mut self.lottie else { return };
        let Ok(anim) = &lt.anim else { return };
        lt.playing = false;
        let frame = wrap_frame(lt.frame.floor() + frames, anim.in_point, anim.out_point);
        lt.restart(frame);
        cx.notify();
    }

    /// Fetch status and new frames from the player thread.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pb) = &mut self.playback else { return };
        let status = pb.player.status();
        let mut changed = status != pb.status;
        // Only audio files show a spectrum; its source is Tubruk's own sound (all media tabs
        // currently playing, not other apps).
        let listen = status.playing && status.video.is_none() && !cx.reduce_motion();
        if listen != pb.tap.is_some() {
            pb.tap = listen.then(|| Tap::new(Source::ThisProcess, BANDS));
        }
        pb.status = status;
        if let Some(frame) = pb.player.take_frame()
            && let Some(buffer) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)
        {
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
            if let Some(old) = pb.frame.replace(image) {
                window.drop_image(old).ok();
            }
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(lt) = &mut self.lottie {
            lt.playing = !lt.playing;
            lt.restart(lt.frame);
            return cx.notify();
        }
        let Some(pb) = &self.playback else { return };
        if pb.status.playing { pb.player.pause() } else { pb.player.play() }
        cx.notify();
    }

    /// Jump to the time under mouse `x` on the timeline bar.
    fn seek_to(&mut self, position: Point<Pixels>) {
        let Some(pb) = &self.playback else { return };
        let Some(duration) = pb.status.duration else { return };
        if let Some(f) = fraction_at(pb.bar.get(), position.x) {
            pb.player.seek(duration.mul_f32(f));
        }
    }

    /// Set the volume from mouse position `x` on the volume slider; moving the slider also cancels mute.
    fn volume_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(pb) = &mut self.playback else { return };
        let Some(f) = fraction_at(pb.volume_bar.get(), position.x) else { return };
        pb.volume = f;
        pb.player.set_volume(f as f64);
        if pb.muted {
            pb.muted = false;
            pb.player.set_muted(false);
        }
        cx.notify();
    }

    /// Shift the position by `secs` seconds (negative = backward).
    fn skip(&mut self, secs: f32) {
        let Some(pb) = &self.playback else { return };
        let to = pb.status.position.as_secs_f32() + secs;
        pb.player.seek(Duration::from_secs_f32(to.clamp(0., pb.status.duration.map_or(0., |d| d.as_secs_f32()))));
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn file_name(&self) -> SharedString {
        self.path.file_name().map_or_else(|| "Untitled".into(), |n| n.to_string_lossy().to_string().into())
    }

    /// Tab title.
    pub(crate) fn title(&self) -> SharedString {
        if self.svg.is_some() { format!("Preview {}", self.file_name()).into() } else { self.file_name() }
    }

    fn color(&self, key: &str) -> Hsla {
        rgba(self.theme.color(key)).into()
    }

    /// The scale currently shown: manual zoom, or the "fit" scale from the area size.
    fn scale(&self, dims: (f32, f32)) -> f32 {
        self.zoom.unwrap_or_else(|| {
            let area = self.area.get();
            fit_scale(dims, (area.width.into(), area.height.into()))
        })
    }

    /// Thin outlined text button in the header (secondary action).
    fn button(&self, id: &'static str, label: impl Into<SharedString>, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &Context<Self>) -> Stateful<Div> {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex_none()
            .h(px(26.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(self.color("widget.border"))
            .text_size(px(12.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(label.into())
            .on_click(cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.notify();
            }))
    }

    /// Square icon button in the dock.
    fn icon_button(&self, id: &'static str, glyph: Icon, tip: &str) -> Stateful<Div> {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex_none()
            .size(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .tooltip(self.tip(tip))
            .child(icon(glyph, 16., self.color("editor.foreground")))
    }

    /// Round orange play/pause button: the only element that stands out in the dock. Its icon "pops" when
    /// switching; while playing it glows, pulses, and emits a pulse ring.
    fn play_button(&self, playing: bool, t: f32, cx: &Context<Self>) -> Stateful<Div> {
        let (accent, glow) = (self.raw("tubruk.media.accent"), self.raw("tubruk.media.glow"));
        let reduce = cx.reduce_motion();
        let live = playing && !reduce;
        let glyph = icon(if playing { Icon::Pause } else { Icon::Play }, 16., self.color("tubruk.media.accentForeground"));
        let glyph = if reduce {
            glyph.into_any_element()
        } else {
            glyph
                .with_animation(
                    ElementId::Name(format!("asset-play-pop-{playing}").into()),
                    Animation::new(Duration::from_millis(300)).with_easing(anim::ease_out_back),
                    |svg, t| svg.with_transformation(Transformation::scale(gpui::size(0.55 + 0.45 * t, 0.55 + 0.45 * t))),
                )
                .into_any_element()
        };
        div()
            .id("asset-play")
            .relative()
            .flex_none()
            .size(px(PLAY))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(accent)
            .shadow(vec![glow_shadow(accent, if live { 10. + 6. * flicker(t) } else { 6. }, 0.45)])
            .cursor_pointer()
            .hover(move |s| s.bg(glow))
            .active(|s| s.opacity(0.8))
            .tooltip(self.tip("Play/Pause (Space)"))
            .when(live, |d| d.children(pulse_rings(PLAY, 20., accent, t)))
            .child(glyph)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx)))
    }

    /// Theme color as `Rgba` (for glows and gradients).
    fn raw(&self, key: &str) -> Rgba {
        rgba(self.theme.color(key))
    }

    fn tip(&self, text: &str) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        crate::workspace::tooltip(text.to_string().into(), platform::default_ui_font().into(), &self.theme)
    }

    /// Top strip: icon + file name, asset kind, technical facts, then actions on the right.
    fn header(&self, kind: &str, facts: Vec<String>, actions: Vec<AnyElement>) -> Div {
        let muted = self.color("descriptionForeground");
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(46.))
            .px(px(16.))
            .child(icons::file_icon(&self.path).element(16.))
            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(self.file_name()))
            .child(
                div()
                    .flex_none()
                    .px(px(7.))
                    .py(px(1.))
                    .rounded_full()
                    .text_size(px(11.))
                    .bg(self.color("tubruk.media.accent").opacity(0.16))
                    .text_color(self.color("tubruk.media.accent"))
                    .child(kind.to_string()),
            )
            .children(facts.into_iter().map(move |f| div().flex_none().ml(px(4.)).text_size(px(12.)).text_color(muted).child(f)))
            .child(div().flex_1())
            .children(actions)
    }

    /// Stage backdrop choice: checkerboard, dark, light (to inspect the asset on both backgrounds).
    fn backdrop_picker(&self, cx: &Context<Self>) -> AnyElement {
        let ring = self.color("tubruk.media.accent");
        let border = self.color("widget.border");
        let (base, alt) = (self.color("editorWidget.background"), self.color("scrollbarSlider.activeBackground"));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .children(Backdrop::ALL.into_iter().enumerate().map(|(i, b)| {
                let (left, right) = match b {
                    Backdrop::Checker => (base, alt),
                    Backdrop::Dark => (DARK.into(), DARK.into()),
                    Backdrop::Light => (LIGHT.into(), LIGHT.into()),
                };
                let half = |c: Hsla| div().w(px(7.)).h_full().bg(c);
                div()
                    .id(("asset-backdrop", i))
                    .p(px(2.))
                    .rounded_full()
                    .border_2()
                    .border_color(if self.backdrop == b { ring } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .tooltip(self.tip(b.label()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.backdrop = b;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .size(px(16.))
                            .rounded_full()
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(half(left).rounded_l_full())
                            .child(half(right).rounded_r_full()),
                    )
            }))
            .into_any_element()
    }

    /// Asset plane of size `w`×`h` on the stage backdrop, with a canvas border.
    fn stage_box(&self, w: f32, h: f32, backdrop: Option<Backdrop>, content: AnyElement) -> Div {
        let (base, alt) = (self.color("editorWidget.background"), self.color("scrollbarSlider.background"));
        div()
            .relative()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .shadow(vec![BoxShadow { color: self.color("widget.shadow"), offset: point(px(0.), px(8.)), blur_radius: px(28.), spread_radius: px(-6.), inset: false }])
            .when_some(backdrop, |d, backdrop| {
                d.child(canvas(|_, _, _| {}, move |bounds, _, window, _| paint_backdrop(bounds, backdrop, base, alt, window)).absolute().size_full())
            })
            .when(backdrop.is_none(), |d| d.bg(gpui::black()))
            .child(content)
            .child(div().absolute().top(px(-1.)).left(px(-1.)).right(px(-1.)).bottom(px(-1.)).border_1().border_color(self.color("widget.border")))
    }

    /// Center area where the asset is placed; its size is recorded into `area` to compute the "fit" scale.
    fn stage(&self, content: impl IntoElement) -> Div {
        let area = self.area.clone();
        div().flex_1().min_h_0().min_w_0().px(px(28.)).pt(px(8.)).pb(px(12.)).flex().child(
            // `min_w_0`/`min_h_0`: without them the area grows with its contents, then contents
            // measured from the area grow again (the animation widens out of the tab).
            div()
                .relative()
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .child(canvas(move |bounds, _, _| area.set(bounds.size), |_, _, _, _| {}).absolute().size_full())
                .child(content),
        )
    }

    /// Floating control dock under the stage; `wide` = as wide as possible (players with a timeline).
    /// When the tab opens the dock rises from below while appearing.
    fn dock(&self, wide: bool, items: Vec<AnyElement>, reduce: bool) -> Div {
        div().flex().flex_none().justify_center().px(px(24.)).pb(px(18.)).child(enter(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(52.))
                .px(px(8.))
                .rounded(px(16.))
                .bg(self.color("editorWidget.background"))
                .border_1()
                .border_color(self.color("widget.border"))
                .shadow(vec![BoxShadow { color: self.color("widget.shadow"), offset: point(px(0.), px(10.)), blur_radius: px(30.), spread_radius: px(-8.), inset: false }])
                .when(wide, |d| d.w_full().max_w(px(780.)))
                .children(items),
            "asset-dock-in",
            18.,
            620,
            reduce,
        ))
    }

    /// Ember timeline (same as the Now Playing card): glows and sparks while `live`;
    /// `on_seek` receives the mouse position (click and drag).
    #[allow(clippy::too_many_arguments)]
    fn timeline(&self, id: &'static str, bar: Rc<Cell<Bounds<Pixels>>>, fraction: f32, live: bool, t: f32, on_seek: fn(&mut Self, Point<Pixels>, &mut Context<Self>), cx: &Context<Self>) -> Stateful<Div> {
        slider(id, bar, ember_track(&self.theme, fraction, t, live))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                on_seek(this, e.position, cx);
                cx.stop_propagation();
            }))
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(MouseButton::Left) {
                    on_seek(this, e.position, cx);
                }
            }))
    }

    /// Small time/number label in the dock, fixed width so the timeline doesn't shift when the number changes.
    fn readout(&self, text: String, width: f32, right: bool) -> AnyElement {
        div()
            .flex_none()
            .w(px(width))
            .when(right, |d| d.text_right())
            .text_size(px(12.))
            .text_color(self.color("descriptionForeground"))
            .child(text)
            .into_any_element()
    }

    fn divider(&self) -> AnyElement {
        div().flex_none().w(px(1.)).h(px(20.)).mx(px(4.)).bg(self.color("widget.border")).into_any_element()
    }

    /// Center card for failure states (corrupt file, unsupported format).
    fn failure(&self, error: &str, action: Option<AnyElement>) -> Div {
        let muted = self.color("descriptionForeground");
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .size(px(72.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(self.color("editorWidget.background"))
                    .border_1()
                    .border_color(self.color("widget.border"))
                    .child(icon(Icon::Warning, 30., muted)),
            )
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(self.file_name()))
            .child(div().max_w(px(480.)).text_center().text_color(muted).child(error.to_string()))
            .children(action)
    }

    fn open_button(&self, cx: &Context<Self>) -> AnyElement {
        self.button("asset-open", "Open in Default App", |this, cx| cx.open_with_system(&this.path), cx).into_any_element()
    }

    fn render_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let reduce = cx.reduce_motion();
        self.update_svg(window, cx);
        let error = self.svg.as_ref().and_then(|s| s.error.clone());
        let picture = if self.svg.is_some() {
            match (&self.shown, self.native, &error) {
                (Some(image), Some(size), _) => Some(Picture { image: image.clone(), size, animation: None }),
                (_, _, Some(error)) => return self.failure(error, None),
                _ => None,
            }
        } else {
            match window.use_asset::<PictureLoader>(&self.path.as_path().into(), cx) {
                Some(Err(error)) => return self.failure(&error, Some(self.open_button(cx))),
                Some(Ok(picture)) => Some(picture),
                None => None,
            }
        };
        let dims = picture.as_ref().map(|p| p.size);
        self.native = dims;
        self.shown = picture.as_ref().map(|p| p.image.clone());
        match picture.as_ref().and_then(|p| p.animation.clone()).filter(|_| !reduce) {
            Some(bytes) => {
                self.animation.get_or_insert_with(|| AnimatedImage::new(bytes));
                self.schedule_frame(window, cx);
            }
            None => self.animation = None,
        }
        let scale = dims.map(|d| self.scale(d));
        let area = self.area.clone();
        // At least as large as the area (the image sits in the center), and as large as the image: one that
        // sticks out of a centering box on the left can't be scrolled to.
        let (area_w, area_h): (f32, f32) = (area.get().width.into(), area.get().height.into());
        let (canvas_w, canvas_h) = dims.zip(scale).map_or((area_w, area_h), |((w, h), s)| (area_w.max(w * s), area_h.max(h * s)));
        let content = match (picture, scale) {
            (Some(Picture { image, size: (w, h), .. }), Some(s)) => {
                let image = self.animation.as_ref().and_then(|a| a.frame.clone()).unwrap_or(image);
                let picture = img(image).size_full().object_fit(ObjectFit::Fill).into_any_element();
                enter(self.stage_box(w * s, h * s, Some(self.backdrop), picture), "asset-stage-in", 14., 480, reduce)
            }
            _ => div().into_any_element(),
        };
        let mut facts = Vec::new();
        if let Some((w, h)) = dims {
            facts.push(format!("{w} × {h}"));
        }
        // The size on disk says nothing about unsaved contents.
        facts.extend(self.bytes.filter(|_| self.svg.is_none()).map(format_size));
        let (accent, active) = (self.color("tubruk.media.accent"), self.color("tubruk.media.accent").opacity(0.16));
        let mode = |this: &Self, id: &'static str, label: &'static str, on: bool, zoom: Option<f32>| {
            this.button(id, label, move |this, _| this.zoom = zoom, cx).border_color(gpui::transparent_black()).when(on, |d| d.bg(active).text_color(accent))
        };
        let fit = mode(self, "asset-fit", "Fit", self.zoom.is_none(), None);
        let actual = mode(self, "asset-actual", "1:1", self.zoom == Some(1.), Some(1.));
        let dock = self.dock(
            false,
            vec![
                self.icon_button("asset-zoom-out", Icon::Minus, &format!("Zoom Out ({}Scroll)", crate::secondary_prefix())).on_click(cx.listener(|this, _, _, cx| this.zoom_by(1. / 1.25, None, cx))).into_any_element(),
                self.readout(scale.map_or_else(String::new, |s| format!("{:.0}%", s * 100.)), 44., false).into_any_element(),
                self.icon_button("asset-zoom-in", Icon::Plus, &format!("Zoom In ({}Scroll)", crate::secondary_prefix())).on_click(cx.listener(|this, _, _, cx| this.zoom_by(1.25, None, cx))).into_any_element(),
                self.divider(),
                fit.into_any_element(),
                actual.into_any_element(),
            ],
            reduce,
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(enter(self.header(if self.svg.is_some() { "SVG" } else { "Image" }, facts, vec![self.backdrop_picker(cx)]), "asset-header-in", 0., 360, reduce))
            // The last good picture stays while the text is broken halfway through an edit.
            .children(error.map(|error| {
                let color = self.color("editorWarning.foreground");
                div().flex_none().flex().items_center().gap(px(6.)).px(px(16.)).pb(px(6.)).text_size(px(12.)).text_color(color).child(icon(Icon::Warning, 14., color)).child(div().min_w_0().truncate().child(error))
            }))
            .child(
                div().flex_1().min_h_0().px(px(28.)).pt(px(8.)).pb(px(12.)).child(
                    div()
                        .id("asset-image")
                        .relative()
                        .size_full()
                        .overflow_scroll()
                        .track_scroll(&self.scroll)
                        .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                            if !e.modifiers.secondary(cx) {
                                return;
                            }
                            let dy: f32 = e.delta.pixel_delta(px(20.)).y.into();
                            let factor = if dy > 0. { 1.1 } else if dy < 0. { 1. / 1.1 } else { return };
                            this.zoom_by(factor, Some(e.position), cx);
                            cx.stop_propagation();
                        }))
                        .child(canvas(move |bounds, _, _| area.set(bounds.size), |_, _, _, _| {}).absolute().size_full())
                        .child(div().when_else(self.zoom.is_none(), |d| d.size_full(), |d| d.w(px(canvas_w)).h(px(canvas_h))).flex().items_center().justify_center().child(content)),
                ),
            )
            .child(dock)
    }

    /// Multiply the scale currently shown (fit or manual) by `factor`, keeping the image point under
    /// `anchor` (window coordinates; `None` = center of the area) in place.
    fn zoom_by(&mut self, factor: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let Some(dims) = self.native else { return };
        let old = self.scale(dims);
        let new = (old * factor).clamp(0.05, 32.);
        self.zoom = Some(new);
        let (view, offset) = (self.scroll.bounds(), self.scroll.offset());
        let at = anchor.unwrap_or_else(|| view.center()) - view.origin;
        let axis = |at: Pixels, offset: Pixels, area: Pixels, side: f32| px(zoom_offset(at.into(), offset.into(), area.into(), side * old, side * new));
        self.scroll.set_offset(point(axis(at.x, offset.x, view.size.width, dims.0), axis(at.y, offset.y, view.size.height, dims.1)));
        cx.notify();
    }

    fn render_media(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(pb) = &self.playback else { return div() };
        let status = pb.status.clone();
        let (reduce, t) = (cx.reduce_motion(), clock());
        let live = status.playing && !reduce;
        if live {
            // Ember glow and sparks move smoothly while playing.
            window.request_animation_frame();
        }
        let open = self.open_button(cx);
        if let Some(error) = &status.error {
            return self.failure(error, Some(open));
        }
        let mut facts = Vec::new();
        if let Some((w, h)) = status.video {
            facts.push(format!("{w} × {h}"));
        }
        facts.extend(status.duration.map(format_time));
        facts.extend(self.bytes.map(format_size));
        let content = match (&pb.frame, status.video) {
            (Some(frame), Some((w, h))) => {
                let area = self.area.get();
                let (bw, bh) = contain((w as f32, h as f32), (area.width.into(), area.height.into()));
                let video = img(frame.clone()).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain).into_any_element();
                enter(self.stage_box(bw, bh, None, video), "asset-stage-in", 14., 480, reduce)
            }
            (_, Some(_)) => div().into_any_element(),
            _ => {
                // Audio: large ember spectrum (same as the Now Playing card), collapsed when paused.
                let title = div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(icon(Icon::Music, 18., self.color("tubruk.media.accent")))
                    .child(self.title());
                let bars = div().w_full().max_w(px(640.)).child(spectrum(&self.theme, &spectrum_levels(pb.tap.as_ref(), t, live), SPECTRUM));
                enter(div().w_full().flex().flex_col().items_center().gap(px(28.)).child(title).child(bars), "asset-stage-in", 14., 480, reduce)
            }
        };
        let fraction = match status.duration {
            Some(d) if !d.is_zero() => (status.position.as_secs_f32() / d.as_secs_f32()).clamp(0., 1.),
            _ => 0.,
        };
        let dock = self.dock(
            true,
            vec![
                self.icon_button("asset-back", Icon::SkipBack, "Back 5 Seconds (Left)").on_click(cx.listener(|this, _, _, _| this.skip(-5.))).into_any_element(),
                self.play_button(status.playing, t, cx).into_any_element(),
                self.icon_button("asset-forward", Icon::SkipForward, "Forward 5 Seconds (Right)").on_click(cx.listener(|this, _, _, _| this.skip(5.))).into_any_element(),
                self.readout(format_time(status.position), 48., true),
                self.timeline("asset-seek", pb.bar.clone(), fraction, live, t, |this, at, _| this.seek_to(at), cx).flex_1().into_any_element(),
                self.readout(status.duration.map_or_else(|| "--:--".into(), format_time), 48., false),
                self.divider(),
                self.icon_button("asset-mute", if pb.muted { Icon::VolumeOff } else { Icon::Volume }, if pb.muted { "Unmute" } else { "Mute" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(pb) = &mut this.playback {
                            pb.muted = !pb.muted;
                            pb.player.set_muted(pb.muted);
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
                self.timeline("asset-volume", pb.volume_bar.clone(), if pb.muted { 0. } else { pb.volume }, false, t, |this, at, cx| this.volume_to(at, cx), cx)
                    .w(px(76.))
                    .flex_none()
                    .mr(px(8.))
                    .into_any_element(),
            ],
            reduce,
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(enter(self.header(if status.video.is_some() { "Video" } else { "Audio" }, facts, vec![open]), "asset-header-in", 0., 360, reduce))
            .child(div().id("asset-screen").flex_1().min_h_0().flex().on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))).child(self.stage(content)))
            .child(dock)
    }

    fn render_lottie(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_json = self.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if let Some(lt) = &mut self.lottie {
            lt.drawn = Instant::now();
        }
        let as_text = || is_json.then(|| self.button("asset-text", "Open as Text", |_, cx| cx.emit(OpenAsText), cx).into_any_element());
        let Some(lt) = &self.lottie else { return div() };
        let anim = match &lt.anim {
            Ok(anim) => anim.clone(),
            Err(error) => return self.failure(error, as_text()),
        };
        let (reduce, t) = (cx.reduce_motion(), clock());
        let live = lt.playing && !reduce;
        let length = anim.out_point - anim.in_point;
        let fraction = ((lt.frame - anim.in_point) / length).clamp(0., 1.);
        let seconds = |frames: f32| format!("{:.1}s", (frames / anim.frame_rate).max(0.));
        let area = self.area.get();
        let (bw, bh) = contain((anim.width, anim.height), (area.width.into(), area.height.into()));
        let picture = lt.image.clone().map(|frame| img(frame).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain).into_any_element());
        let content = enter(self.stage_box(bw, bh, Some(self.backdrop), picture.unwrap_or_else(|| div().into_any_element())), "asset-stage-in", 14., 480, reduce);
        let facts = vec![format!("{} × {}", anim.width, anim.height), format!("{} fps", anim.frame_rate), seconds(length)]
            .into_iter()
            .chain(self.bytes.map(format_size))
            .collect();
        let mut actions = vec![self.backdrop_picker(cx)];
        actions.extend(as_text());
        let dock = self.dock(
            true,
            vec![
                self.icon_button("asset-back", Icon::SkipBack, "Previous Frame (Left)").on_click(cx.listener(|this, _, _, cx| this.lottie_step(-1., cx))).into_any_element(),
                self.play_button(lt.playing, t, cx).into_any_element(),
                self.icon_button("asset-forward", Icon::SkipForward, "Next Frame (Right)").on_click(cx.listener(|this, _, _, cx| this.lottie_step(1., cx))).into_any_element(),
                self.readout(seconds(lt.frame - anim.in_point), 40., true),
                self.timeline("asset-seek", lt.bar.clone(), fraction, live, t, |this, at, _| this.lottie_seek(at), cx).flex_1().into_any_element(),
                self.readout(seconds(length), 40., false),
                self.divider(),
                self.readout(format!("Frame {} / {}", (lt.frame - anim.in_point).floor() as i64, length.round() as i64), 104., false),
            ],
            reduce,
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(enter(self.header("Lottie", facts, actions), "asset-header-in", 0., 360, reduce))
            .child(div().id("asset-screen").flex_1().min_h_0().flex().on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))).child(self.stage(content)))
            .child(dock)
    }
}

/// Wrap `frame` into the playback range `[start, end)` (the animation loops).
fn wrap_frame(frame: f32, start: f32, end: f32) -> f32 {
    let length = end - start;
    if length <= 0. { start } else { start + (frame - start).rem_euclid(length) }
}

/// Lottie render size: fit to `area` (physical pixels) with the animation's aspect ratio, max 2048 per side;
/// area not yet measured = the animation's original size.
fn lottie_size(native: (f32, f32), area: (f32, f32)) -> (u32, u32) {
    let scale = if area.0 > 0. && area.1 > 0. { (area.0 / native.0).min(area.1 / native.1) } else { 1. };
    let scale = scale.min(2048. / native.0.max(native.1));
    ((native.0 * scale).round().max(1.) as u32, (native.1 * scale).round().max(1.) as u32)
}

/// Horizontal slider bar containing `track` (4 px tall), bounds recorded into `bounds` to turn the
/// mouse position into a value (`fraction_at`). Mouse handlers are attached by the caller.
fn slider(id: &'static str, bounds: Rc<Cell<Bounds<Pixels>>>, track: Div) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(px(20.))
        .flex()
        .items_center()
        .cursor_pointer()
        .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
        .child(track)
}

/// Diameter of the play button in the dock.
const PLAY: f32 = 36.;
/// Height of the audio file spectrum.
const SPECTRUM: f32 = 140.;

/// One-time entrance animation when the element is mounted (tab opened/selected again): fades while rising `rise`
/// px over `ms`. A relative `top` offset doesn't change layout, so the Lottie render size stays the same.
fn enter<E: IntoElement + Styled + 'static>(el: E, id: &'static str, rise: f32, ms: u64, reduce: bool) -> AnyElement {
    if reduce {
        return el.into_any_element();
    }
    el.with_animation(id, Animation::new(Duration::from_millis(ms)).with_easing(anim::ease_out_cubic), move |e, t| e.opacity(t).relative().top(px(rise * (1. - t))))
        .into_any_element()
}

/// Two rings expanding from a circle of diameter `base` by `spread` px and fading
/// alternately at second `t`.
fn pulse_rings(base: f32, spread: f32, color: Rgba, t: f32) -> [Div; 2] {
    [0., 0.5].map(|offset: f32| {
        let p = (t * 0.7 + offset).fract();
        let d = base + spread * p;
        div().absolute().top(px((base - d) / 2.)).left(px((base - d) / 2.)).size(px(d)).rounded_full().border_2().border_color(Rgba { a: 0.5 * (1. - p), ..color })
    })
}

/// Running seconds for time-based animations; wrapped every 1000 seconds because full Unix seconds
/// are too coarse in f32.
fn clock() -> f32 {
    (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() % 1_000_000) as f32 / 1000.
}

/// Stage backdrop behind the asset. Dark/light are deliberately fixed neutral colors (not theme colors):
/// the point is to inspect the asset on real dark and light backgrounds.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Backdrop {
    Checker,
    Dark,
    Light,
}

impl Backdrop {
    const ALL: [Backdrop; 3] = [Backdrop::Checker, Backdrop::Dark, Backdrop::Light];

    fn label(self) -> &'static str {
        match self {
            Backdrop::Checker => "Transparency Grid",
            Backdrop::Dark => "Dark Background",
            Backdrop::Light => "Light Background",
        }
    }
}

const DARK: gpui::Rgba = gpui::Rgba { r: 0.11, g: 0.11, b: 0.12, a: 1. };
const LIGHT: gpui::Rgba = gpui::Rgba { r: 0.97, g: 0.97, b: 0.98, a: 1. };
/// Checkerboard square side (logical px).
const CHECKER: f32 = 12.;

/// Draw the stage backdrop in `bounds`: a `base`/`alt` checkerboard (the asset's transparent parts visible)
/// or a solid color. ponytail: one quad per square (±3000 in a large tab, every Lottie frame); make it
/// a single tiled texture if it shows up in CPU usage.
fn paint_backdrop(bounds: Bounds<Pixels>, backdrop: Backdrop, base: Hsla, alt: Hsla, window: &mut Window) {
    let solid = match backdrop {
        Backdrop::Checker => base,
        Backdrop::Dark => DARK.into(),
        Backdrop::Light => LIGHT.into(),
    };
    window.paint_quad(gpui::fill(bounds, solid));
    if backdrop != Backdrop::Checker {
        return;
    }
    let (w, h): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
    // Only the visible part: a photo at 32x would be tens of millions of squares.
    let visible = window.content_mask().bounds.intersect(&bounds);
    let from = visible.origin - bounds.origin;
    let visible = Bounds::new(point(from.x.into(), from.y.into()), gpui::size(visible.size.width.into(), visible.size.height.into()));
    for (x, y) in checker_cells(w, h, visible) {
        let cell = gpui::size(px(CHECKER.min(w - x)), px(CHECKER.min(h - y)));
        window.paint_quad(gpui::fill(Bounds::new(bounds.origin + point(px(x), px(y)), cell), alt));
    }
}

/// Top-left corners of the dark checkerboard squares of a `w`×`h` plane (the first square is light) that
/// touch its `visible` part.
fn checker_cells(w: f32, h: f32, visible: Bounds<f32>) -> impl Iterator<Item = (f32, f32)> {
    let range = |from: f32, len: f32, max: f32| (from / CHECKER).floor().max(0.) as u32..((from + len).min(max) / CHECKER).ceil().max(0.) as u32;
    let (cols, rows) = (range(visible.origin.x, visible.size.width, w), range(visible.origin.y, visible.size.height, h));
    rows.flat_map(move |r| cols.clone().filter(move |c| (r + c) % 2 == 1).map(move |c| (c as f32 * CHECKER, r as f32 * CHECKER)))
}

/// Size `native` scaled up/down to fit `area` (aspect ratio kept); area not yet
/// measured = original size.
fn contain(native: (f32, f32), area: (f32, f32)) -> (f32, f32) {
    if native.0 <= 0. || native.1 <= 0. || area.0 <= 0. || area.1 <= 0. {
        return native;
    }
    let scale = (area.0 / native.0).min(area.1 / native.1);
    (native.0 * scale, native.1 * scale)
}

/// Position `x` as a 0..1 fraction of the `bar` width; `None` if the bar was never drawn.
fn fraction_at(bar: Bounds<Pixels>, x: Pixels) -> Option<f32> {
    let width: f32 = bar.size.width.into();
    let at: f32 = (x - bar.origin.x).into();
    (width > 0.).then(|| (at / width).clamp(0., 1.))
}

/// Playback time as `m:ss`, or `h:mm:ss` from one hour on.
fn format_time(d: Duration) -> String {
    let s = d.as_secs();
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// Scale so image `dims` fits in `area`, no larger than the original size.
pub(crate) fn fit_scale(dims: (f32, f32), area: (f32, f32)) -> f32 {
    if dims.0 <= 0. || dims.1 <= 0. || area.0 <= 0. || area.1 <= 0. {
        return 1.;
    }
    (area.0 / dims.0).min(area.1 / dims.1).min(1.)
}

/// Scroll offset (≤ 0) along one axis after an image goes from `old` to `new` pixels long in an `area`, so the
/// point at `at` stays put. An image shorter than the area is centered.
fn zoom_offset(at: f32, offset: f32, area: f32, old: f32, new: f32) -> f32 {
    let margin = |len: f32| (area - len).max(0.) / 2.;
    let fraction = ((at - offset - margin(old)) / old).clamp(0., 1.);
    (at - fraction * new - margin(new)).clamp((area - new).min(0.), 0.)
}

fn format_size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.),
        b => format!("{:.1} MB", b as f64 / (1024. * 1024.)),
    }
}

impl Focusable for AssetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AssetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = Instant::now();
        let body = match self.kind {
            Kind::Image | Kind::Svg => self.render_image(window, cx).into_any_element(),
            Kind::Media => self.render_media(window, cx).into_any_element(),
            Kind::Lottie => self.render_lottie(cx).into_any_element(),
            // Revealed rather than opened: opening an `.exe` would run it.
            Kind::Binary => {
                let reveal = self.button("asset-reveal", format!("Reveal in {}", platform::FILE_MANAGER), |this, cx| cx.reveal_path(&this.path), cx).into_any_element();
                let reason = match self.bytes {
                    Some(bytes) if bytes > MAX_TEXT => format!("This file is too large to open as text ({})", format_size(bytes)),
                    _ => "This file can't be shown: it is binary or uses a text encoding other than UTF-8".into(),
                };
                self.failure(&reason, Some(reveal)).into_any_element()
            }
        };
        div()
            // Show Source has the same shortcut in both previews.
            .when(self.svg.is_some(), |d| d.key_context("MarkdownPreview"))
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if this.playback.is_none() && this.lottie.is_none() || e.keystroke.modifiers.modified() {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "space" => this.toggle_play(cx),
                    "left" if this.lottie.is_some() => this.lottie_step(-1., cx),
                    "right" if this.lottie.is_some() => this.lottie_step(1., cx),
                    "left" => this.skip(-5.),
                    "right" => this.skip(5.),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .size_full()
            .bg(self.color("editor.background"))
            .text_color(self.color("editor.foreground"))
            .font_family(platform::default_ui_font())
            .text_size(px(13.))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_from_extension() {
        assert_eq!(kind(Path::new("a/logo.PNG")), Some(Kind::Image));
        assert_eq!(kind(Path::new("photo.webp")), Some(Kind::Image));
        assert_eq!(kind(Path::new("clip.mp4")), Some(Kind::Media));
        assert_eq!(kind(Path::new("song.mp3")), Some(Kind::Media));
        assert_eq!(kind(Path::new("icon.svg")), None);
        assert_eq!(kind(Path::new("main.rs")), None);
        assert_eq!(kind(Path::new("Makefile")), None);
        assert_eq!(kind(Path::new("intro.lottie")), Some(Kind::Lottie));
        // JSON not on disk (or not Lottie) stays text.
        assert_eq!(kind(Path::new("package.json")), None);
    }

    #[test]
    fn kind_from_contents() {
        let dir = std::env::temp_dir().join(format!("tubruk-kind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let kind_of = |name: &str, bytes: &[u8]| {
            std::fs::write(dir.join(name), bytes).unwrap();
            kind(&dir.join(name))
        };
        let packets = |start: usize, packet: usize| {
            let mut ts = vec![0xff; start + packet * 5];
            (0..5).for_each(|i| ts[start + i * packet] = 0x47);
            ts
        };
        assert_eq!(kind_of("video.ts", &packets(0, 188)), Some(Kind::Media));
        assert_eq!(kind_of("camera.MTS", &packets(4, 192)), Some(Kind::Media));
        assert_eq!(kind_of("main.ts", b"Good: export const x = 1;"), None);
        assert_eq!(kind_of("module.mts", b""), None);
        assert_eq!(kind_of("board.dts", b"/dts-v1/;"), None, "device tree source");
        assert_eq!(kind_of("sound.dts", &[0x7f, 0xfe, 0x80, 0x01]), Some(Kind::Media));
        assert_eq!(kind_of("lfs.heic", b"version https://git-lfs.github.com/spec/v1"), None);
        assert!(is_text(&"é".repeat(2048).as_bytes()[..2047]), "character cut off at the end");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn large_images_are_scaled_to_the_texture_limit() {
        let image = |w, h| Arc::new(RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(w, h))]));
        let picture = fit_texture(image(400, 2), 100).unwrap();
        assert_eq!(picture.size, (400., 2.), "the size shown is still the file's");
        assert_eq!((picture.image.size(0).width.0, picture.image.size(0).height.0), (100, 1));
        assert_eq!(fit_texture(image(100, 50), 100).unwrap().image.size(0).width.0, 100);
        assert!(fit_texture(image(0, 5), 100).is_none());
        assert!(fit_texture(Arc::new(RenderImage::new(Vec::<image::Frame>::new())), 100).is_none());
    }

    #[test]
    fn animations_are_decoded_frame_by_frame() {
        let encode = |frames: u8| {
            let mut gif = Vec::new();
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for i in 0..frames {
                let pixels = image::RgbaImage::from_pixel(4, 2, image::Rgba([i * 100, 0, 0, 255]));
                encoder.encode_frame(image::Frame::from_parts(pixels, 0, 0, image::Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
            drop(encoder);
            gif
        };
        assert!(animated_picture(encode(1)).is_none(), "one frame is a still image");
        assert!(animated_picture(b"not an image".to_vec()).is_none());
        let picture = animated_picture(encode(2)).unwrap();
        assert_eq!((picture.size, picture.image.frame_count()), ((4., 2.), 1));

        // Loops: red (BGRA order) of frames 0, 1, 0, 1.
        let animation = AnimatedImage::new(picture.animation.unwrap());
        let next = || animation.frames.recv_timeout(Duration::from_secs(5)).unwrap();
        let red: Vec<u8> = (0..4).map(|_| next().0.as_bytes(0).unwrap()[2]).collect();
        assert!(red[0] < 20 && red[1] > 80 && red[2] < 20 && red[3] > 80, "{red:?}");
        assert_eq!(next().1, Duration::from_millis(50));
        assert_eq!(frame_delay(Duration::ZERO), Duration::from_millis(100));
    }

    #[test]
    fn binary_and_huge_files_are_not_read_as_text() {
        let dir = std::env::temp_dir().join(format!("tubruk-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = |name: &str, bytes: &[u8]| {
            std::fs::write(dir.join(name), bytes).unwrap();
            opens_as_text(&dir.join(name))
        };
        assert!(text("a.rs", b"fn main() {}") && text("empty", b""));
        assert!(!text("disk.iso", &[0; 4096]) && !text("latin1.txt", b"caf\xe9 au lait"));
        std::fs::File::create(dir.join("huge.log")).unwrap().set_len(MAX_TEXT + 1).unwrap();
        assert!(!opens_as_text(&dir.join("huge.log")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn svg_raster_is_sharp_but_bounded() {
        assert_eq!(svg_scale((24., 24.), 32.), 32., "as sharp as it is shown");
        assert_eq!(svg_scale((16384., 10.), 1.), 0.5, "texture side");
        let s = svg_scale((8000., 8000.), 1.);
        assert!((8000. * s).powi(2) <= MAX_SVG_PIXELS * 1.001 && s > 0.5, "memory: {s}");
    }

    #[test]
    fn svg_is_drawn_from_text() {
        let draw = |text: &str, scale: f32| futures::executor::block_on(draw_svg(SvgRenderer::new(Arc::new(())), None, text.into(), move |_| scale));
        let svg = |body: &str| format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 30 20'>{body}</svg>");
        let (_, dims, scale, image) = draw(&svg("<rect width='30' height='20' fill='red'/>"), 4.).unwrap();
        assert_eq!((dims, scale), ((30., 20.), 4.));
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (120, 80), "sharp at the scale shown");
        assert_eq!(image.as_bytes(0).unwrap()[..4], [0, 0, 255, 255], "BGRA");
        assert!(draw("<svg", 1.).is_err());
        // Used to overflow the stack of a pool thread and crash the app.
        let deep = format!("{}<rect width='9' height='9'/>{}", "<g opacity='0.9'>".repeat(900), "</g>".repeat(900));
        assert!(draw(&svg(&deep), 1.).is_ok());
    }

    #[test]
    fn fit_never_upscales() {
        assert_eq!(fit_scale((100., 50.), (800., 600.)), 1.);
        assert_eq!(fit_scale((2000., 1000.), (1000., 1000.)), 0.5);
        assert_eq!(fit_scale((1000., 4000.), (1000., 1000.)), 0.25);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        // Fits in the area, then larger: the middle stays in the middle.
        assert_eq!(zoom_offset(50., 0., 100., 80., 200.), -50.);
        // Already scrolled: image pixel 60 of 200 is under the cursor, so 120 of 400 is afterwards.
        assert_eq!(zoom_offset(10., -50., 100., 200., 400.).round(), -110.);
        // Left and right edges stay reachable, and an image that fits isn't scrolled.
        assert_eq!(zoom_offset(0., 0., 100., 200., 400.), 0.);
        assert_eq!(zoom_offset(100., -100., 100., 200., 400.), -300.);
        assert_eq!(zoom_offset(100., -100., 100., 200., 50.), 0.);
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn times_are_readable() {
        assert_eq!(format_time(Duration::from_secs(5)), "0:05");
        assert_eq!(format_time(Duration::from_secs(125)), "2:05");
        assert_eq!(format_time(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn lottie_frames_wrap_and_fit() {
        assert_eq!(wrap_frame(65., 0., 60.), 5.);
        assert_eq!(wrap_frame(-1., 0., 60.), 59.);
        assert_eq!(wrap_frame(10., 10., 10.), 10.);
        // 100x50 animation in a 400x400 area → area width; empty area → original size; capped at 2048.
        assert_eq!(lottie_size((100., 50.), (400., 400.)), (400, 200));
        assert_eq!(lottie_size((100., 50.), (0., 0.)), (100, 50));
        assert_eq!(lottie_size((100., 50.), (10000., 10000.)), (2048, 1024));
    }

    #[test]
    fn stage_fits_and_checker_alternates() {
        // Animation/video may be enlarged to fit; area not yet measured = original size.
        assert_eq!(contain((100., 50.), (400., 400.)), (400., 200.));
        assert_eq!(contain((100., 50.), (40., 40.)), (40., 20.));
        assert_eq!(contain((100., 50.), (0., 0.)), (100., 50.));
        // 3x2 squares: dark squares only at (1,0), (0,1), (2,1); clipped edge squares still count.
        let visible = |x, y, w, h| Bounds::new(point(x, y), gpui::size(w, h));
        let (w, h) = (CHECKER * 2.5, CHECKER * 2.);
        let cells: Vec<_> = checker_cells(w, h, visible(0., 0., w, h)).collect();
        assert_eq!(cells, vec![(CHECKER, 0.), (0., CHECKER), (CHECKER * 2., CHECKER)]);
        // Only squares touching the visible part, still aligned to the whole plane.
        let cells: Vec<_> = checker_cells(w, h, visible(CHECKER * 1.5, CHECKER * 1.5, CHECKER, CHECKER)).collect();
        assert_eq!(cells, vec![(CHECKER * 2., CHECKER)]);
        // A 6000x4000 photo at 32x stays cheap to draw.
        assert!(checker_cells(192_000., 128_000., visible(90_000., 60_000., 1920., 1080.)).count() < 10_000);
        assert_eq!(checker_cells(w, h, visible(0., 0., 0., 0.)).count(), 0);
    }

    #[test]
    fn slider_fraction_is_clamped() {
        let bar = Bounds::new(gpui::point(px(100.), px(0.)), gpui::size(px(200.), px(16.)));
        assert_eq!(fraction_at(bar, px(200.)), Some(0.5));
        assert_eq!(fraction_at(bar, px(50.)), Some(0.));
        assert_eq!(fraction_at(bar, px(400.)), Some(1.));
        assert_eq!(fraction_at(Bounds::default(), px(10.)), None);
    }
}
