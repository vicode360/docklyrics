#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dock;
mod lyrics;
mod media;
mod playback;
mod win;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::lyrics::TrackLyrics;
use crate::media::{Artwork, Media, MediaSnapshot, Transport};
use crate::playback::{Cue, LyricsCache, TrackKey};
use rf_win::single_instance;

const MAX_DELAY: i64 = 5_000;

fn art_to_image(a: &Artwork) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(a.size, a.size, a.bgra.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

#[derive(Clone, Serialize, Deserialize)]
struct UserConfig {
    enabled: bool,
    #[serde(default)]
    delay_ms: i64,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self { enabled: true, delay_ms: 0 }
    }
}

fn config_path() -> Option<PathBuf> {
    std::env::var_os("RUSTYFILES_CONFIG_DIR").map(PathBuf::from).or_else(dirs::config_dir).map(|d| d.join("docklyrics").join("config.json"))
}

fn load_config() -> UserConfig {
    let mut cfg: UserConfig = config_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    cfg.delay_ms = cfg.delay_ms.clamp(-MAX_DELAY, MAX_DELAY);
    cfg
}

fn save_config(cfg: &UserConfig) {
    if let Some(p) = config_path() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, serde_json::to_vec_pretty(cfg).unwrap_or_default());
    }
}

struct Core {
    cfg: UserConfig,
    media: Option<Media>,
    snap: MediaSnapshot,
    track_key: Option<TrackKey>,
    cache: LyricsCache,
    lyrics: Option<Arc<TrackLyrics>>,
    art: Option<(u64, Arc<RenderImage>)>,
    track_started: Instant,
    paused_at: Option<Instant>,
    cue_task: Option<Task<()>>,
    settings_win: Option<WindowHandle<SettingsView>>,
    _media_task: Option<Task<()>>,
    fetch_task: Option<Task<()>>,
    dock: dock::Link,
    dark: bool,
}

impl Global for Core {}

fn main() {
    let background = std::env::args().skip(1).any(|a| a == "--background" || a == "-b");
    let app = format!("docklyrics-{}", single_instance::session_id());
    let single_instance::Role::Primary(_guard) = single_instance::acquire_app(&app, "settings") else { return };
    let (tx, mut rx) = unbounded();
    single_instance::serve_app(&app, move |cmd| { let _ = tx.unbounded_send(cmd); });

    gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let dock = dock::Link::new(cx);
            cx.set_global(Core {
                cfg: load_config(),
                media: None,
                snap: MediaSnapshot::default(),
                track_key: None,
                cache: LyricsCache::default(),
                lyrics: None,
                art: None,
                track_started: Instant::now(),
                paused_at: None,
                cue_task: None,
                settings_win: None,
                _media_task: None,
                fetch_task: None,
                dock,
                dark: win::system_is_dark(),
            });
            dock::enable(cx);
            if !background { open_settings_window(cx); }
            cx.spawn(async move |cx| {
                let _guard = _guard;
                while let Some(cmd) = rx.next().await {
                    cx.update(|cx| dock::command(&cmd, cx));
                }
            }).detach();
        });
}

fn on_message_loop(cx: &App, job: impl FnOnce() + 'static) {
    cx.foreground_executor()
        .spawn(async move {
            job();
        })
        .detach();
}

fn sync_enabled(cx: &mut App) {
    let c = cx.global::<Core>();
    let enabled = c.cfg.enabled && c.dock.connected();
    let has_media = c.media.is_some();
    if enabled && !has_media {
        let (tx, mut rx) = unbounded::<MediaSnapshot>();
        let media = media::subscribe_music(move |snap| {
            let _ = tx.unbounded_send(snap.clone());
        });
        let task = cx.spawn(async move |cx| {
            while let Some(snap) = rx.next().await {
                cx.update(|cx| on_media_snapshot(snap, cx));
            }
        });
        let c = cx.global_mut::<Core>();
        c.media = Some(media);
        c._media_task = Some(task);
    } else if !enabled && has_media {
        let c = cx.global_mut::<Core>();
        c.media = None;
        c._media_task = None;
        on_media_snapshot(MediaSnapshot::default(), cx);
    }
}

