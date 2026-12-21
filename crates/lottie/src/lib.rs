//! Lottie animation player (Bodymovin JSON and dotLottie `.lottie` archives) without UI. Renders via
//! ThorVG, the engine also used by the official LottieFiles player, on the CPU into BGRA pixels: every
//! Lottie feature ThorVG supports comes along (text, images, expressions, effects, mattes, ...). ThorVG runs
//! in a worker process (`worker.rs`) once set via [`set_worker`], so its crashes don't
//! bring down the editor.

mod worker;

pub use worker::{set_worker, worker_main, workers};

use std::ffi::{CString, c_char};
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use sk_thorvg_sys as tvg;

/// A loaded animation. Frames are in composition frame units (`in_point..out_point`).
pub struct Animation {
    pub width: f32,
    pub height: f32,
    pub frame_rate: f32,
    pub in_point: f32,
    pub out_point: f32,
    engine: Engine,
}

/// Where ThorVG renders one animation.
enum Engine {
    /// In this process: no worker set (unit tests).
    Local(Mutex<Player>),
    /// In a worker process.
    Remote(worker::Remote),
}

const RENDER_FAILED: &str = "This Lottie frame could not be rendered";

/// ThorVG animation + canvas owned by one [`Animation`], along with its target pixel buffer.
struct Player {
    anim: tvg::Tvg_Animation,
    picture: tvg::Tvg_Paint,
    canvas: tvg::Tvg_Canvas,
    buffer: Vec<u32>,
    size: (u32, u32),
}

// ThorVG pointers are only touched on the ThorVG thread (`on_engine`).
unsafe impl Send for Player {}

/// ThorVG pointer sent to the ThorVG thread.
struct Ptr<T>(T);
unsafe impl<T> Send for Ptr<T> {}

impl<T> Ptr<T> {
    // Via a method so the closure captures the whole `Ptr` (which is `Send`), not its pointer field.
    fn get(self) -> T {
        self.0
    }
}

impl Player {
    /// Loads Lottie JSON (already passed through [`avoid_engine_crashes`]); external images are looked up in `folder`.
    fn load(json: &[u8], folder: Option<&str>) -> Result<Self, String> {
        let folder = folder.and_then(|f| CString::new(format!("{f}/")).ok());
        on_engine(|| unsafe {
            let anim = tvg::tvg_lottie_animation_new();
            let picture = tvg::tvg_animation_get_picture(anim);
            let loaded = tvg::tvg_picture_load_data(
                picture,
                json.as_ptr() as *const c_char,
                json.len() as u32,
                c"lottie+json".as_ptr(),
                folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
                true,
            );
            let canvas = tvg::tvg_swcanvas_create(tvg::Tvg_Engine_Option::TVG_ENGINE_OPTION_DEFAULT);
            if loaded.ok().is_err() || tvg::tvg_canvas_add(canvas, picture).ok().is_err() {
                // Freed directly, not via `Drop for Player`: we're already on the ThorVG thread, and
                // `on_engine` from inside its own job waits for itself forever (deadlock).
                tvg::tvg_animation_del(anim);
                tvg::tvg_canvas_destroy(canvas);
                return Err(String::from("This Lottie animation could not be loaded"));
            }
            Ok(Player { anim, picture, canvas, buffer: Vec::new(), size: (0, 0) })
        })
    }

