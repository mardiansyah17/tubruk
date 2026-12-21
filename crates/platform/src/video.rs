//! Local video/audio file player. On Windows: the Media Foundation Media Engine in
//! "frame server" mode (windowless): audio is played and synced by the OS, video frames are taken
//! as BGRA pixels for the UI to draw. All COM work happens on one thread owned by [`Player`];
//! the UI only sends commands and reads the latest [`Status`]/[`Frame`].
// ponytail: Windows only; on other OSes `Player::open` immediately has an error status. macOS upgrade:
// AVPlayer + AVPlayerItemVideoOutput.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One video frame, BGRA pixels row by row (stride = `width * 4`).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Player state when queried.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// `None` until the file metadata has been read.
    pub duration: Option<Duration>,
    pub position: Duration,
    pub playing: bool,
    pub ended: bool,
    /// Original video size; `None` for audio files (or before loading).
    pub video: Option<(u32, u32)>,
    pub error: Option<String>,
}

enum Command {
    Play,
    Pause,
    Seek(Duration),
    Volume(f64),
    Muted(bool),
}

#[derive(Default)]
struct Shared {
    status: Status,
    frame: Option<Frame>,
}

/// Player for one file. Stops and releases its thread when dropped.
pub struct Player {
    commands: Sender<Command>,
    shared: Arc<Mutex<Shared>>,
}

/// Video frames are scaled down to fit this box: copying 4K every frame is too heavy for the
/// UI and makes no visible difference in an editor tab.
const MAX_FRAME: (u32, u32) = (1920, 1080);

impl Player {
    /// Start loading `path` (stopped at the start, not playing yet).
    pub fn open(path: &std::path::Path) -> Player {
        let (commands, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let path = path.to_path_buf();
        let state = shared.clone();
        let spawned = std::thread::Builder::new().name("video".into()).spawn(move || {
            if let Err(e) = imp::run(&path, rx, &state) {
                state.lock().unwrap().status.error = Some(e);
            }
        });
        if let Err(e) = spawned {
            shared.lock().unwrap().status.error = Some(e.to_string());
        }
        Player { commands, shared }
    }

    pub fn play(&self) {
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn seek(&self, to: Duration) {
        self.send(Command::Seek(to));
    }

    /// Volume 0.0..=1.0.
    pub fn set_volume(&self, volume: f64) {
        self.send(Command::Volume(volume.clamp(0., 1.)));
    }

    pub fn set_muted(&self, muted: bool) {
        self.send(Command::Muted(muted));
    }

    pub fn status(&self) -> Status {
        self.shared.lock().unwrap().status.clone()
    }

    /// New frame since the last call.
    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.lock().unwrap().frame.take()
    }

    fn send(&self, command: Command) {
        // The thread has already stopped (error): nothing to do.
        self.commands.send(command).ok();
    }
}

/// Output frame size: the original size, scaled down (keeping the ratio) to fit `max`.
fn output_size(native: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = native;
    if w == 0 || h == 0 || (w <= max.0 && h <= max.1) {
        return native;
    }
    let scale = (max.0 as f64 / w as f64).min(max.1 as f64 / h as f64);
    (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1))
}

fn seconds(value: f64) -> Option<Duration> {
    (value.is_finite() && value >= 0.).then(|| Duration::from_secs_f64(value))
}

