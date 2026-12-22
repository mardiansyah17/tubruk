//! Local video/audio file player. On Windows: the Media Foundation Media Engine in
//! "frame server" mode (windowless): audio is played and synced by the OS, video frames are taken
//! as BGRA pixels for the UI to draw. On macOS: AVPlayer, frames via AVPlayerItemVideoOutput. All OS
//! calls happen on one thread owned by [`Player`]; the UI only sends commands and reads the latest
//! [`Status`]/[`Frame`].
// ponytail: Windows and macOS only; on Linux `Player::open` immediately has an error status.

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

                // Ask the engine before locking: its calls wait for `EventNotify`, which locks `shared` to report
                // an error. Asking while locked deadlocks, and the UI hangs with it on the next `status`.
                let duration = seconds(engine.GetDuration());
                let position = seconds(engine.GetCurrentTime()).unwrap_or_default();
                let ended = engine.IsEnded().as_bool();
                // The Media Engine does not set paused when the file ends; without this the UI thinks it is still
                // playing and its animation (±30% CPU) keeps running. Play after the end starts from the beginning.
                let playing = !engine.IsPaused().as_bool() && !ended;

                let mut shared = shared.lock().unwrap();
                let error = shared.status.error.take();
                shared.status = super::Status { duration, position, playing, ended, video: video.then_some((w, h)), error };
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

