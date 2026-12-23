//! The song any app is playing (Spotify, browser, ...) via the OS media session, plus its controls.
//! On Windows: System Media Transport Controls (`GlobalSystemMediaTransportControlsSessionManager`),
//! the same sessions as the Windows media flyout. On macOS: MediaRemote, the same session as Control Center.
//! No Spotify account or API.
//!
//! All functions block (waiting on WinRT async operations or the macOS helper), so call them from a
//! background thread.
// ponytail: Windows and macOS only; on Linux `now_playing` is always `None`, so the status bar item doesn't
// appear (upgrade: MPRIS over D-Bus). MediaRemote is a private framework: if a macOS update changes it, the
// item disappears and `media_mac.js` has to be adapted.

use std::time::{Duration, SystemTime};

/// State of the media session when queried.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    /// Id of the app owning the session, e.g. `Spotify.exe`.
    pub app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    /// Position at `updated`; the player app only reports it occasionally (Spotify ±4 seconds).
    pub position: Duration,
    /// Zero if the app doesn't report a timeline.
    pub duration: Duration,
    pub updated: SystemTime,
    pub can_play_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
}

impl NowPlaying {
    /// Position at time `now`: the last reported position plus the time elapsed while playing.
    pub fn position_at(&self, now: SystemTime) -> Duration {
        let mut pos = self.position;
        if self.playing {
            pos += now.duration_since(self.updated).unwrap_or_default();
        }
        if self.duration > Duration::ZERO { pos.min(self.duration) } else { pos }
    }

    /// Song identity, to know when the album art needs to be fetched again.
    pub fn track_key(&self) -> String {
        format!("{}\u{1}{}\u{1}{}\u{1}{}", self.app, self.title, self.artist, self.album)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    PlayPause,
    Next,
    Previous,
    Seek(Duration),
}

/// The media session currently active according to the OS, `None` if nothing is playing.
pub fn now_playing() -> Option<NowPlaying> {
    imp::now_playing()
}

/// Album art of the song being played (PNG/JPEG as is from the player app).
pub fn thumbnail() -> Option<Vec<u8>> {
    imp::thumbnail()
}

/// Send a command to the active session; `false` if rejected or there is no session.
pub fn send(command: Command) -> bool {
    imp::send(command)
}

/// Distance from the FILETIME epoch (1601-01-01) to the Unix epoch, in units of 100 ns.
const FILETIME_UNIX_OFFSET: i64 = 116_444_736_000_000_000;

fn ticks_to_duration(ticks: i64) -> Duration {
    Duration::from_nanos(ticks.max(0) as u64 * 100)
}

fn filetime_to_system(ticks: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + ticks_to_duration(ticks - FILETIME_UNIX_OFFSET)
}

#[cfg(windows)]
mod imp {
    use super::{Command, NowPlaying, filetime_to_system, ticks_to_duration};
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    use windows::Storage::Streams::DataReader;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// After a failure the value isn't made again for this long.
    const RETRY: Duration = Duration::from_secs(60);

    /// A value made once and then handed out again, remade at most once per `RETRY`.
    pub(super) struct Kept<T> {
        value: Option<T>,
        failed: Option<Instant>,
    }

    impl<T: Clone> Kept<T> {
        pub(super) const fn new() -> Self {
            Self { value: None, failed: None }
        }

        pub(super) fn get(&mut self, make: impl FnOnce() -> Option<T>) -> Option<T> {
            if self.value.is_none() && !self.failed.is_some_and(|at| at.elapsed() < RETRY) {
                self.value = make();
                self.failed = self.value.is_none().then(Instant::now);
            }
            self.value.clone()
        }

        /// The value stopped working: drop it, and wait `RETRY` before making another.
        pub(super) fn forget(&mut self) {
            (self.value, self.failed) = (None, Some(Instant::now()));
        }
    }