fn on_media_snapshot(snap: MediaSnapshot, cx: &mut App) {
    let c = cx.global_mut::<Core>();
    let now = Instant::now();
    let session_changed = c.snap.session != snap.session;
    let session = snap.session.as_ref();
    if !session_changed
        && let (Some(old), Some(new)) = (c.snap.timeline, snap.timeline)
        && old.duration_ms == new.duration_ms
    {
        // Keep the existing clock for tiny timestamp jitter, without accumulating drift.
        let playing = session.is_some_and(|s| s.playing);
        if old.position_at(now, playing).abs_diff(new.position_at(now, playing)) < 25 {
            return;
        }
    }
    let new_key = session.and_then(|s| TrackKey::new(&s.title, &s.artist, snap.timeline.map(|t| t.duration_ms)));
    let track_changed = new_key != c.track_key;
    let mut lookup = None;
    if track_changed {
        c.fetch_task = None;
        c.track_key = new_key;
        c.lyrics = c.track_key.as_ref().and_then(|key| c.cache.get(key));
        if c.lyrics.is_none() {
            lookup = c.track_key.clone();
        }
        c.track_started = now;
        c.paused_at = None;
    }
    if session.is_some_and(|s| s.playing) {
        if let Some(paused) = c.paused_at.take() {
            c.track_started += now.saturating_duration_since(paused);
        }
    } else {
        c.paused_at.get_or_insert(now);
    }
    let art = session.and_then(|s| s.artwork.as_deref());
    if c.art.as_ref().map(|(id, _)| *id) != art.map(|a| a.id) {
        c.art = art.and_then(|a| art_to_image(a).map(|im| (a.id, im)));
    }
    let has_timeline_changed = c.snap.timeline.is_some() != snap.timeline.is_some();
    c.snap = snap;

    if let Some(key) = lookup {
        let task = cx.spawn(async move |cx| {
            // Cancel short-lived selections before starting a blocking WinHTTP request.
            cx.background_executor().timer(Duration::from_millis(180)).await;
            let (key, result) = cx.background_executor().spawn(async move {
                let result = lyrics::fetch(&key.title, &key.artist, key.duration_ms).map(Arc::new);
                (key, result)
            }).await;
            cx.update(|cx| {
                let c = cx.global_mut::<Core>();
                if c.track_key.as_ref() != Some(&key) {
                    return;
                }
                c.fetch_task = None;
                if let Some(lyrics) = result {
                    c.cache.insert(key, lyrics.clone());
                    c.lyrics = Some(lyrics);
                }
                sync_cue(cx);
                notify_settings(cx);
            });
        });
        cx.global_mut::<Core>().fetch_task = Some(task);
    }

    sync_cue(cx);
    if session_changed || track_changed || has_timeline_changed {
        notify_settings(cx);
    }
}

fn sync_cue(cx: &mut App) {
    cx.global_mut::<Core>().cue_task = None;
    let Some(mut delay) = update_cue(cx) else { return };
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(delay).await;
            let Some(next) = cx.update(update_cue) else { break };
            delay = next;
        }
    });
    cx.global_mut::<Core>().cue_task = Some(task);
}

fn update_cue(cx: &mut App) -> Option<Duration> {
    let c = cx.global_mut::<Core>();
    if !c.cfg.enabled || !c.dock.connected() { return None; }
    if c.track_key.is_none() {
        c.dock.hide();
        return None;
    }
    let now = Instant::now();
    let s = c.snap.session.as_ref()?;
    let timeline = c.snap.timeline;
    let pos = timeline.map_or(0, |t| t.position_at(now, s.playing));
    let lyrics = c.lyrics.as_deref().filter(|tl| timeline.is_some() || tl.instrumental);
    let cue = Cue::new(s, lyrics, pos, c.cfg.delay_ms);
    let fallback = c.paused_at.unwrap_or(now).saturating_duration_since(c.track_started).as_millis() as u64;
    let (elapsed, duration) = cue.scroll_clock(timeline, now, s.playing, fallback);
    c.dock.show(s, &cue, elapsed, duration);
    timeline.and_then(|t| cue.next_change(pos, t.duration_ms, s.playing))
}

fn send_transport(t: Transport, cx: &App) {
    if let Some(m) = cx.global::<Core>().media.as_ref() {
        m.transport(t);
    }
}

fn notify_settings(cx: &mut App) {
    if let Some(w) = cx.global::<Core>().settings_win {
        let _ = w.update(cx, |_, _, cx| cx.notify());
    }
}