#[cfg(windows)]
mod imp {
    use super::{Command, Frame, MAX_FRAME, Shared, output_size, seconds};
    use std::path::Path;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICImagingFactory, WICBitmapCacheOnLoad};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::core::{BSTR, implement};

    /// Media Engine event receiver; only errors are used, the rest is read by polling.
    #[implement(IMFMediaEngineNotify)]
    struct Notify(Arc<Mutex<Shared>>);

    impl IMFMediaEngineNotify_Impl for Notify_Impl {
        fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
            if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
                let message = match param1 as i32 {
                    x if x == MF_MEDIA_ENGINE_ERR_SRC_NOT_SUPPORTED.0 => "This media format is not supported".to_string(),
                    x if x == MF_MEDIA_ENGINE_ERR_DECODE.0 => "Failed to decode media".to_string(),
                    x if x == MF_MEDIA_ENGINE_ERR_NETWORK.0 => "Failed to read media file".to_string(),
                    _ => format!("Media playback failed (0x{param2:08x})"),
                };
                self.0.lock().unwrap().status.error = Some(message);
            }
            Ok(())
        }
    }

    pub(super) fn run(path: &Path, rx: Receiver<Command>, shared: &Arc<Mutex<Shared>>) -> Result<(), String> {
        let err = |e: windows::core::Error| e.message();
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(err)?;
            let result = MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(err).and_then(|()| {
                let r = play(path, rx, shared).map_err(err);
                MFShutdown().ok();
                r
            });
            CoUninitialize();
            result
        }
    }

    unsafe fn play(path: &Path, rx: Receiver<Command>, shared: &Arc<Mutex<Shared>>) -> windows::core::Result<()> {
        unsafe {
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.ok_or_else(windows::core::Error::empty)?;
            let notify: IMFMediaEngineNotify = Notify(shared.clone()).into();
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let engine = factory.CreateInstance(0, &attrs)?;
            engine.SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;

            // Target bitmap for frames, recreated if the video size changes.
            let mut target: Option<(IWICBitmap, u32, u32)> = None;
            let mut last_pts = None;
            loop {
                match rx.recv_timeout(Duration::from_millis(8)) {
                    Ok(command) => apply(&engine, command)?,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                while let Ok(command) = rx.try_recv() {
                    apply(&engine, command)?;
                }

                let (mut w, mut h) = (0, 0);
                let video = engine.HasVideo().as_bool() && engine.GetNativeVideoSize(Some(&mut w), Some(&mut h)).is_ok() && w > 0 && h > 0;
                let frame = if video && let Ok(pts) = engine.OnVideoStreamTick() && last_pts != Some(pts) {
                    let (ow, oh) = output_size((w, h), MAX_FRAME);
                    if target.as_ref().is_none_or(|t| (t.1, t.2) != (ow, oh)) {
                        target = Some((wic.CreateBitmap(ow, oh, &GUID_WICPixelFormat32bppBGRA, WICBitmapCacheOnLoad)?, ow, oh));
                    }
                    let (bitmap, ow, oh) = target.as_ref().unwrap();
                    let rect = RECT { left: 0, top: 0, right: *ow as i32, bottom: *oh as i32 };
                    let black = MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 };
                    match engine.TransferVideoFrame(bitmap, None, &rect, Some(&black)) {
                        Ok(()) => {
                            last_pts = Some(pts);
                            let mut bgra = vec![0; (*ow * *oh * 4) as usize];
                            bitmap.CopyPixels(std::ptr::null(), ow * 4, &mut bgra)?;
                            Some(Frame { width: *ow, height: *oh, bgra })
                        }
                        Err(_) => None,
                    }
                } else {
                    None
                };

                let mut shared = shared.lock().unwrap();
                let status = &mut shared.status;
                status.duration = seconds(engine.GetDuration());
                status.position = seconds(engine.GetCurrentTime()).unwrap_or_default();
                status.ended = engine.IsEnded().as_bool();
                // The Media Engine does not set paused when the file ends; without this the UI thinks it is still
                // playing and its animation (±30% CPU) keeps running. Play after the end starts from the beginning.
                status.playing = !engine.IsPaused().as_bool() && !status.ended;
                status.video = video.then_some((w, h));
                if frame.is_some() {
                    shared.frame = frame;
                }
            }
            engine.Shutdown().ok();
            Ok(())
        }
    }

    unsafe fn apply(engine: &IMFMediaEngine, command: Command) -> windows::core::Result<()> {
        unsafe {
            match command {
                Command::Play => engine.Play(),
                Command::Pause => engine.Pause(),
                Command::Seek(to) => engine.SetCurrentTime(to.as_secs_f64()),
                Command::Volume(v) => engine.SetVolume(v),
                Command::Muted(m) => engine.SetMuted(m),
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Command, Shared};
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::sync::{Arc, Mutex};

    pub(super) fn run(_: &Path, _: Receiver<Command>, _: &Arc<Mutex<Shared>>) -> Result<(), String> {
        Err("Media playback is not supported on this platform yet".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_keeps_aspect_and_never_upscales() {
        assert_eq!(output_size((1280, 720), MAX_FRAME), (1280, 720));
        assert_eq!(output_size((3840, 2160), MAX_FRAME), (1920, 1080));
        assert_eq!(output_size((1080, 1920), MAX_FRAME), (608, 1080));
        assert_eq!(output_size((0, 0), MAX_FRAME), (0, 0));
    }

    #[test]
    fn invalid_seconds_are_none() {
        assert_eq!(seconds(f64::NAN), None);
        assert_eq!(seconds(f64::INFINITY), None);
        assert_eq!(seconds(-1.), None);
        assert_eq!(seconds(1.5), Some(Duration::from_millis(1500)));
    }

    /// Against the real Media Foundation: `VIDEO=path\to\file.mp4 cargo test -p platform --features video -- --ignored --nocapture video`.
    #[test]
    #[ignore]
    fn plays_a_real_file() {
        let path = std::env::var("VIDEO").expect("set VIDEO=path to a video file");
        let player = Player::open(std::path::Path::new(&path));
        player.set_muted(true);
        player.play();
        let mut frames = 0;
        for _ in 0..200 {
            std::thread::sleep(Duration::from_millis(10));
            if let Some(frame) = player.take_frame() {
                assert_eq!(frame.bgra.len(), (frame.width * frame.height * 4) as usize);
                frames += 1;
            }
        }
        let status = player.status();
        println!("{status:#?}\nframe: {frames}");
        assert_eq!(status.error, None);
        assert!(status.duration.is_some());
        assert!(status.position > Duration::ZERO);
        assert!(status.video.is_none() || frames > 0);

        // Finished playing = no longer `playing`.
        player.seek(status.duration.unwrap().saturating_sub(Duration::from_millis(300)));
        let ended = (0..300).map(|_| { std::thread::sleep(Duration::from_millis(10)); player.status() }).find(|s| s.ended);
        let ended = ended.expect("file ends within 3 seconds after seeking to the end");
        assert!(!ended.playing, "a finished file is not considered playing: {ended:#?}");
    }
}
