//! Only send display data after the Dock acknowledges this installed add-on.
//! All pipe writes are ordered off the UI thread, including hide and quit.
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::{App, Task};
use rf_win::single_instance;
use serde::Serialize;

use crate::media::{Artwork, MediaSession, Transport};
use crate::{Core, Cue, notify_settings, open_settings_window, send_transport, sync_cue, sync_enabled};

const INTERVAL: Duration = Duration::from_secs(4);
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

pub struct Link {
    tx: UnboundedSender<String>,
    hello: Option<Task<()>>,
    last_ack: Option<Instant>,
    art: Option<u64>,
    visible: bool,
}

impl Link {
    pub fn new(cx: &mut App) -> Self {
        let (tx, mut rx) = unbounded::<String>();
        cx.spawn(async move |cx| {
            while let Some(data) = rx.next().await {
                let quit = data == "quit";
                let msg = if quit { "bye" } else { &data };
                let wire = format!("docklyrics/1 {msg}");
                let sent = cx.background_executor().spawn(async move {
                    single_instance::send_to(DOCK, &wire)
                }).await;
                if quit {
                    cx.update(|cx| cx.quit());
                    break;
                }
                if !sent { cx.update(disconnect); }
            }
        }).detach();
        Self { tx, hello: None, last_ack: None, art: None, visible: false }
    }

    pub fn connected(&self) -> bool { self.last_ack.is_some() }

    fn send(&self, payload: impl Into<String>) {
        let _ = self.tx.unbounded_send(payload.into());
    }

    fn clear(&mut self) {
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
            self.send(data);
            self.art = id;
            self.visible = true;
        }
    }
}

fn disconnect(cx: &mut App) {
    let link = &mut cx.global_mut::<Core>().dock;
    if link.last_ack.take().is_some() {
        link.clear();
        sync_enabled(cx);
        notify_settings(cx);
    }
}

pub fn enable(cx: &mut App) {
    let c = cx.global_mut::<Core>();
    if !c.cfg.enabled {
        c.dock.hello = None;
        if c.dock.connected() { c.dock.send("bye"); }
        disconnect(cx);
        return;
    }
    c.dock.send("hello");
    let hello = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(INTERVAL).await;
            cx.update(|cx| {
                let link = &cx.global::<Core>().dock;
                link.send("hello");
                if link.last_ack.is_some_and(|t| t.elapsed() >= INTERVAL * 2) { disconnect(cx); }
            });
        }
    });
    cx.global_mut::<Core>().dock.hello = Some(hello);
}

pub fn quit(cx: &mut App) {
    let link = &mut cx.global_mut::<Core>().dock;
    link.hello = None;
    if link.connected() { link.send("quit"); } else { cx.quit(); }
}

pub fn command(cmd: &str, cx: &mut App) {
    if cmd == "settings" { return open_settings_window(cx); }
    let c = cx.global_mut::<Core>();
    if !c.cfg.enabled { return; }
    match cmd {
        "ready" | "refresh" => {
            let newly_connected = c.dock.last_ack.replace(Instant::now()).is_none();
            if newly_connected || cmd == "refresh" {
                c.dock.clear();
                sync_enabled(cx);
                sync_cue(cx);
                notify_settings(cx);
            }
        }
        "uninstalled" => disconnect(cx),
        "previous" => send_transport(Transport::Previous, cx),
        "toggle" => send_transport(Transport::PlayPause, cx),
        "next" => send_transport(Transport::Next, cx),
        _ => {}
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
