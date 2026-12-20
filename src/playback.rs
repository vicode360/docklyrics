//! Timing and in-memory lookup state, independent of the native window.
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::SharedString;

use crate::lyrics::TrackLyrics;
use crate::media::{MediaSession, Timeline};

const CACHE_LIMIT: usize = 20;

#[derive(Clone, PartialEq, Eq)]
pub struct TrackKey {
    pub title: String,
    pub artist: String,
    pub duration_ms: Option<u64>,
}

impl TrackKey {
    pub fn new(title: &str, artist: &str, duration_ms: Option<u64>) -> Option<Self> {
        let title = title.trim();
        (!title.is_empty()).then(|| Self {
            title: title.into(),
            artist: artist.trim().into(),
            // Match LRCLIB's precision. Some players report small duration changes.
            duration_ms: duration_ms.filter(|&d| d > 0).map(|d| (d.saturating_add(500) / 1000) * 1000),
        })
    }
}

#[derive(Default)]
pub struct LyricsCache(VecDeque<(TrackKey, Arc<TrackLyrics>)>);

impl LyricsCache {
    pub fn get(&mut self, key: &TrackKey) -> Option<Arc<TrackLyrics>> {
        let idx = self.0.iter().position(|(k, _)| k == key)?;
        let entry = self.0.remove(idx)?;
        let lyrics = entry.1.clone();
        self.0.push_front(entry);
        Some(lyrics)
    }

    pub fn insert(&mut self, key: TrackKey, lyrics: Arc<TrackLyrics>) {
        self.0.retain(|(k, _)| k != &key);
        self.0.push_front((key, lyrics));
        self.0.truncate(CACHE_LIMIT);
    }
}

#[derive(Default, PartialEq)]
pub struct Cue {
    pub primary: SharedString,
    pub secondary: SharedString,
    start_ms: u64,
    end_ms: Option<u64>,
    timed: bool,
}

impl Cue {
    pub fn looping(&self) -> bool { !self.timed }

    pub fn new(session: &MediaSession, lyrics: Option<&TrackLyrics>, position: u64, delay: i64) -> Self {
        let title = session.title.trim();
        let artist = session.artist.trim();
        if let Some(line) = lyrics.and_then(|tl| tl.at(position, delay)) {
            let primary = if line.current.is_empty() { title } else { line.current };
            let secondary = match line.next {
                Some(next) => next.to_owned(),
                None if line.current.is_empty() => artist.to_owned(),
                None if artist.is_empty() => title.to_owned(),
                None => format!("{title} · {artist}"),
            };
            return Self {
                primary: primary.to_owned().into(),
                secondary: secondary.into(),
                start_ms: line.start_ms,
                end_ms: line.end_ms,
                timed: true,
            };
        }
        let subtitle = if lyrics.is_some_and(|l| l.instrumental) {
            if artist.is_empty() { "♪ Instrumental".to_owned() } else { format!("♪ {artist}") }
        } else {
            artist.to_owned()
        };
        Self { primary: title.to_owned().into(), secondary: subtitle.into(), ..Self::default() }
    }

    pub fn next_change(&self, position: u64, duration: u64, playing: bool) -> Option<Duration> {
        let end = self.end_ms?;
        (playing && position < end && end <= duration).then(|| Duration::from_millis(end - position))
    }

    pub fn scroll_clock(&self, timeline: Option<Timeline>, now: Instant, playing: bool, fallback_ms: u64) -> (u64, u64) {
        if let Some(t) = timeline {
            let pos = t.position_at(now, playing);
            if self.timed {
                let end = self.end_ms.unwrap_or(t.duration_ms);
                return (pos.saturating_sub(self.start_ms), end.saturating_sub(self.start_ms));
            }
            return (pos % 8_000, 8_000);
        }
        (fallback_ms % 8_000, 8_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_reuses_recent_tracks_but_distinguishes_versions() {
        let mut cache = LyricsCache::default();
        let key = |i| TrackKey::new(" Song ", "Artist", Some(100_000 + i * 1_000)).unwrap();
        let lyrics = Arc::new(TrackLyrics { lines: vec![], instrumental: true });
        for i in 0..CACHE_LIMIT as u64 {
            cache.insert(key(i), lyrics.clone());
        }
        let same = TrackKey::new("Song", "Artist", Some(100_100)).unwrap();
        assert!(Arc::ptr_eq(&cache.get(&same).unwrap(), &lyrics));
        cache.insert(key(30), lyrics);
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        assert!(cache.get(&key(31)).is_none());
    }

    #[test]
    fn only_schedule_reachable_changes_while_playing() {
        let cue = Cue { end_ms: Some(1500), ..Cue::default() };
        assert_eq!(cue.next_change(1200, 2000, true), Some(Duration::from_millis(300)));
        assert_eq!(cue.next_change(1200, 2000, false), None);
        assert_eq!(cue.next_change(1200, 1400, true), None);
        assert_eq!(cue.next_change(1500, 2000, true), None);
        assert_eq!(Cue::default().next_change(100, 2000, true), None);
    }

    #[test]
    fn seeking_back_and_pausing_keep_both_lines_on_the_same_clock() {
        let track = TrackLyrics {
            lines: crate::lyrics::parse_lrc("[00:02]First\n[00:04]Second\n[00:08]"),
            instrumental: false,
        };
        let session = MediaSession {
            title: "Song".into(), artist: "Artist".into(), app: "Player".into(), playing: false,
            can_previous: false, can_next: false, can_toggle: true, artwork: None,
        };
        let cue = |position| Cue::new(&session, Some(&track), position, 250);
        let last = cue(4500);
        assert_eq!(last.primary.as_ref(), "Second");
        let first = cue(2800);
        assert_eq!(first.primary.as_ref(), "First");
        assert_eq!(first.secondary.as_ref(), "Second");
        let now = Instant::now();
        let tl = Timeline { duration_ms: 9000, position_ms: 2800, at: now };
        let later = now + Duration::from_secs(1);
        assert_eq!(first.scroll_clock(Some(tl), later, false, 0), (550, 2000));
        assert_eq!(first.scroll_clock(Some(tl), later, true, 0), (1550, 2000));
        assert_eq!(cue(8250).primary.as_ref(), "Song");
        assert_eq!(cue(8250).secondary.as_ref(), "Artist");
    }
}