    /// Draws frame `frame` (relative to `ip`) then hands its pixels (BGRA) to `out`.
    fn render<R: Send>(this: &Mutex<Player>, frame: f32, width: u32, height: u32, out: impl FnOnce(&[u8]) -> R + Send) -> Option<R> {
        on_engine(|| {
            let mut p = this.lock().unwrap_or_else(|e| e.into_inner());
            let p = &mut *p;
            unsafe {
                if p.size != (width, height) {
                    p.buffer = vec![0; width as usize * height as usize];
                    // ARGB8888S: straight alpha, little-endian u32 = bytes B, G, R, A.
                    tvg::tvg_swcanvas_set_target(p.canvas, p.buffer.as_mut_ptr(), width, width, height, tvg::Tvg_Colorspace::TVG_COLORSPACE_ARGB8888S).ok().ok()?;
                    tvg::tvg_picture_set_size(p.picture, width as f32, height as f32).ok().ok()?;
                    p.size = (width, height);
                }
                // The same frame is answered with INSUFFICIENT_CONDITION (not an error).
                let _ = tvg::tvg_animation_set_frame(p.anim, frame.max(0.));
                tvg::tvg_canvas_update(p.canvas).ok().ok()?;
                tvg::tvg_canvas_draw(p.canvas, true).ok().ok()?;
                tvg::tvg_canvas_sync(p.canvas).ok().ok()?;
                // Little-endian u32 = BGRA byte order (all Tubruk targets are little-endian).
                Some(out(std::slice::from_raw_parts(p.buffer.as_ptr() as *const u8, p.buffer.len() * 4)))
            }
        })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let doomed = Ptr((self.anim, self.canvas));
        on_engine(move || {
            let (anim, canvas) = doomed.get();
            // Animation first: it references the detached picture, then the canvas deletes the picture while
            // its renderer is still alive.
            unsafe {
                tvg::tvg_animation_del(anim);
                tvg::tvg_canvas_destroy(canvas);
            }
        });
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// Runs `f` on the ThorVG thread and waits for the result. Every ThorVG call goes through here.
///
/// ThorVG 1.1.2 keeps per-OS-thread state (software renderer memory pool per thread that created
/// the canvas, `tvgSwMemPool.cpp`), and crashes (access violation) when called from several threads,
/// even alternately under a lock; the `parallel_files` test checks this. ThorVG's own worker threads
/// are off too (`tvg_engine_init(0)`): with workers, an animation loaded after another animation
/// was deleted sometimes crashes.
///
/// One thread, one render at a time per process; parallel rendering via several worker processes
/// (`worker.rs`). ponytail: without workers (unit tests) heavy animations (~50 ms/frame at 720 px) drop to
/// ~20 fps. Upgrade: a ThorVG that fixes its race, then turn its workers on.
fn on_engine<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    static QUEUE: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("thorvg".into())
            .spawn(move || {
                unsafe { tvg::tvg_engine_init(0) };
                for job in rx {
                    // A panic in one job must not kill the thread for other animations.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                }
            })
            .expect("ThorVG thread");
        Mutex::new(tx)
    });
    let (tx, rx) = mpsc::sync_channel(1);
    let job: Box<dyn FnOnce() + Send + '_> = Box::new(move || {
        let _ = tx.send(f());
    });
    // SAFETY: the caller waits on `rx` until the job finishes (or is dropped due to a panic), so
    // borrows inside `f` outlive the job.
    let job: Job = unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + '_>, Job>(job) };
    queue.lock().unwrap_or_else(|e| e.into_inner()).send(job).expect("ThorVG thread stopped");
    rx.recv().expect("render ThorVG panic")
}

