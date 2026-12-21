//! Audio tap for the spectrum: captures the sound currently going to the speakers and turns it
//! into bar heights per frequency band. On Windows via WASAPI loopback: all system sound
//! (Now Playing, other apps) or only the sound of one process and its children (Tubruk's own audio tab,
//! Windows 10 2004+). Capture and FFT run on a thread owned by [`Tap`]; the UI only reads the latest levels.
// ponytail: Windows only; on other OSes the thread stops right away and levels are always zero (the UI uses
// a fake waveform). macOS upgrade: ScreenCaptureKit audio (13+) or Core Audio process tap (14.2+).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The sound being tapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Everything going to the default speaker.
    System,
    /// Only this editor process (and its child processes).
    ThisProcess,
}

/// FFT window length: 2048 samples at 44.1 kHz = ±46 ms, resolution ±21 Hz per bin.
const WINDOW: usize = 2048;
const RATE: u32 = 44_100;
/// Lowest and highest spectrum band (Hz), split logarithmically.
const LOW: f32 = 40.;
const HIGH: f32 = 16_000.;
/// dB range mapped to 0..1.
const FLOOR_DB: f32 = -72.;
const CEIL_DB: f32 = -12.;
/// Bar fall speed (full height per second); rising is almost instant.
const FALL: f32 = 1.6;

struct State {
    /// Last mono samples, circular; `head` = next write position.
    ring: Vec<f32>,
    head: usize,
    levels: Vec<f32>,
    error: Option<String>,
}

/// An active tap. Capture stops when dropped.
pub struct Tap {
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Tap {
    /// Start tapping `source`, producing `bands` bands.
    pub fn new(source: Source, bands: usize) -> Tap {
        let state = Arc::new(Mutex::new(State { ring: vec![0.; WINDOW], head: 0, levels: vec![0.; bands], error: None }));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (state.clone(), stop.clone());
        let spawned = std::thread::Builder::new().name("audio-tap".into()).spawn(move || {
            if let Err(e) = imp::run(source, &s, &st) {
                s.lock().unwrap().error = Some(e);
            }
        });
        if let Err(e) = spawned {
            state.lock().unwrap().error = Some(e.to_string());
        }
        Tap { state, stop }
    }

    /// Height of each band 0..1, already smoothed.
    pub fn levels(&self) -> Vec<f32> {
        self.state.lock().unwrap().levels.clone()
    }

    /// `Some` if capture failed (OS too old, no audio device, ...).
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl State {
    fn push(&mut self, samples: impl IntoIterator<Item = f32>) {
        for s in samples {
            self.ring[self.head] = s;
            self.head = (self.head + 1) % WINDOW;
        }
    }

    /// Compute new levels from the last window; `dt` = time since the previous computation.
    fn analyze(&mut self, dt: f32) {
        let window: Vec<f32> = (0..WINDOW).map(|i| self.ring[(self.head + i) % WINDOW]).collect();
        let target = bands(&window, self.levels.len());
        for (level, new) in self.levels.iter_mut().zip(target) {
            *level = if new > *level { *level + (new - *level) * 0.7 } else { (*level - FALL * dt).max(new) };
        }
    }
}

/// Heights of `n` bands 0..1 from one window of mono samples at `RATE` Hz: Hann-windowed FFT, maximum
/// magnitude per logarithmic band, in dB with a +3 dB/octave tilt (music gets weaker at
/// high frequencies; without this the right bars almost always stay still).
fn bands(samples: &[f32], n: usize) -> Vec<f32> {
    let len = samples.len();
    let hann = |i: usize| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / len as f32).cos();
    let mut re: Vec<f32> = samples.iter().enumerate().map(|(i, s)| s * hann(i)).collect();
    let mut im = vec![0.; len];
    fft(&mut re, &mut im);
    // A sine of amplitude 1 → magnitude len/4 after the Hann window; normalized to 0 dB.
    let scale = 4. / len as f32;
    let hz_per_bin = RATE as f32 / len as f32;
    (0..n)
        .map(|b| {
            let edge = |k: f32| LOW * (HIGH / LOW).powf(k / n as f32);
            let (from, to) = (edge(b as f32), edge(b as f32 + 1.));
            let first = ((from / hz_per_bin) as usize).max(1);
            let last = ((to / hz_per_bin) as usize).max(first).min(len / 2 - 1);
            let mag = (first..=last).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt() * scale).fold(0., f32::max);
            let db = 20. * mag.max(1e-9).log10() + 3. * ((from * to).sqrt() / 1000.).log2();
            ((db - FLOOR_DB) / (CEIL_DB - FLOOR_DB)).clamp(0., 1.)
        })
        .collect()
}

/// Iterative in-place radix-2 FFT; the length must be a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut size = 2;
    while size <= n {
        let step = -std::f32::consts::TAU / size as f32;
        for start in (0..n).step_by(size) {
            for k in 0..size / 2 {
                let (s, c) = (step * k as f32).sin_cos();
                let (a, b) = (start + k, start + k + size / 2);
                let (tr, ti) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
            }
        }
        size <<= 1;
    }
}

/// Analysis interval; WASAPI loopback delivers no packets at all during silence, so the ring is filled with zeros
/// if packets stop for longer than this.
const TICK: Duration = Duration::from_millis(16);

#[cfg(windows)]
mod imp {
    use super::{Instant, RATE, Source, State, TICK};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::Win32::System::Variant::VT_BLOB;
    use windows::core::{HRESULT, IUnknown, Interface, Ref, implement};

    /// Receiver of the `ActivateAudioInterfaceAsync` result; `#[implement]` is already agile.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Activated(Mutex<Option<mpsc::Sender<windows::core::Result<IAudioClient>>>>);

    impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
        fn ActivateCompleted(&self, operation: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
            let result = (|| unsafe {
                let (mut hr, mut unknown) = (HRESULT(0), None::<IUnknown>);
                operation.ok()?.GetActivateResult(&mut hr, &mut unknown)?;
                hr.ok()?;
                unknown.ok_or_else(|| windows::core::Error::from(E_FAIL))?.cast::<IAudioClient>()
            })();
            if let Some(tx) = self.0.lock().unwrap().take() {
                tx.send(result).ok();
            }
            Ok(())
        }
    }

    pub(super) fn run(source: Source, state: &Arc<Mutex<State>>, stop: &AtomicBool) -> Result<(), String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| e.message())?;
            let result = capture(source, state, stop).map_err(|e| e.message());
            CoUninitialize();
            result
        }
    }

    unsafe fn client(source: Source) -> windows::core::Result<IAudioClient> {
        unsafe {
            match source {
                Source::System => {
                    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                    devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)
                }
                Source::ThisProcess => {
                    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: std::process::id(), ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE },
                        },
                    };
                    // `ManuallyDrop`: PROPVARIANT's `Drop` calls `PropVariantClear`, which would free
                    // the blob owned by this stack (heap corruption).
                    let mut variant = std::mem::ManuallyDrop::new(PROPVARIANT::default());
                    (*variant.Anonymous.Anonymous).vt = VT_BLOB;
                    (*variant.Anonymous.Anonymous).Anonymous.blob = BLOB { cbSize: size_of_val(&params) as u32, pBlobData: &mut params as *mut _ as *mut u8 };
                    let (tx, rx) = mpsc::channel();
                    let handler: IActivateAudioInterfaceCompletionHandler = Activated(Mutex::new(Some(tx))).into();
                    let _operation = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*variant), &handler)?;
                    rx.recv_timeout(std::time::Duration::from_secs(5)).map_err(|_| windows::core::Error::from(E_FAIL))?
                }
            }
        }
    }

    unsafe fn capture(source: Source, state: &Arc<Mutex<State>>, stop: &AtomicBool) -> windows::core::Result<()> {
        unsafe {
            let client = client(source)?;
            // Process loopback has no `GetMixFormat`; our own format, converted by WASAPI.
            let format = WAVEFORMATEX { wFormatTag: WAVE_FORMAT_PCM as u16, nChannels: 2, nSamplesPerSec: RATE, nAvgBytesPerSec: RATE * 4, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
            let event: HANDLE = CreateEventW(None, false, false, None)?;
            let result = (|| {
                client.SetEventHandle(event)?;
                let reader: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                let (mut last, mut heard) = (Instant::now(), Instant::now());
                while !stop.load(Ordering::Relaxed) {
                    WaitForSingleObject(event, TICK.as_millis() as u32);
                    let mut got = false;
                    while reader.GetNextPacketSize()? > 0 {
                        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                        reader.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                        let pcm = std::slice::from_raw_parts(data as *const i16, frames as usize * 2);
                        let mono = pcm.as_chunks::<2>().0.iter().map(|&[l, r]| if silent { 0. } else { (l as f32 + r as f32) / 65_536. });
                        state.lock().unwrap().push(mono);
                        reader.ReleaseBuffer(frames)?;
                        got = true;
                    }
                    let now = Instant::now();
                    let mut state = state.lock().unwrap();
                    if got {
                        heard = now;
                    } else if now - heard > TICK * 3 {
                        state.push(std::iter::repeat_n(0., super::WINDOW));
                    }
                    if now - last >= TICK {
                        state.analyze((now - last).as_secs_f32());
                        last = now;
                    }
                }
                client.Stop()
            })();
            CloseHandle(event).ok();
            result
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Source, State};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    pub(super) fn run(_: Source, _: &Arc<Mutex<State>>, _: &AtomicBool) -> Result<(), String> {
        Err("Audio capture is not supported on this platform yet".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, amp: f32) -> Vec<f32> {
        (0..WINDOW).map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    #[test]
    fn sine_peaks_in_its_band() {
        let n = 36;
        let levels = bands(&sine(1000., 0.5), n);
        let peak = levels.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        let band = ((1000f32 / LOW).ln() / (HIGH / LOW).ln() * n as f32) as usize;
        assert!(peak.abs_diff(band) <= 1, "peak at band {peak}, expected ±{band}: {levels:?}");
        assert!(levels[peak] > 0.8);
        assert!(levels[0] < 0.2 && levels[n - 1] < 0.2);
    }

    #[test]
    fn silence_is_flat_and_bars_fall_slowly() {
        assert!(bands(&vec![0.; WINDOW], 12).iter().all(|&l| l == 0.));
        let mut state = State { ring: sine(1000., 0.5), head: 0, levels: vec![0.; 36], error: None };
        state.analyze(0.016);
        let high = state.levels.iter().cloned().fold(0., f32::max);
        state.push(std::iter::repeat_n(0., WINDOW));
        state.analyze(0.1);
        let after = state.levels.iter().cloned().fold(0., f32::max);
        assert!(after < high && after > high - 0.2, "{high} → {after}");
    }

    /// Against real WASAPI (play a song first): `cargo test -p platform --features audio -- --ignored --nocapture audio`.
    /// `TAP=own` taps the test process itself (only checks process loopback activation).
    #[test]
    #[ignore]
    fn captures_real_audio() {
        let own = std::env::var("TAP").is_ok_and(|v| v == "own");
        let tap = Tap::new(if own { Source::ThisProcess } else { Source::System }, 36);
        std::thread::sleep(Duration::from_secs(2));
        println!("{:?} {:?}", tap.error(), tap.levels());
        assert_eq!(tap.error(), None);
        assert!(own || tap.levels().iter().any(|&l| l > 0.), "no sound; play a song first");
    }
}