fn open_settings_window(cx: &mut App) {
    if let Some(existing) = cx.global::<Core>().settings_win
        && existing
            .update(cx, |_, window, cx| {
                window.activate_window();
                cx.activate(true);
            })
            .is_ok()
    {
        return;
    }

    let bounds = Bounds::centered(None, size(px(456.), px(446.)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(456.), px(446.))),
        titlebar: Some(TitlebarOptions { title: Some("DockLyrics".into()), ..Default::default() }),
        is_resizable: false,
        ..Default::default()
    };

    let logo = media::decode_artwork(include_bytes!("../assets/icon.png"), 96, 0).as_ref().and_then(art_to_image);
    if let Ok(handle) = cx.open_window_sync(opts, |_, cx| cx.new(|_| SettingsView { startup: win::startup_enabled(), logo })) {
        let _ = handle.update(cx, |_, window, cx| {
            let dark = cx.global::<Core>().dark;
            // A launcher can override the process's first ShowWindow with SW_HIDE.
            let hwnd = win::hwnd_of(window);
            window.on_next_frame(move |_, cx| on_message_loop(cx, move || win::ensure_settings_visible(hwnd)));
            unsafe {
                let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
                let flag: u32 = u32::from(dark);
                let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                    h,
                    windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &flag as *const _ as *const _,
                    size_of::<u32>() as u32,
                );
            }
            window.on_window_should_close(cx, |_, cx| {
                cx.defer(|cx| {
                    cx.global_mut::<Core>().settings_win = None;

                });
                true
            });
            window.activate_window();
        });
        cx.activate(true);
        cx.global_mut::<Core>().settings_win = Some(handle);

    }
}

struct SettingsView {
    startup: bool,
    logo: Option<Arc<RenderImage>>,
}