impl Animation {
    /// Reads a `.json` or `.lottie` file (zip containing `animations/<id>.json`, images in `images/`).
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        if bytes.starts_with(b"PK\x03\x04") {
            let json = dotlottie_json(&bytes).ok_or("No animation found in .lottie archive")?;
            let mut v = parse(&json)?;
            inline_images(&mut v, &bytes);
            return Self::from_value(v, None);
        }
        // External images in the JSON are looked up relative to the file's folder.
        Self::from_value(parse(&bytes)?, path.parent())
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        Self::from_value(parse(bytes)?, None)
    }

    fn from_value(mut v: Value, folder: Option<&Path>) -> Result<Self, String> {
        let field = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.) as f32;
        let (width, height, frame_rate) = (field("w"), field("h"), field("fr"));
        let (in_point, out_point) = (field("ip"), field("op"));
        if width <= 0. || height <= 0. || frame_rate <= 0. || out_point <= in_point || !v["layers"].is_array() {
            return Err("Not a Lottie animation".into());
        }
        avoid_engine_crashes(&mut v);
        let json = serde_json::to_vec(&v).map_err(|e| e.to_string())?;
        let folder = folder.map(|f| f.display().to_string());
        // Workers load the JSON on first render; load errors show up as render errors.
        let engine = match worker::enabled() {
            true => Engine::Remote(worker::Remote::new(json, folder)),
            false => Engine::Local(Mutex::new(Player::load(&json, folder.as_deref())?)),
        };
        Ok(Self { width, height, frame_rate, in_point, out_point, engine })
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f32((self.out_point - self.in_point) / self.frame_rate)
    }

    /// Draws `frame` onto a `width`x`height` canvas (the animation is stretched to that size); the result is
    /// non-premultiplied BGRA, ready for GPUI's `RenderImage`. Error = a message for the user (the animation
    /// couldn't be loaded/rendered, or the ThorVG worker crashed).
    pub fn render(&self, frame: f32, width: u32, height: u32) -> Result<Vec<u8>, String> {
        if width == 0 || height == 0 {
            return Err(RENDER_FAILED.into());
        }
        let frame = frame - self.in_point;
        match &self.engine {
            Engine::Local(player) => Player::render(player, frame, width, height, <[u8]>::to_vec).ok_or_else(|| RENDER_FAILED.into()),
            Engine::Remote(remote) => remote.render(frame, width, height),
        }
    }
}

/// Strips the parts of the JSON that crash ThorVG 1.1.2 (with a worker: the player stops; without a worker:
/// the whole editor goes down).
///
/// ponytail: random text selectors (`rn`) are removed everywhere: ThorVG divides `random % int(len - range)`,
/// zero when the selector range = the text length (`tvgLottieModel.cpp`). Letters appear in order, not
/// randomly. Remove once sk-thorvg-sys ships a ThorVG that fixes it.
fn avoid_engine_crashes(v: &mut Value) {
    match v {
        Value::Object(map) => {
            if map.get("rn").is_some_and(|rn| rn.as_f64() != Some(0.)) && map.contains_key("sh") {
                map.remove("rn");
            }
            map.values_mut().for_each(avoid_engine_crashes);
        }
        Value::Array(items) => items.iter_mut().for_each(avoid_engine_crashes),
        _ => {}
    }
}

fn parse(bytes: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("Invalid Lottie JSON: {e}"))
}

/// Cheap guess from the start of a `.json` file's contents: canvas size and layer list, plus at least two
/// Lottie-specific keys. Key order differs per exporter: Bodymovin puts `v`/`fr` first,
/// LottieFiles/Figma put them after the long `layers` (so they're not always at the start).
pub fn looks_like_lottie(head: &str) -> bool {
    let has = |k: &str| head.contains(&format!("\"{k}\""));
    has("w") && has("h") && (has("layers") || has("fr")) && ["v", "fr", "ip", "op", "ddd"].iter().filter(|k| has(k)).count() >= 2
}

// ---------------------------------------------------------------------------------------------
// dotLottie

/// First animation JSON in a dotLottie archive (`animations/` v1, `a/` v2).
fn dotlottie_json(zip: &[u8]) -> Option<Vec<u8>> {
    let animation = |n: &str| n.ends_with(".json") && (n.starts_with("animations/") || n.starts_with("a/"));
    zip_entry(zip, animation).or_else(|| zip_entry(zip, |n| n.ends_with(".json") && !n.ends_with("manifest.json")))
}

/// dotLottie asset images (`images/` v1, `i/` v2) are inlined into the JSON as data URIs, because
/// ThorVG loads JSON from memory and can't read zip contents.
fn inline_images(v: &mut Value, zip: &[u8]) {
    for asset in v.get_mut("assets").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(name) = asset.get("p").and_then(Value::as_str).filter(|p| !p.starts_with("data:")) else { continue };
        let name = name.to_string();
        let Some(data) = zip_entry(zip, |n| (n.starts_with("images/") || n.starts_with("i/")) && n.rsplit('/').next() == Some(name.as_str())) else { continue };
        let mime = match name.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("svg") => "image/svg+xml",
            _ => "image/png",
        };
        asset["p"] = format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(data)).into();
        asset["u"] = "".into();
        asset["e"] = 1.into();
    }
}

