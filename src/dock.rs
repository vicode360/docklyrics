//! Only send display data after the Dock acknowledges this installed add-on.
//! All pipe writes are ordered off the UI thread, including hide and quit.
use std::time::{Duration, Instant};

use rf_win::single_instance;
use serde::Serialize;

use crate::media::{Artwork, MediaSession};
use crate::Cue;

pub(crate) const INTERVAL: Duration = Duration::from_secs(4);
const DOCK: &str = "rustyfiles-dock";

#[derive(Serialize)]
struct Frame {
    primary: String,
    secondary: String,
    playing: bool,
    can_previous: bool,
    can_toggle: bool,
    can_next: bool,
    elapsed_ms: u64,
    duration_ms: u64,
    looping: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    art: Option<Vec<u8>>,
}

fn line(s: &str) -> String {
    s.chars().take(512).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn thumbnail(a: &Artwork) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(a.size, a.size, a.bgra.clone())?;
    Some(image::imageops::resize(&img, 40, 40, image::imageops::FilterType::Triangle).into_raw())
}

#[derive(Default)]
pub struct Link {
    pub last_ack: Option<Instant>,
    art: Option<u64>,
    visible: bool,
    pub failed: bool,
}

impl Link {
    pub fn connected(&self) -> bool { self.last_ack.is_some() }

    // Only the playback worker writes to the Dock, preserving command order.
    pub fn send(&mut self, payload: &str) {
        self.failed = !single_instance::send_to(DOCK, &format!("docklyrics/1 {payload}"));
    }

    pub fn clear(&mut self) {
        self.art = None;
        self.visible = false;
    }

    pub fn hide(&mut self) {
        if self.visible { self.send("hide"); }
        self.clear();
    }

    pub fn show(&mut self, s: &MediaSession, cue: &Cue, elapsed_ms: u64, duration_ms: u64) {
        let primary = line(&cue.primary);
        if primary.trim().is_empty() { return self.hide(); }
        let id = s.artwork.as_ref().map(|a| a.id);
        let art = (!self.visible || self.art != id).then(|| s.artwork.as_deref().and_then(thumbnail).unwrap_or_default());
        let frame = Frame {
            primary, secondary: line(&cue.secondary), playing: s.playing,
            can_previous: s.can_previous, can_toggle: s.can_toggle, can_next: s.can_next,
            elapsed_ms, duration_ms, looping: cue.looping(), art,
        };
        if let Ok(data) = serde_json::to_string(&frame) {
            self.send(&data);
            self.art = id;
            self.visible = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_fit_the_dock_message_and_cannot_split_it() {
        assert_eq!(line("one\ntwo\tthree"), "one two three");
        assert_eq!(line(&"🎵".repeat(1000)).len(), 2048);
    }

    #[test]
    fn the_thumbnail_is_always_a_fixed_size_bgra_buffer() {
        let art = Artwork { size: 2, bgra: [10, 20, 30, 255].repeat(4), id: 1 };
        let pixels = thumbnail(&art).unwrap();
        assert_eq!(pixels.len(), 40 * 40 * 4);
        assert_eq!(&pixels[..4], &[10, 20, 30, 255]);
    }
}