fn adjust_timing(delta: i64, cx: &mut Context<SettingsView>) {
    let cfg = &mut cx.global_mut::<Core>().cfg;
    cfg.delay_ms = if delta == 0 { 0 } else { (cfg.delay_ms + delta).clamp(-MAX_DELAY, MAX_DELAY) };
    save_config(cfg);
    sync_cue(cx);
    cx.notify();
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<Core>();
        let dark = c.dark;
        let enabled = c.cfg.enabled;
        let startup = self.startup;

        let color = |night, day| Hsla::from(rgb(if dark { night } else { day }));
        let bg = color(0x13151b, 0xf3f5fa);
        let surface = color(0x1e222b, 0xffffff);
        let edge = color(0x303541, 0xdfe4ed);
        let fg = color(0xf3f5fb, 0x151b2a);
        let muted = color(0xaab3c6, 0x55627a);
        let accent = color(0x4483ed, 0x2966d2);
        let subtle = color(0x292f3d, 0xeef2fa);
        let pressed = color(0x364259, 0xdce8ff);
        let delay = c.cfg.delay_ms;

        let (dock_label, status_color) = if !enabled {
            ("Lyrics turned off", muted)
        } else if c.dock.connected() {
            ("Connected to the left Dock island", color(0x50d6a0, 0x148760))
        } else {
            ("Waiting for a compatible rustyfiles Dock", muted)
        };
        let (title, subtitle, status) = match &c.snap.session {
            Some(s) if !s.title.trim().is_empty() => {
                let detail = if s.artist.is_empty() { s.app.clone() } else { format!("{} · {}", s.artist, s.app) };
                let state = match &c.lyrics {
                    _ if !s.playing => "Paused",
                    _ if c.fetch_task.is_some() => "Loading",
                    Some(tl) if tl.instrumental => "Instrumental",
                    _ if c.snap.timeline.is_none() => "No timing",
                    Some(_) => "Synced",
                    None => "No lyrics",
                };
                (s.title.clone(), detail, Some(state))
            }
            _ if !enabled => ("Music detection is off".into(), "Turn on lyrics to follow your music.".into(), None),
            _ if !c.dock.connected() => ("Waiting for the Dock".into(), "Install from Add-ons and enable the updated Dock.".into(), None),
            _ => ("Waiting for music".into(), "Play a song in Spotify, Apple Music or YouTube Music.".into(), None),
        };

        let toggle = |id: &'static str, on: bool| {
            div().id(id).w(px(38.)).h(px(22.)).rounded_full()
                .bg(if on { accent } else { color(0x525b70, 0x9ba6ba) })
                .p(px(3.)).flex().items_center().when(on, |d| d.justify_end())
                .cursor_pointer().hover(|d| d.opacity(0.85))
                .child(div().size(px(16.)).rounded_full().bg(rgb(0xffffff)))
        };
        let label = |name: &'static str, help: &'static str| {
            v_flex().gap(px(2.))
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(fg).child(name))
                .child(div().text_size(px(11.5)).text_color(muted).child(help))
        };
        let row = || h_flex().h(px(60.)).px(px(15.)).items_center().justify_between();
        let separator = || div().mx(px(15.)).h(px(1.)).bg(edge);
        let timing_btn = |id: &'static str, text: String, delta: i64| {
            let active = match delta {
                0 => delay != 0,
                n if n < 0 => delay > -MAX_DELAY,
                _ => delay < MAX_DELAY,
            };
            div().id(id).h(px(30.)).w(px(if delta == 0 { 68. } else { 30. }))
                .flex().items_center().justify_center().rounded(px(7.)).bg(subtle)
                .text_color(fg).font_weight(FontWeight::MEDIUM)
                .text_size(px(if delta == 0 { 12. } else { 16. }))
                .when(!active && delta != 0, |d| d.opacity(0.4))
                .when(active, |d| d.cursor_pointer().hover(move |d| d.bg(pressed))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| adjust_timing(delta, cx))))
                .child(text)
        };
        let delay_label = if delay == 0 { "0.00 s".into() } else { format!("{:+.2} s", delay as f32 / 1000.) };
        let card = || v_flex().bg(surface).rounded(px(13.)).border_1().border_color(edge);

        v_flex().size_full().bg(bg).p(px(20.)).justify_between()
            .child(h_flex().items_center().gap(px(11.))
                .children(self.logo.as_ref().map(|im| gpui_kit::img(im.clone()).size(px(42.))))
                .child(v_flex().flex_1().gap(px(2.))
                    .child(h_flex().items_center().gap(px(8.))
                        .child(div().text_size(px(19.)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child("DockLyrics"))
                        .child(div().text_size(px(11.5)).text_color(muted).child(concat!("v", env!("CARGO_PKG_VERSION")))))
                    .child(h_flex().gap(px(6.)).items_center()
                        .child(div().size(px(7.)).rounded_full().bg(status_color))
                        .child(div().text_size(px(12.)).text_color(muted).child(dock_label)))))
            .child(card().child(h_flex().p(px(13.)).items_center().gap(px(11.))
                .child(match &c.art {
                    Some((_, im)) => gpui_kit::img(im.clone()).size(px(40.)).rounded(px(8.)).flex_shrink_0().into_any_element(),
                    None => div().size(px(40.)).rounded(px(8.)).bg(subtle).flex_shrink_0()
                        .flex().items_center().justify_center()
                        .child(Icon::new(L::Music).size(px(19.)).text_color(color(0x8cbafe, 0x2858b9))).into_any_element(),
                })
                .child(v_flex().min_w_0().flex_1().gap(px(3.))
                    .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
                    .child(div().truncate().text_size(px(11.5)).text_color(muted).child(subtitle)))
                .children(status.map(|state| div().flex_shrink_0().rounded(px(6.)).px(px(8.)).py(px(4.))
                    .bg(subtle).text_color(color(0xaacaff, 0x2858b9)).text_size(px(11.5)).child(state)))))
            .child(card()
                .child(row()
                    .child(label("Show lyrics", "Show the current and next lines inside the left island."))
                    .child(toggle("sw-enabled", enabled).on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                        let cfg = &mut cx.global_mut::<Core>().cfg;
                        cfg.enabled = !cfg.enabled;
                        save_config(cfg);
                        dock::enable(cx);
                        cx.notify();
                    }))))
                .child(separator())
                .child(row()
                    .child(label("Lyrics timing", "− earlier, + later. Click the time to reset."))
                    .child(h_flex().gap(px(3.))
                        .child(timing_btn("earlier", "−".into(), -250))
                        .child(timing_btn("reset", delay_label, 0))
                        .child(timing_btn("later", "+".into(), 250))))
                .child(separator())
                .child(row()
                    .child(label("Start with Windows", "Run in the background when you sign in."))
                    .child(toggle("sw-startup", startup).on_mouse_down(MouseButton::Left,
                        cx.listener(|me, _, _, cx| {
                            let want = !me.startup;
                            if win::set_startup(want) {
                                me.startup = want;
                                cx.notify();
                            }
                        })))))
            .child(h_flex().items_center().justify_between()
                .child(div().text_size(px(11.5)).text_color(muted).child("Closing this window keeps DockLyrics running."))
                .child(div().id("btn-quit").px(px(10.)).py(px(6.)).rounded(px(7.)).cursor_pointer()
                    .text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(color(0xffa69c, 0xb42f31))
                    .hover(move |d| d.bg(subtle))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        dock::quit(cx);
                    })
                    .child("Quit DockLyrics")))
    }
}

#[cfg(test)]
mod tests {
    use super::UserConfig;

    #[test]
    fn older_settings_keep_the_enabled_flag_with_zero_delay() {
        let cfg: UserConfig = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.delay_ms, 0);
    }
}
