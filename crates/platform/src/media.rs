//! The song any app is playing (Spotify, browser, ...) via the OS media session, plus its controls.
//! On Windows: System Media Transport Controls (`GlobalSystemMediaTransportControlsSessionManager`),
//! the same sessions as the Windows media flyout. No Spotify account or API.
//!
//! All functions block (waiting on WinRT async operations), so call them from a background thread.
// ponytail: Windows only; on other OSes `now_playing` is always `None`, so the status bar item doesn't appear.
// Upgrade for macOS: AppleScript to Spotify/Music (`osascript`), or MediaRemote (private framework).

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

    /// The session that is playing; if none: Windows' "current" session (the one the user touched last,
    /// could be a paused browser tab while Spotify is playing).
    fn session() -> Option<Session> {
        let manager = Manager::RequestAsync().ok()?.join().ok()?;
        let playing = manager.GetSessions().ok().and_then(|all| {
            all.into_iter().find(|s| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).ok() == Some(Status::Playing))
        });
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

#[cfg(not(windows))]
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
}