/// Contents of the first entry whose name matches, from the zip central directory (stored or deflate).
fn zip_entry(data: &[u8], want: impl Fn(&str) -> bool) -> Option<Vec<u8>> {
    let u16_at = |o: usize| data.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let eocd = (0..=data.len().checked_sub(22)?).rev().find(|&o| data[o..o + 4] == *b"PK\x05\x06")?;
    let mut at = u32_at(eocd + 16)?;
    for _ in 0..u16_at(eocd + 10)? {
        if data.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (method, size, name_len) = (u16_at(at + 10)?, u32_at(at + 20)?, u16_at(at + 28)?);
        let name = std::str::from_utf8(data.get(at + 46..at + 46 + name_len)?).ok()?;
        if want(name) {
            let local = u32_at(at + 42)?;
            let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
            let raw = data.get(start..start + size)?;
            return match method {
                0 => Some(raw.to_vec()),
                8 => {
                    let mut out = Vec::new();
                    flate2::read::DeflateDecoder::new(raw).read_to_end(&mut out).ok()?;
                    Some(out)
                }
                _ => None,
            };
        }
        at += 46 + name_len + u16_at(at + 30)? + u16_at(at + 32)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 10x10 red square in the middle of a 20x20 canvas that moves 10px to the right over 10 frames.
    pub(crate) const SQUARE: &str = r#"{"v":"5.7.0","fr":10,"ip":0,"op":10,"w":20,"h":20,"layers":[{"ty":4,"ind":1,"ip":0,"op":10,"st":0,
        "ks":{"p":{"a":1,"k":[{"t":0,"s":[5,10],"o":{"x":0,"y":0},"i":{"x":1,"y":1}},{"t":10,"s":[15,10]}]}},
        "shapes":[{"ty":"gr","it":[{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}},{"ty":"tr","p":{"a":0,"k":[0,0]}}]}]}]}"#;

    /// BGRA pixel at (x, y).
    fn pixel(data: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [data[i], data[i + 1], data[i + 2], data[i + 3]]
    }

    #[test]
    fn renders_moving_square() {
        let anim = Animation::from_json(SQUARE.as_bytes()).unwrap();
        assert_eq!(anim.duration(), Duration::from_secs(1));
        // Frame 0: square at x 0..10; near the last frame at x ~10..20.
        let first = anim.render(0., 20, 20).unwrap();
        assert_eq!(pixel(&first, 20, 3, 10), [0, 0, 255, 255]);
        assert_eq!(pixel(&first, 20, 16, 10)[3], 0);
        let last = anim.render(9.9, 20, 20).unwrap();
        assert_eq!(pixel(&last, 20, 16, 10), [0, 0, 255, 255]);
        assert_eq!(pixel(&last, 20, 3, 10)[3], 0);
        // Scaled to a 40x40 canvas.
        let big = anim.render(0., 40, 40).unwrap();
        assert_eq!(pixel(&big, 40, 6, 20), [0, 0, 255, 255]);
    }

    #[test]
    fn track_matte_cuts_the_layer_below() {
        // 20x20 green solid layer clipped by an alpha matte of the SQUARE (frame 0: x 0..10, y 5..15).
        let square = SQUARE.split_once(r#""layers":["#).unwrap().1.strip_suffix("]}").unwrap();
        let matte = |tt: u8| {
            format!(
                r##"{{"v":"5.7.0","fr":10,"ip":0,"op":10,"w":20,"h":20,"layers":[{},{{"ty":1,"ind":2,"ip":0,"op":10,"st":0,"tt":{tt},"ks":{{}},"sc":"#00ff00","sw":20,"sh":20}}]}}"##,
                square.replacen(r#""ty":4,"#, r#""ty":4,"td":1,"#, 1)
            )
        };
        let normal = Animation::from_json(matte(1).as_bytes()).unwrap().render(0., 20, 20).unwrap();
        assert_eq!(pixel(&normal, 20, 3, 10), [0, 255, 0, 255]);
        assert_eq!(pixel(&normal, 20, 16, 10)[3], 0);
        assert_eq!(pixel(&normal, 20, 3, 2)[3], 0, "the matte source itself is not shown");
        let inverted = Animation::from_json(matte(2).as_bytes()).unwrap().render(0., 20, 20).unwrap();
        assert_eq!(pixel(&inverted, 20, 3, 10)[3], 0);
        assert_eq!(pixel(&inverted, 20, 16, 10), [0, 255, 0, 255]);
    }

    #[test]
    fn random_text_selectors_are_dropped() {
        let mut v: Value = serde_json::from_str(r#"{"layers":[{"t":{"a":[{"s":{"rn":1,"sh":3,"r":1},"a":{}}]}}],"rn":1}"#).unwrap();
        avoid_engine_crashes(&mut v);
        assert!(v["layers"][0]["t"]["a"][0]["s"].get("rn").is_none());
        assert_eq!(v["layers"][0]["t"]["a"][0]["s"]["sh"], 3);
        assert_eq!(v["rn"], 1, "`rn` keys outside text selectors are kept");
    }

    #[test]
    fn rejects_other_json() {
        assert!(Animation::from_json(br#"{"name":"pkg","version":"1.0.0"}"#).is_err());
        assert!(looks_like_lottie(&SQUARE[..120]));
        assert!(!looks_like_lottie(r#"{"name":"pkg","version":"1.0.0","files":[]}"#));
        // LottieFiles/Figma export: `v` and `fr` only appear well after `layers`.
        assert!(looks_like_lottie(r#"{"nm":"Flow 1","ddd":0,"h":319.05,"w":316.81,"meta":{"g":"LottieFiles Figma v91"},"layers":[{"ty":4,"nm":"a","op":120,"ip":0"#));
        // Other JSON that happens to have a width/height stays text.
        assert!(!looks_like_lottie(r#"{"w":100,"h":50,"layers":["base","roads"],"name":"map"}"#));
    }

    /// Single-entry zip without compression, to test the dotLottie archive reader.
    fn stored_zip(name: &str, body: &[u8]) -> Vec<u8> {
        let mut z = Vec::new();
        let local = |z: &mut Vec<u8>| {
            z.extend(b"PK\x03\x04");
            z.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            z.extend((body.len() as u32).to_le_bytes());
            z.extend((body.len() as u32).to_le_bytes());
            z.extend((name.len() as u16).to_le_bytes());
            z.extend([0, 0]);
            z.extend(name.as_bytes());
            z.extend(body);
        };
        local(&mut z);
        let cd = z.len();
        z.extend(b"PK\x01\x02");
        z.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend((body.len() as u32).to_le_bytes());
        z.extend((body.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend([0; 12]);
        z.extend(0u32.to_le_bytes());
        z.extend(name.as_bytes());
        let cd_len = z.len() - cd;
        z.extend(b"PK\x05\x06");
        z.extend([0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend((cd_len as u32).to_le_bytes());
        z.extend((cd as u32).to_le_bytes());
        z.extend([0, 0]);
        z
    }

    #[test]
    fn reads_dotlottie_archive() {
        let zip = stored_zip("animations/a.json", SQUARE.as_bytes());
        assert_eq!(dotlottie_json(&zip).as_deref(), Some(SQUARE.as_bytes()));
        assert!(dotlottie_json(&stored_zip("manifest.json", b"{}")).is_none());
    }

    #[test]
    fn dotlottie_images_become_data_uris() {
        let zip = stored_zip("images/img_0.png", b"PNG");
        let mut v: Value = serde_json::from_str(r#"{"assets":[{"id":"image_0","u":"/images/","p":"img_0.png","e":0},{"id":"comp","layers":[]}]}"#).unwrap();
        inline_images(&mut v, &zip);
        assert_eq!(v["assets"][0]["p"], "data:image/png;base64,UE5H");
        assert_eq!(v["assets"][0]["e"], 1);
        assert!(v["assets"][1].get("p").is_none());
    }
}

/// Renders real files to PNG for visual inspection:
/// `LOTTIE=folder_or_file cargo test -p lottie -- --ignored real_files --nocapture`.
#[cfg(test)]
#[test]
#[ignore]
fn real_files() {
    let target = std::path::PathBuf::from(std::env::var("LOTTIE").expect("LOTTIE=path"));
    let files: Vec<_> = if target.is_dir() { std::fs::read_dir(&target).unwrap().map(|e| e.unwrap().path()).collect() } else { vec![target] };
    for path in files.into_iter().filter(|p| p.extension().is_some_and(|e| e == "json" || e == "lottie")) {
        let anim = match Animation::load(&path) {
            Ok(a) => a,
            Err(e) => {
                println!("{}: {e}", path.display());
                continue;
            }
        };
        // LOTTIE_WIDTH=render width (default original size, max 400), to measure timing at the actual tab size.
        let max = std::env::var("LOTTIE_WIDTH").ok().and_then(|w| w.parse().ok()).unwrap_or(anim.width.min(400.));
        let (w, h) = (max as u32, (anim.height * max / anim.width) as u32);
        let start = std::time::Instant::now();
        let mid = (anim.in_point + anim.out_point) / 2.;
        let mut data = anim.render(mid, w, h).unwrap();
        let took = start.elapsed();
        for px in data.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        image::RgbaImage::from_raw(w, h, data).unwrap().save(path.with_extension("png")).unwrap();
        println!("{}: {}x{} {} fps, {:?}/frame", path.display(), anim.width, anim.height, anim.frame_rate, took);
        // All frames (half steps, like the UI player) to find slow frames.
        let (mut worst, mut at, mut total, mut n, mut f) = (Duration::ZERO, 0., Duration::ZERO, 0, anim.in_point);
        while f < anim.out_point {
            let start = std::time::Instant::now();
            let _ = anim.render(f, w, h);
            total += start.elapsed();
            n += 1;
            if start.elapsed() > worst {
                (worst, at) = (start.elapsed(), f);
            }
            f += 0.5;
        }
        println!("  average {:?}, slowest frame {at}: {worst:?}", total / n);
    }
}

/// Stress test of parallel rendering like the UI player: animations are loaded on one thread, their frames rendered
/// concurrently from 8 threads, then dropped and replaced by the next file:
/// `LOTTIE=folder cargo test --release -p lottie -- --ignored parallel_files --nocapture`.
#[cfg(test)]
#[test]
#[ignore]
fn parallel_files() {
    let target = std::path::PathBuf::from(std::env::var("LOTTIE").expect("LOTTIE=path"));
    let files: Vec<_> = std::fs::read_dir(&target).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "json" || e == "lottie")).collect();
    for round in 0..3 {
        for path in &files {
            let Ok(anim) = Animation::load(path) else { continue };
            let anim = std::sync::Arc::new(anim);
            let start = std::time::Instant::now();
            std::thread::scope(|s| {
                for k in 0..8 {
                    let anim = anim.clone();
                    s.spawn(move || {
                        for i in 0..6 {
                            let f = anim.in_point + ((k * 6 + i) as f32 * 1.7) % (anim.out_point - anim.in_point);
                            assert!(anim.render(f, 400, (400. * anim.height / anim.width) as u32).is_ok());
                        }
                    });
                }
            });
            println!("round {round} {}: {:?} for 48 frames", path.file_name().unwrap().to_string_lossy(), start.elapsed());
        }
    }
}
