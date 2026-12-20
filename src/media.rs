//! Windows SMTC music-only session follower (Spotify, Apple Music, YouTube Music, etc.).

use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

pub const ART_PX: u32 = 128;
const BURST: Duration = Duration::from_millis(100);
const ART_RETRY: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Artwork {
    pub size: u32,
    pub bgra: Vec<u8>,
    pub id: u64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MediaSession {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub can_previous: bool,
    pub can_next: bool,
    pub can_toggle: bool,
    #[serde(skip)]
    pub artwork: Option<Arc<Artwork>>,
}

impl PartialEq for MediaSession {
    fn eq(&self, o: &Self) -> bool {
        self.app == o.app
            && self.title == o.title
            && self.artist == o.artist
            && self.playing == o.playing
            && self.can_previous == o.can_previous
            && self.can_next == o.can_next
            && self.can_toggle == o.can_toggle
            && self.artwork.as_ref().map(|a| a.id) == o.artwork.as_ref().map(|a| a.id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timeline {
    pub duration_ms: u64,
    pub position_ms: u64,
    pub at: Instant,
}

impl Timeline {
    pub fn position_at(&self, now: Instant, playing: bool) -> u64 {
        let moved = if playing { now.saturating_duration_since(self.at).as_millis() as u64 } else { 0 };
        self.position_ms.saturating_add(moved).min(self.duration_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MediaSnapshot {
    pub session: Option<MediaSession>,
    pub timeline: Option<Timeline>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Previous,
    PlayPause,
    Next,
}

pub fn app_name(aumid: &str) -> String {
    let s = aumid.trim();
    let tail = s.rsplit_once('!').map_or(s, |(_, app)| app);
    let tail = tail.rsplit(['\\', '/']).next().unwrap_or(tail);
    let lower = tail.to_ascii_lowercase();
    let tail = if lower.ends_with(".exe") { &tail[..tail.len() - 4] } else { tail };
    let tail = if s.contains('!') { tail } else { tail.split('_').next().unwrap_or(tail) };
    let name = tail.rsplit('.').find(|p| !p.is_empty()).unwrap_or(tail);
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

pub fn is_dedicated_music_app(aumid: &str) -> bool {
    let raw = aumid.trim().to_ascii_lowercase();
    let app = app_name(aumid).to_ascii_lowercase();
    const MUSIC_TOKENS: &[&str] = &[
        "spotify",
        "applemusic",
        "apple music",
        "itunes",
        "cider",
        "youtubemusic",
        "youtube music",
        "ytmdesktop",
        "youtube-music",
        "pear-desktop",
        "cinhimbnkkaeohfgghhklpknlkffjgod",
        "tidal",
        "deezer",
        "amazonmusic",
        "amazon music",
        "qobuz",
        "soundcloud",
        "foobar2000",
        "musicbee",
        "aimp",
        "winamp",
        "dopamine",
    ];
    MUSIC_TOKENS.iter().any(|tok| raw.contains(tok) || app.contains(tok))
}

pub fn is_browser_app(aumid: &str) -> bool {
    let raw = aumid.trim().to_ascii_lowercase();
    let app = app_name(aumid).to_ascii_lowercase();
    const BROWSERS: &[&str] = &[
        "chrome", "msedge", "edge", "brave", "firefox", "opera", "vivaldi", "zen", "arc", "waterfox", "floorp", "librewolf", "chromium", "thorium", "yandex",
    ];
    BROWSERS.iter().any(|b| app == *b || raw.contains(b))
}

pub fn is_music_source(aumid: &str, album: &str) -> bool {
    is_dedicated_music_app(aumid) || (is_browser_app(aumid) && !album.trim().is_empty())
}

pub fn timeline_of(start: i64, end: i64, position: i64, age: i64, now: Instant) -> Option<Timeline> {
    let length = end.checked_sub(start).filter(|l| *l >= 10_000)?;
    let age = Duration::from_nanos((age.max(0) as u64).saturating_mul(100));
    let at = now.checked_sub(age).unwrap_or(now);
    let relative = position.saturating_sub(start).clamp(0, length);
    Some(Timeline { duration_ms: (length / 10_000) as u64, position_ms: (relative / 10_000) as u64, at })
}

fn now_ticks() -> i64 {
    const TO_1970: i64 = 116_444_736_000_000_000;
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| TO_1970 + (d.as_nanos() / 100) as i64).unwrap_or(0)
}

pub fn decode_artwork(bytes: &[u8], size: u32, id: u64) -> Option<Artwork> {
    let img = image::load_from_memory(bytes).ok()?;
    let fitted = img.resize_to_fill(size, size, image::imageops::FilterType::Triangle);
    let mut bgra = fitted.to_rgba8().into_raw();
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Artwork { size, bgra, id })
}

fn stream_bytes(r: &IRandomAccessStreamReference) -> Option<Vec<u8>> {
    let stream = r.OpenReadAsync().ok()?.join().ok()?;
    let size = u32::try_from(stream.Size().ok()?).ok().filter(|&n| n > 0 && n <= 8 * 1024 * 1024)?;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    reader.LoadAsync(size).ok()?.join().ok()?;
    let mut buf = vec![0u8; size as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

enum Msg {
    Read,
    Transport(Transport),
    Quit,
}

pub struct Media {
    tx: Sender<Msg>,
}

impl Media {
    pub fn transport(&self, t: Transport) {
        let _ = self.tx.send(Msg::Transport(t));
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
    }
}

pub fn subscribe_music(callback: impl Fn(&MediaSnapshot) + Send + Sync + 'static) -> Media {
    let (tx, rx) = channel::<Msg>();
    let wake = tx.clone();
    let _ = std::thread::Builder::new().name("dl-media".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let Some(mgr) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok().and_then(|o| o.join().ok()) else {
            callback(&MediaSnapshot::default());
            return;
        };
        let (w1, w2) = (wake.clone(), wake.clone());
        let t_sessions = mgr.SessionsChanged(&TypedEventHandler::new(move |_, _| { let _ = w1.send(Msg::Read); Ok(()) })).ok();
        let t_current = mgr.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| { let _ = w2.send(Msg::Read); Ok(()) })).ok();

        let mut reader = Reader::new(wake);
        let mut last: Option<MediaSnapshot> = None;
        let mut emit = |snap: MediaSnapshot| {
            if last.as_ref() != Some(&snap) {
                callback(&snap);
                last = Some(snap);
            }
        };
        emit(reader.read(&mgr));

        'run: while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Quit => break,
                Msg::Transport(t) => {
                    reader.send(t);
                    continue;
                }
                Msg::Read => {}
            }
            // Continuous timeline events must not postpone reads indefinitely.
            let deadline = Instant::now() + BURST;
            while Instant::now() < deadline {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Msg::Quit) => break 'run,
                    Ok(Msg::Transport(t)) => reader.send(t),
                    Ok(Msg::Read) => continue,
                    Err(_) => break,
                }
            }
            emit(reader.read(&mgr));
        }
        reader.leave();
        if let Some(t) = t_sessions {
            let _ = mgr.RemoveSessionsChanged(t);
        }
        if let Some(t) = t_current {
            let _ = mgr.RemoveCurrentSessionChanged(t);
        }
    });
    Media { tx }
}

struct Reader {
    wake: Sender<Msg>,
    current: Option<(GlobalSystemMediaTransportControlsSession, String, i64, i64, i64)>,
    art_key: Option<(String, String, String)>,
    art: Option<Arc<Artwork>>,
    art_fresh: bool,
    art_misses: u8,
    next_id: u64,
}

fn id_of(s: &GlobalSystemMediaTransportControlsSession) -> String {
    s.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default()
}

impl Reader {
    fn new(wake: Sender<Msg>) -> Self {
        Self { wake, current: None, art_key: None, art: None, art_fresh: false, art_misses: 0, next_id: 1 }
    }

    fn pick(&self, mgr: &GlobalSystemMediaTransportControlsSessionManager) -> Option<GlobalSystemMediaTransportControlsSession> {
        let all: Vec<_> = mgr.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
        let sys_cur = mgr.GetCurrentSession().ok().map(|s| id_of(&s));
        let prev_id = self.current.as_ref().map(|(_, id, ..)| id.as_str());

        all.iter()
            .filter_map(|s| {
                let id = id_of(s);
                let allowed = is_dedicated_music_app(&id)
                    || (is_browser_app(&id) && {
                        let album = s
                            .TryGetMediaPropertiesAsync()
                            .ok()
                            .and_then(|op| op.join().ok())
                            .and_then(|p| p.AlbumTitle().ok())
                            .map(|a| a.to_string())
                            .unwrap_or_default();
                        is_music_source(&id, &album)
                    });
                if !allowed {
                    return None;
                }
                let playing = s.GetPlaybackInfo().ok().and_then(|i| i.PlaybackStatus().ok())
                    == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
                let score = match (playing, sys_cur.as_deref() == Some(id.as_str()), prev_id == Some(id.as_str())) {
                    (true, true, _) => 4u8,
                    (true, false, _) => 3,
                    (false, true, _) => 2,
                    (false, false, true) => 1,
                    _ => 0,
                };
                Some((score, s.clone()))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, s)| s)
    }

    fn read(&mut self, mgr: &GlobalSystemMediaTransportControlsSessionManager) -> MediaSnapshot {
        let Some(session) = self.pick(mgr) else {
            self.leave();
            self.art_key = None;
            self.art = None;
            return MediaSnapshot::default();
        };
        let id = id_of(&session);
        if self.current.as_ref().is_none_or(|(s, ..)| *s != session) {
            self.leave();
            let (a, b, c) = (self.wake.clone(), self.wake.clone(), self.wake.clone());
            let t1 = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| { let _ = a.send(Msg::Read); Ok(()) })).unwrap_or(0);
            let t2 = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| { let _ = b.send(Msg::Read); Ok(()) })).unwrap_or(0);
            let t3 = session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| { let _ = c.send(Msg::Read); Ok(()) })).unwrap_or(0);
            self.current = Some((session.clone(), id.clone(), t1, t2, t3));
        }

        let app = app_name(&id);
        let (playing, can_previous, can_next, can_toggle) = match session.GetPlaybackInfo() {
            Ok(info) => {
                let c = info.Controls().ok();
                let flag = |f: fn(&windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackControls) -> windows::core::Result<bool>| {
                    c.as_ref().and_then(|c| f(c).ok()).unwrap_or(false)
                };
                (
                    info.PlaybackStatus().ok() == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing),
                    flag(|c| c.IsPreviousEnabled()),
                    flag(|c| c.IsNextEnabled()),
                    flag(|c| c.IsPlayPauseToggleEnabled()) || flag(|c| c.IsPlayEnabled()) || flag(|c| c.IsPauseEnabled()),
                )
            }
            Err(_) => (false, false, false, false),
        };

        let (mut title, mut artist) = (String::new(), String::new());
        if let Some(props) = session.TryGetMediaPropertiesAsync().ok().and_then(|op| op.join().ok()) {
            title = props.Title().map(|s| s.to_string()).unwrap_or_default();
            artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
            let key = (app.clone(), title.clone(), artist.clone());
            if self.art_key.as_ref() != Some(&key) || !self.art_fresh {
                if self.art_key.as_ref() != Some(&key) {
                    self.art_misses = 0;
                }
                let same_app = self.art_key.as_ref().is_some_and(|k| k.0 == key.0);
                self.art_key = Some(key);
                match props.Thumbnail().ok().and_then(|t| stream_bytes(&t)).and_then(|b| decode_artwork(&b, ART_PX, self.next_id)) {
                    Some(art) => {
                        self.next_id += 1;
                        self.art = Some(Arc::new(art));
                        self.art_fresh = true;
                        self.art_misses = 0;
                    }
                    None => {
                        self.art_fresh = false;
                        self.art_misses = self.art_misses.saturating_add(1);
                        if same_app && self.art.is_some() && self.art_misses < 2 {
                            let wake = self.wake.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(ART_RETRY);
                                let _ = wake.send(Msg::Read);
                            });
                        } else {
                            self.art = None;
                        }
                    }
                }
            }
        }

        let timeline = session.GetTimelineProperties().ok().and_then(|t| {
            let ticks = |v: windows::core::Result<windows::Foundation::TimeSpan>| v.map(|d| d.Duration).unwrap_or(0);
            let updated = t.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0);
            let age = if updated > 0 { now_ticks().saturating_sub(updated) } else { 0 };
            timeline_of(ticks(t.StartTime()), ticks(t.EndTime()), ticks(t.Position()), age, Instant::now())
        });

        MediaSnapshot {
            session: Some(MediaSession { app, title, artist, playing, can_previous, can_next, can_toggle, artwork: self.art.clone() }),
            timeline,
        }
    }

    fn send(&self, t: Transport) {
        if let Some((s, ..)) = self.current.as_ref() {
            let _ = match t {
                Transport::Previous => s.TrySkipPreviousAsync(),
                Transport::PlayPause => s.TryTogglePlayPauseAsync(),
                Transport::Next => s.TrySkipNextAsync(),
            };
        }
    }

    fn leave(&mut self) {
        if let Some((s, _, t1, t2, t3)) = self.current.take() {
            let _ = s.RemovePlaybackInfoChanged(t1);
            let _ = s.RemoveMediaPropertiesChanged(t2);
            let _ = s.RemoveTimelinePropertiesChanged(t3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_compensates_for_latency_only_while_playing() {
        let now = Instant::now();
        let tl = timeline_of(10_000, 50_010_000, 20_010_000, 1_000_000, now).unwrap();
        assert_eq!(tl.position_at(now, true), 2100);
        assert_eq!(tl.position_at(now + Duration::from_secs(1), false), 2000);
        assert_eq!(tl.position_at(now + Duration::from_secs(8), true), 5000);
        assert!(timeline_of(0, 0, 0, 0, now).is_none());
        assert_eq!(timeline_of(1, 50_000, i64::MIN, -1, now).unwrap().position_ms, 0);
    }

    #[test]
    fn filters_music_players_and_rejects_regular_videos() {
        assert!(is_music_source("Spotify.exe", ""));
        assert!(is_music_source("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", ""));
        assert!(is_music_source("Chrome._crx_cinhimbnkkaeohfgghhklpknlkffjgod", ""));
        assert!(is_music_source("chrome.exe", "Discovery"));
        assert!(!is_music_source("chrome.exe", ""));
        assert!(!is_music_source("vlc.exe", "Movie"));
        assert!(!is_music_source("Discord.exe", ""));
    }
}