#[cfg(target_os = "macos")]
mod imp {
    use super::{Command, Frame, MAX_FRAME, Shared, output_size, seconds};
    use std::ffi::{CStr, c_char};
    use std::path::Path;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }
    // SAFETY: same layout as CoreMedia's CMTime.
    unsafe impl Encode for CMTime {
        const ENCODING: Encoding = Encoding::Struct("?", &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING]);
    }
    // SAFETY: as above, behind a pointer.
    unsafe impl objc2::encode::RefEncode for CMTime {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    // SAFETY: same layout as CGSize on 64-bit.
    unsafe impl Encode for CGSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    /// `CVPixelBufferRef`, only passed back to CoreVideo.
    #[repr(C)]
    struct CVBuffer {
        _opaque: [u8; 0],
    }
    // SAFETY: the Objective-C encoding of `struct __CVBuffer *`.
    unsafe impl objc2::encode::RefEncode for CVBuffer {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CVBuffer", &[]));
    }

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeVideo: *mut AnyObject;
    }
    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMTimeMakeWithSeconds(seconds: f64, timescale: i32) -> CMTime;
        fn CMTimeGetSeconds(time: CMTime) -> f64;
    }
    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: *mut AnyObject;
        static kCVPixelBufferWidthKey: *mut AnyObject;
        static kCVPixelBufferHeightKey: *mut AnyObject;
        fn CVPixelBufferLockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(buffer: *mut CVBuffer) -> *const u8;
        fn CVPixelBufferGetBytesPerRow(buffer: *mut CVBuffer) -> usize;
        fn CVPixelBufferGetWidth(buffer: *mut CVBuffer) -> usize;
        fn CVPixelBufferGetHeight(buffer: *mut CVBuffer) -> usize;
        fn CVBufferRelease(buffer: *mut CVBuffer);
    }

    /// `kCVPixelFormatType_32BGRA` ('BGRA').
    const BGRA: u32 = 0x4247_5241;
    const READ_ONLY: u64 = 1;
    // `AVPlayerItemStatus`.
    const READY: isize = 1;
    const FAILED: isize = 2;
    /// Distance from the end (seconds) that counts as finished.
    const END: f64 = 0.05;

    struct Media {
        player: Retained<AnyObject>,
        item: Retained<AnyObject>,
        /// Frame source and original video size, attached once the tracks are known.
        output: Option<(Retained<AnyObject>, (u32, u32))>,
        ready: bool,
        /// Play was requested. AVPlayer stops by itself only at the end, which can come before `duration` (Opus).
        started: bool,
    }

    pub(super) fn run(path: &Path, rx: Receiver<Command>, shared: &Arc<Mutex<Shared>>) -> Result<(), String> {
        // SAFETY: all AVFoundation objects stay on this thread; signatures follow the headers, and in debug
        // builds objc2 checks them against the runtime.
        unsafe {
            let mut media = autoreleasepool(|_| open(path))?;
            loop {
                let playing = autoreleasepool(|_| media.tick(shared))?;
                // Paused: only a seek produces a new frame, and commands wake this up right away.
                let wait = Duration::from_millis(if playing { 8 } else { 40 });
                match rx.recv_timeout(wait) {
                    Ok(command) => autoreleasepool(|_| {
                        media.apply(command);
                        while let Ok(command) = rx.try_recv() {
                            media.apply(command);
                        }
                    }),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            let _: () = msg_send![&*media.player, pause];
            Ok(())
        }
    }

    unsafe fn open(path: &Path) -> Result<Media, String> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        unsafe {
            let url: Option<Retained<AnyObject>> =
                msg_send![class!(NSURL), fileURLWithFileSystemRepresentation: path.as_ptr(), isDirectory: false, relativeToURL: std::ptr::null_mut::<AnyObject>()];
            let url = url.ok_or("Failed to read media file")?;
            let item: Option<Retained<AnyObject>> = msg_send![class!(AVPlayerItem), playerItemWithURL: &*url];
            let item = item.ok_or("Failed to read media file")?;
            let player: Option<Retained<AnyObject>> = msg_send![class!(AVPlayer), playerWithPlayerItem: &*item];
            let player = player.ok_or("Failed to start the media player")?;
            Ok(Media { player, item, output: None, ready: false, started: false })
        }
    }

    impl Media {
        /// Publish the current status and, if there is one, the new video frame. Returns whether it is playing.
        unsafe fn tick(&mut self, shared: &Arc<Mutex<Shared>>) -> Result<bool, String> {
            unsafe {
                let status: isize = msg_send![&*self.item, status];
                if status == FAILED {
                    let error: *mut AnyObject = msg_send![&*self.item, error];
                    shared.lock().unwrap().status.playing = false;
                    return Err(describe(error));
                }
                if status == READY && !self.ready {
                    self.ready = true;
                    self.output = attach_output(&self.item);
                }
                let frame = self.output.as_ref().and_then(|(output, _)| next_frame(output));
                let (duration, position) = self.times();
                let rate: f32 = msg_send![&*self.player, rate];

                let mut shared = shared.lock().unwrap();
                let status = &mut shared.status;
                status.duration = seconds(duration).filter(|_| self.ready);
                status.position = seconds(position).unwrap_or_default();
                status.ended = self.ready && rate == 0. && (self.started || position >= duration - END);
                status.playing = rate != 0.;
                status.video = self.output.as_ref().map(|(_, size)| *size);
                if frame.is_some() {
                    shared.frame = frame;
                }
                Ok(rate != 0.)
            }
        }

        /// Duration (NaN while unknown) and position in seconds.
        unsafe fn times(&self) -> (f64, f64) {
            unsafe {
                let duration: CMTime = msg_send![&*self.item, duration];
                let position: CMTime = msg_send![&*self.item, currentTime];
                (CMTimeGetSeconds(duration), CMTimeGetSeconds(position))
            }
        }

        unsafe fn apply(&mut self, command: Command) {
            unsafe {
                match command {
                    Command::Play => {
                        // After the end: from the start, like the Media Engine.
                        let (duration, position) = self.times();
                        let rate: f32 = msg_send![&*self.player, rate];
                        if rate == 0. && (self.started || position >= duration - END) {
                            self.seek(0.);
                        }
                        self.started = true;
                        let _: () = msg_send![&*self.player, play];
                    }
                    Command::Pause => {
                        self.started = false;
                        let _: () = msg_send![&*self.player, pause];
                    }
                    Command::Seek(to) => {
                        let rate: f32 = msg_send![&*self.player, rate];
                        self.started &= rate != 0.;
                        self.seek(to.as_secs_f64());
                    }
                    Command::Volume(v) => {
                        let _: () = msg_send![&*self.player, setVolume: v as f32];
                    }
                    Command::Muted(m) => {
                        let _: () = msg_send![&*self.player, setMuted: m];
                    }
                }
            }
        }

        unsafe fn seek(&self, to: f64) {
            unsafe {
                let (to, exact) = (CMTimeMakeWithSeconds(to, 60_000), CMTimeMakeWithSeconds(0., 1));
                let _: () = msg_send![&*self.player, seekToTime: to, toleranceBefore: exact, toleranceAfter: exact];
            }
        }
    }

    /// Ask for BGRA frames scaled to [`MAX_FRAME`]; `None` for files without video.
    unsafe fn attach_output(item: &AnyObject) -> Option<(Retained<AnyObject>, (u32, u32))> {
        unsafe {
            let asset: Retained<AnyObject> = msg_send![item, asset];
            let tracks: Retained<AnyObject> = msg_send![&*asset, tracksWithMediaType: AVMediaTypeVideo];
            let count: usize = msg_send![&*tracks, count];
            // The size as shown, with rotation and pixel aspect ratio applied.
            let size: CGSize = msg_send![item, presentationSize];
            let size = (size.width.round() as u32, size.height.round() as u32);
            if count == 0 || size.0 == 0 || size.1 == 0 {
                return None;
            }
            // Frames come out as stored; the composition applies the track's rotation (portrait phone videos).
            let composition: Option<Retained<AnyObject>> = msg_send![class!(AVMutableVideoComposition), videoCompositionWithPropertiesOfAsset: &*asset];
            if let Some(composition) = composition {
                let _: () = msg_send![item, setVideoComposition: &*composition];
            }
            let (w, h) = output_size(size, MAX_FRAME);
            let attrs: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), dictionary];
            for (key, value) in [(kCVPixelBufferPixelFormatTypeKey, BGRA), (kCVPixelBufferWidthKey, w), (kCVPixelBufferHeightKey, h)] {
                let value: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithUnsignedInt: value];
                let _: () = msg_send![&*attrs, setObject: &*value, forKey: key];
            }
            let output: Allocated<AnyObject> = msg_send![class!(AVPlayerItemVideoOutput), alloc];
            let output: Retained<AnyObject> = msg_send![output, initWithPixelBufferAttributes: &*attrs];
            let _: () = msg_send![item, addOutput: &*output];
            Some((output, size))
        }
    }

    unsafe fn next_frame(output: &AnyObject) -> Option<Frame> {
        unsafe {
            let now: f64 = {
                let info: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
                msg_send![&*info, systemUptime]
            };
            let time: CMTime = msg_send![output, itemTimeForHostTime: now];
            let new: bool = msg_send![output, hasNewPixelBufferForItemTime: time];
            if !new {
                return None;
            }
            let buffer: *mut CVBuffer = msg_send![output, copyPixelBufferForItemTime: time, itemTimeForDisplay: std::ptr::null_mut::<CMTime>()];
            if buffer.is_null() {
                return None;
            }
            let frame = (CVPixelBufferLockBaseAddress(buffer, READ_ONLY) == 0).then(|| {
                let (w, h) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
                let (base, stride) = (CVPixelBufferGetBaseAddress(buffer), CVPixelBufferGetBytesPerRow(buffer));
                let mut bgra = Vec::with_capacity(w * h * 4);
                if !base.is_null() {
                    // Rows can be padded.
                    (0..h).for_each(|y| bgra.extend_from_slice(std::slice::from_raw_parts(base.add(y * stride), w * 4)));
                }
                CVPixelBufferUnlockBaseAddress(buffer, READ_ONLY);
                Frame { width: w as u32, height: h as u32, bgra }
            });
            CVBufferRelease(buffer);
            frame.filter(|f| !f.bgra.is_empty())
        }
    }

    /// `NSError` → message. Formats macOS can't play (webm, mkv, ogg, ...) end up here.
    unsafe fn describe(error: *mut AnyObject) -> String {
        let fallback = "This media format is not supported".to_string();
        if error.is_null() {
            return fallback;
        }
        unsafe {
            let text = |s: *mut AnyObject| {
                let utf8: *const c_char = if s.is_null() { std::ptr::null() } else { msg_send![s, UTF8String] };
                (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
            };
            let (message, reason): (*mut AnyObject, *mut AnyObject) = (msg_send![error, localizedDescription], msg_send![error, localizedFailureReason]);
            match (text(message), text(reason)) {
                (Some(m), Some(r)) => format!("{m}: {r}"),
                (Some(m), None) => m,
                _ => fallback,
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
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
}