    /// The only manager of this process. A manager keeps listening to the media service (NPSMSvc) after it
    /// is dropped, and each one calls the service back on every session change: a new manager per poll
    /// (one a second) ended, after 7 hours, with ±9,500 threads here waiting on the service, as many in the
    /// service, and both burning CPU. Hence also the pause before replacing a manager that fails.
    static MANAGER: Mutex<Kept<Manager>> = Mutex::new(Kept::new());

    fn manager() -> Option<Manager> {
        let mut kept = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
        kept.get(|| Manager::RequestAsync().ok()?.join().ok())
    }

    /// The session that is playing; if none: Windows' "current" session (the one the user touched last,
    /// could be a paused browser tab while Spotify is playing).
    fn session() -> Option<Session> {
        let manager = manager()?;
        let Ok(all) = manager.GetSessions() else {
            // The service was restarted (or is stuck): this manager's connection is gone.
            MANAGER.lock().unwrap_or_else(|e| e.into_inner()).forget();
            return None;
        };
        let playing = all.into_iter().find(|s| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).ok() == Some(Status::Playing));
        playing.or_else(|| manager.GetCurrentSession().ok())
    }

    pub fn now_playing() -> Option<NowPlaying> {
        let s = session()?;
        let props = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
        let info = s.GetPlaybackInfo().ok()?;
        let controls = info.Controls().ok()?;
        let timeline = s.GetTimelineProperties().ok()?;
        let (start, end) = (timeline.StartTime().ok()?.Duration, timeline.EndTime().ok()?.Duration);
        let flag = |r: windows::core::Result<bool>| r.unwrap_or(false);
        Some(NowPlaying {
            app: s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default(),
            title: props.Title().map(|h| h.to_string()).unwrap_or_default(),
            artist: props.Artist().map(|h| h.to_string()).unwrap_or_default(),
            album: props.AlbumTitle().map(|h| h.to_string()).unwrap_or_default(),
            playing: info.PlaybackStatus().ok() == Some(Status::Playing),
            position: ticks_to_duration(timeline.Position().ok()?.Duration - start),
            duration: ticks_to_duration(end - start),
            updated: filetime_to_system(timeline.LastUpdatedTime().ok()?.UniversalTime),
            can_play_pause: flag(controls.IsPlayPauseToggleEnabled()) || flag(controls.IsPlayEnabled()) || flag(controls.IsPauseEnabled()),
            can_next: flag(controls.IsNextEnabled()),
            can_previous: flag(controls.IsPreviousEnabled()),
            can_seek: flag(controls.IsPlaybackPositionEnabled()) && end > start,
        })
    }

    pub fn thumbnail() -> Option<Vec<u8>> {
        let props = session()?.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
        let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
        let size = u32::try_from(stream.Size().ok()?).ok().filter(|&n| n > 0)?;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        let read = reader.LoadAsync(size).ok()?.join().ok()?;
        let mut bytes = vec![0; read as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        Some(bytes)
    }

    pub fn send(command: Command) -> bool {
        let Some(s) = session() else { return false };
        let op = match command {
            Command::PlayPause => s.TryTogglePlayPauseAsync(),
            Command::Next => s.TrySkipNextAsync(),
            Command::Previous => s.TrySkipPreviousAsync(),
            Command::Seek(pos) => {
                let start = s.GetTimelineProperties().and_then(|t| t.StartTime()).map(|t| t.Duration).unwrap_or(0);
                s.TryChangePlaybackPositionAsync(start + (pos.as_nanos() / 100) as i64)
            }
        };
        op.and_then(|op| op.join()).unwrap_or(false)
    }
}

/// Since macOS 15.4 MediaRemote only answers Apple's own programs, so it is read by a script (`media_mac.js`)
/// in one long-lived `osascript` process: starting one per poll would cost ±150 ms of CPU every second.
#[cfg(target_os = "macos")]
mod imp {
    use super::{Command, NowPlaying};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Stdio};
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant, SystemTime};

    use base64::Engine;
    use serde_json::Value;

    // `MRMediaRemoteCommand`.
    const PLAY: u64 = 0;
    const PAUSE: u64 = 1;
    const TOGGLE: u64 = 2;
    const NEXT: u64 = 4;
    const PREVIOUS: u64 = 5;
    const SEEK: u64 = 24;

    /// A helper that doesn't answer within this time is replaced.
    const TIMEOUT: Duration = Duration::from_secs(4);
    /// Pause after a failure, so a broken helper isn't restarted every poll.
    const RETRY: Duration = Duration::from_secs(60);
    /// The script never drains its autorelease pool, so the process is renewed now and then (±1 hour of polls).
    const MAX_REQUESTS: u32 = 3600;

    struct Helper {
        child: Child,
        stdin: ChildStdin,
        replies: Receiver<String>,
        requests: u32,
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }

    enum State {
        Idle,
        Running(Helper),
        Failed(Instant),
    }

    static STATE: Mutex<State> = Mutex::new(State::Idle);

    impl Helper {
        fn start() -> Option<Helper> {
            let mut child = std::process::Command::new("/usr/bin/osascript")
                .args(["-l", "JavaScript", "-e", include_str!("media_mac.js")])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
            let (tx, replies) = channel();
            // Ends when the helper exits (its stdout closes).
            std::thread::Builder::new()
                .name("media-helper".into())
                .spawn(move || BufReader::new(stdout).lines().map_while(Result::ok).try_for_each(|line| tx.send(line)).ok())
                .ok()?;
            Some(Helper { child, stdin, replies, requests: 0 })
        }

        fn ask(&mut self, request: &str) -> Option<Value> {
            self.requests += 1;
            writeln!(self.stdin, "{request}").ok()?;
            serde_json::from_str(&self.replies.recv_timeout(TIMEOUT).ok()?).ok()
        }
    }

    fn ask(request: &str) -> Option<Value> {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        match &*state {
            State::Running(h) if h.requests < MAX_REQUESTS => {}
            State::Failed(at) if at.elapsed() < RETRY => return None,
            _ => *state = Helper::start().map_or_else(|| State::Failed(Instant::now()), State::Running),
        }
        let State::Running(helper) = &mut *state else { return None };
        let reply = helper.ask(request);
        if reply.is_none() {
            *state = State::Failed(Instant::now());
        }
        reply
    }

    pub(super) fn parse(v: &Value) -> Option<NowPlaying> {
        let text = |key: &str| v[key].as_str().unwrap_or_default().to_string();
        let time = |key: &str| Duration::try_from_secs_f64(v[key].as_f64().unwrap_or(0.)).unwrap_or_default();
        let title = v["title"].as_str()?.to_string();
        let can = |command: u64| v["commands"].as_array().is_some_and(|c| c.iter().any(|c| c.as_u64() == Some(command)));
        let duration = time("duration");
        Some(NowPlaying {
            app: text("app"),
            title,
            artist: text("artist"),
            album: text("album"),
            playing: v["playing"].as_bool().unwrap_or(false),
            position: time("position"),
            duration,
            updated: v["updated"].as_f64().map_or_else(SystemTime::now, |_| SystemTime::UNIX_EPOCH + time("updated")),
            can_play_pause: can(TOGGLE) || can(PLAY) || can(PAUSE),
            can_next: can(NEXT),
            can_previous: can(PREVIOUS),
            can_seek: can(SEEK) && duration > Duration::ZERO,
        })
    }

    pub fn now_playing() -> Option<NowPlaying> {
        parse(&ask("now")?)
    }

    pub fn thumbnail() -> Option<Vec<u8>> {
        base64::engine::general_purpose::STANDARD.decode(ask("art")?.as_str()?).ok()
    }

    pub fn send(command: Command) -> bool {
        let request = match command {
            Command::PlayPause => format!("command {TOGGLE}"),
            Command::Next => format!("command {NEXT}"),
            Command::Previous => format!("command {PREVIOUS}"),
            Command::Seek(pos) => format!("seek {}", pos.as_secs_f64()),
        };
        ask(&request).and_then(|v| v.as_bool()).unwrap_or(false)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::{Command, NowPlaying};

    pub fn now_playing() -> Option<NowPlaying> {
        None
    }

    pub fn thumbnail() -> Option<Vec<u8>> {
        None
    }

    pub fn send(_: Command) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(playing: bool) -> NowPlaying {
        NowPlaying {
            app: "Spotify.exe".into(),
            title: "Song".into(),
            artist: "Band".into(),
            album: "Album".into(),
            playing,
            position: Duration::from_secs(36),
            duration: Duration::from_secs(187),
            updated: SystemTime::UNIX_EPOCH + Duration::from_secs(1000),
            can_play_pause: true,
            can_next: true,
            can_previous: true,
            can_seek: true,
        }
    }

    #[test]
    fn position_advances_only_while_playing_and_stops_at_the_end() {
        let at = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(track(true).position_at(at(1004)), Duration::from_secs(40));
        assert_eq!(track(false).position_at(at(1004)), Duration::from_secs(36));
        assert_eq!(track(true).position_at(at(5000)), Duration::from_secs(187));
        // A clock going backwards (a report from the future) doesn't make the position decrease.
        assert_eq!(track(true).position_at(at(990)), Duration::from_secs(36));
    }

    /// Against the real media session: `cargo test -p platform --features media -- --ignored --nocapture media`.
    #[test]
    #[ignore]
    fn reads_the_live_session() {
        let now = now_playing().expect("no active media session");
        println!("{now:#?}\ncurrent position: {:?}", now.position_at(SystemTime::now()));
        println!("thumbnail: {:?} byte", thumbnail().map(|b| b.len()));
    }

    #[test]
    fn filetime_converts_to_unix_time() {
        let ticks = FILETIME_UNIX_OFFSET + 1_797_000_000 * 10_000_000;
        assert_eq!(filetime_to_system(ticks), SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_000_000));
        assert_eq!(ticks_to_duration(-5), Duration::ZERO);
    }

    #[cfg(windows)]
    #[test]
    fn manager_is_made_once_and_not_remade_right_after_a_failure() {
        let mut made = 0;
        let mut kept = imp::Kept::new();
        for _ in 0..3 {
            assert_eq!(kept.get(|| { made += 1; Some(7) }), Some(7));
        }
        assert_eq!(made, 1);
        kept.forget();
        assert_eq!(kept.get(|| { made += 1; Some(7) }), None);
        let mut failing = imp::Kept::<u8>::new();
        for _ in 0..3 {
            assert_eq!(failing.get(|| { made += 1; None }), None);
        }
        assert_eq!(made, 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn parses_the_macos_helper_reply() {
        let reply = serde_json::json!({
            "app": "com.spotify.client", "title": "Song", "artist": "Band", "album": "", "playing": true,
            "position": 25.5, "duration": 200.0, "updated": 1_000.0, "commands": [0, 1, 2, 4, 24],
        });
        let now = imp::parse(&reply).unwrap();
        assert_eq!((now.app.as_str(), now.title.as_str(), now.playing), ("com.spotify.client", "Song", true));
        assert_eq!(now.position_at(SystemTime::UNIX_EPOCH + Duration::from_secs(1_010)), Duration::from_millis(35_500));
        assert_eq!((now.can_play_pause, now.can_next, now.can_previous, now.can_seek), (true, true, false, true));
        // A live stream has no duration: nothing to seek in.
        let live = serde_json::json!({"title": "Radio", "commands": [2, 24]});
        assert!(!imp::parse(&live).unwrap().can_seek);
        assert_eq!(imp::parse(&serde_json::Value::Null), None);
    }
}
