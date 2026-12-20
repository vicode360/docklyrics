#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod layout;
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

use crate::layout::{BASE_H, BTN, BTN_GAP, CONTROLS_W, COVER, Layout, MAX_UNITS, PAD_X};
use crate::lyrics::TrackLyrics;
use crate::media::{Artwork, Media, MediaSnapshot, Transport};
use crate::playback::{Cue, LyricsCache, TrackKey};
use crate::win::{DockSlot, RfPrefs, RfPrefsReader};

const PRIMARY_SIZE: f32 = 13.0;
const SECONDARY_SIZE: f32 = 11.0;
const MAX_DELAY: i64 = 5_000;
const TRANSITION_MS: f32 = 300.0;
const HOVER_MS: f32 = 180.0;
const TICK_FAST: Duration = Duration::from_millis(16);
const TICK_DOCK: Duration = Duration::from_millis(140);

pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

pub fn marquee_offset_units(text_units: f32, box_units: f32, elapsed_ms: u64, duration_ms: u64) -> f32 {
    if text_units <= box_units {
        return 0.0;
    }
    let dur = duration_ms.max(1_800) as f32;
    let hold = (dur * 0.14).clamp(350.0, 850.0);
    let t = ((elapsed_ms as f32 - hold) / (dur - 2.0 * hold).max(900.0)).clamp(0.0, 1.0);
    (text_units - box_units + 2.0) * (t * t * (3.0 - 2.0 * t))
}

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
    dirs::config_dir().map(|d| d.join("docklyrics").join("config.json"))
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
    cue: Cue,
    prev_primary: Option<SharedString>,
    changed_at: Instant,
    track_started: Instant,
    paused_at: Option<Instant>,
    cue_task: Option<Task<()>>,
    rf_prefs: RfPrefs,
    slot: DockSlot,
    dark_fg: bool,

    island_win: Option<WindowHandle<IslandView>>,
    island_hwnd: isize,
    glass_attached: bool,
    glass_running: bool,
    layout: Option<Layout>,
    last_shape_px: (i32, i32, i32),
    hovered: bool,
    hover_t: f32,
    hover_anim: Option<Task<()>>,

    settings_win: Option<WindowHandle<SettingsView>>,
    _media_task: Option<Task<()>>,
    fetch_task: Option<Task<()>>,
    dock_task: Option<Task<()>>,
}

impl Global for Core {}

fn main() {
    let background = std::env::args().skip(1).any(|a| a == "--background" || a == "-b");
    let Some(mut wake_rx) = win::claim_single_instance() else {
        return;
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);

            let cfg = load_config();
            let mut rf_reader = RfPrefsReader::new();
            let (rf_prefs, _) = rf_reader.refresh();
            apply_glass_look(&rf_prefs);

            cx.set_global(Core {
                cfg,
                media: None,
                snap: MediaSnapshot::default(),
                track_key: None,
                cache: LyricsCache::default(),
                lyrics: None,
                art: None,
                cue: Cue::default(),
                prev_primary: None,
                changed_at: Instant::now(),
                track_started: Instant::now(),
                paused_at: None,
                cue_task: None,
                rf_prefs,
                slot: DockSlot::Hidden,
                dark_fg: rf_prefs.dark_theme,
                island_win: None,
                island_hwnd: 0,
                glass_attached: false,
                glass_running: false,
                layout: None,
                last_shape_px: (0, 0, 0),
                hovered: false,
                hover_t: 0.0,
                hover_anim: None,
                settings_win: None,
                _media_task: None,
                fetch_task: None,
                dock_task: None,
            });

            open_island_window(cx);
            sync_enabled(cx);

            if !background {
                open_settings_window(cx);
            }

            // Listen for subsequent "Open" clicks from rustyfiles' Add-ons page.
            cx.spawn(async move |cx| {
                while wake_rx.next().await.is_some() {
                    cx.update(open_settings_window);
                }
            })
            .detach();
        });
}

fn apply_glass_look(p: &RfPrefs) {
    rf_glass::set_look(rf_glass::LookParams {
        frost: p.hg_frost,
        tint: p.hg_tint,
        refraction: p.hg_refraction,
        saturation: p.hg_saturation,
    });
    rf_glass::set_freeze_when_behind(p.hg_freeze_behind);
}

fn on_message_loop(cx: &App, job: impl FnOnce() + 'static) {
    cx.foreground_executor()
        .spawn(async move {
            job();
        })
        .detach();
}

fn open_island_window(cx: &mut App) {
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(MAX_UNITS), px(BASE_H))))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    };
    if let Ok(handle) = cx.open_window_sync(opts, |_, cx| cx.new(|_| IslandView)) {
        let hwnd = handle
            .update(cx, |_, window, cx| {
                window.on_window_should_close(cx, |_, _| false);
                win::hwnd_of(window)
            })
            .unwrap_or(0);
        on_message_loop(cx, move || {
            win::style_island(hwnd);
            win::set_island_visible(hwnd, false);
        });
        let c = cx.global_mut::<Core>();
        c.island_win = Some(handle);
        c.island_hwnd = hwnd;
    }
}

fn sync_enabled(cx: &mut App) {
    let c = cx.global::<Core>();
    let enabled = c.cfg.enabled && !c.rf_prefs.native_lyrics;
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
    sync_dock_watch(cx);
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
        c.cue = Cue::default();
        c.prev_primary = None;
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

    if track_changed {
        sync_dock_watch(cx);
        sync_island_geometry(cx);
    }
    sync_cue(cx);
    if session_changed || track_changed || has_timeline_changed {
        notify_settings(cx);
    }
}

// Custom RustyFiles builds may render lyrics themselves. Wait for that switch to
// turn off without starting a second media listener, network request or island.
fn sync_dock_watch(cx: &mut App) {
    let c = cx.global_mut::<Core>();
    let waiting_for_native = c.cfg.enabled && c.rf_prefs.native_lyrics;
    if c.track_key.is_none() && c.settings_win.is_none() && !waiting_for_native {
        c.dock_task = None;
        c.slot = DockSlot::Hidden;
        return;
    }
    if c.dock_task.is_some() {
        return;
    }
    let task = cx.spawn(async move |cx| {
        let mut reader = RfPrefsReader::new();
        loop {
            let (next_reader, prefs, slot) = cx.background_executor().spawn(async move {
                let (prefs, _) = reader.refresh();
                let slot = if prefs.native_lyrics { DockSlot::Hidden } else { win::find_dock_slot() };
                (reader, prefs, slot)
            }).await;
            reader = next_reader;
            let delay = cx.update(|cx| {
                let c = cx.global_mut::<Core>();
                let interval = if c.track_key.is_some() { TICK_DOCK } else { Duration::from_secs(1) };
                let dark = if prefs.adaptive_tone && c.glass_attached {
                    rf_glass::backdrop_luma(c.island_hwnd).map_or(prefs.dark_theme, |luma| luma < 0.56)
                } else {
                    prefs.dark_theme
                };
                let prefs_changed = prefs != c.rf_prefs;
                let native_changed = prefs.native_lyrics != c.rf_prefs.native_lyrics;
                let slot_changed = slot != c.slot;
                let tone_changed = dark != c.dark_fg;
                let running = c.glass_attached && matches!(rf_glass::state(c.island_hwnd), rf_glass::GlassState::Running);
                let glass_changed = running != c.glass_running;
                c.glass_running = running;
                if prefs_changed || slot_changed || tone_changed {
                    c.dark_fg = dark;
                    c.rf_prefs = prefs;
                    c.slot = slot;
                    if prefs_changed {
                        apply_glass_look(&prefs);
                    }
                    if native_changed {
                        sync_enabled(cx);
                    }
                    sync_island_geometry(cx);
                    sync_cue(cx);
                    if prefs_changed || slot_changed {
                        notify_settings(cx);
                    }
                } else if glass_changed {
                    notify_island(cx);
                }
                interval
            });
            cx.background_executor().timer(delay).await;
        }
    });
    cx.global_mut::<Core>().dock_task = Some(task);
}

// Media changes, seeks and user adjustments replace the previous deadline.
// A short, static line needs no more frames until the next timestamp.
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
    c.layout?;
    let now = Instant::now();
    let s = c.snap.session.as_ref()?;
    let timeline = c.snap.timeline;
    let pos = timeline.map_or(0, |t| t.position_at(now, s.playing));
    let lyrics = c.lyrics.as_deref().filter(|tl| timeline.is_some() || tl.instrumental);
    let cue = Cue::new(s, lyrics, pos, c.cfg.delay_ms);
    if c.cue.primary != cue.primary {
        c.prev_primary = (!c.cue.primary.is_empty()).then(|| c.cue.primary.clone());
        c.changed_at = now;
    }
    c.cue = cue;
    let delay = timeline.and_then(|t| c.cue.next_change(pos, t.duration_ms, s.playing));
    notify_island(cx);
    delay
}

fn sync_island_geometry(cx: &mut App) {
    let c = cx.global_mut::<Core>();
    let hwnd = c.island_hwnd;
    if hwnd == 0 {
        return;
    }
    let was_glass = c.glass_attached;
    let layout = c.track_key.as_ref().and_then(|_| Layout::fit(c.slot, c.hover_t));
    let Some(layout) = layout else {
        c.hovered = false;
        c.hover_t = 0.0;
        c.hover_anim = None;
        if c.layout.take().is_some() {
            c.glass_running = false;
            on_message_loop(cx, move || win::set_island_visible(hwnd, false));
        }
        if was_glass {
            rf_glass::detach(hwnd);
            cx.global_mut::<Core>().glass_attached = false;
        }
        return;
    };

    let target_win = layout.window;
    let shape_w = layout.shape_width;
    let shape_h = target_win.height();
    let radius_px = (c.rf_prefs.corner_radius * shape_h as f32 / BASE_H).min(shape_h as f32 * 0.5);
    let shape = (shape_w, shape_h, radius_px.round() as i32);
    let need_move = c.layout.is_none_or(|old| old.window != target_win);
    let need_rgn = shape != c.last_shape_px;
    let need_show = c.layout.is_none();
    let dark_fg = c.dark_fg;
    let opaque = c.rf_prefs.opaque;
    c.layout = Some(layout);
    c.last_shape_px = shape;
    if need_move || need_rgn || need_show {
        on_message_loop(cx, move || {
            if need_move {
                win::place_island_window(hwnd, target_win.left, target_win.top, target_win.width(), target_win.height());
            }
            if need_rgn {
                win::set_rounded_region(hwnd, shape_w, shape_h, radius_px);
            }
            if need_show {
                win::set_island_visible(hwnd, true);
                rf_glass::shown(hwnd);
            }
        });
    }

    let opts = rf_glass::GlassOptions {
        dark: dark_fg,
        radius_px: Some(radius_px),
        cut_corners: true,
        shape: Some([0.0, 0.0, shape_w as f32, shape_h as f32]),
        shadow: None,
    };

    if opaque {
        if was_glass {
            rf_glass::detach(hwnd);
            cx.global_mut::<Core>().glass_attached = false;
            cx.global_mut::<Core>().glass_running = false;
        }
    } else if !was_glass {
        if rf_glass::attach_with(hwnd, opts) {
            cx.global_mut::<Core>().glass_attached = true;
        }
    } else {
        rf_glass::set_options(hwnd, opts);
    }
}

fn set_hovered(on: bool, cx: &mut App) {
    let start = {
        let c = cx.global_mut::<Core>();
        if c.hovered == on {
            return;
        }
        c.hovered = on;
        c.hover_t
    };
    let target = if on { 1.0f32 } else { 0.0f32 };
    let began = Instant::now();
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(TICK_FAST).await;
            let p = (began.elapsed().as_secs_f32() * 1000.0 / HOVER_MS).clamp(0.0, 1.0);
            let val = start + (target - start) * ease_out_cubic(p);
            let done = p >= 1.0;
            cx.update(|cx| {
                cx.global_mut::<Core>().hover_t = if done { target } else { val };
                sync_island_geometry(cx);
                notify_island(cx);
            });
            if done {
                break;
            }
        }
    });
    cx.global_mut::<Core>().hover_anim = Some(task);
}

fn send_transport(t: Transport, cx: &App) {
    if let Some(m) = cx.global::<Core>().media.as_ref() {
        m.transport(t);
    }
}

fn notify_island(cx: &mut App) {
    if let Some(w) = cx.global::<Core>().island_win {
        let _ = w.update(cx, |_, _, cx| cx.notify());
    }
}

fn notify_settings(cx: &mut App) {
    if let Some(w) = cx.global::<Core>().settings_win {
        let _ = w.update(cx, |_, _, cx| cx.notify());
    }
}

fn measured_width(window: &Window, text: &str, weight: FontWeight, size: f32, scale: f32) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut style = window.text_style();
    style.font_weight = weight;
    let run = style.to_run(text.len());
    let line = window.text_system().layout_line(text, px(size * scale), &[run], None);
    f32::from(line.width) / scale
}

struct IslandView;

impl Render for IslandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<Core>();
        let (Some(layout), Some(s)) = (c.layout, c.snap.session.as_ref()) else {
            return div().size_full().into_any_element();
        };

        let win_h_logical = f32::from(window.bounds().size.height).max(1.0);
        let k = win_h_logical / BASE_H;
        let ht = c.hover_t;
        let text_w = layout.text_width;
        let pill_w = layout.pill_width * k;
        let now = Instant::now();
        let ly = &c.cue;
        let elapsed = now.saturating_duration_since(c.changed_at).as_secs_f32() * 1000.0;
        let transitioning = c.prev_primary.is_some() && elapsed < TRANSITION_MS;
        let tr = if transitioning { ease_out_cubic(elapsed / TRANSITION_MS) } else { 1.0 };
        let fallback = c.paused_at.unwrap_or(now).saturating_duration_since(c.track_started).as_millis() as u64;
        let (pos, duration) = ly.scroll_clock(c.snap.timeline, now, s.playing, fallback);
        let primary_w = measured_width(window, &ly.primary, FontWeight::SEMIBOLD, PRIMARY_SIZE, k);
        let secondary_w = measured_width(window, &ly.secondary, FontWeight::NORMAL, SECONDARY_SIZE, k);
        let scroll_primary = marquee_offset_units(primary_w, text_w, pos, duration);
        let scroll_secondary = marquee_offset_units(secondary_w, text_w, pos, duration);
        let scrolling = primary_w.max(secondary_w) > text_w && s.playing
            && c.snap.timeline.is_none_or(|t| t.position_at(now, true) < t.duration_ms);
        if transitioning || scrolling {
            window.request_animation_frame();
        }
        let radius = (c.rf_prefs.corner_radius * k).min(win_h_logical * 0.5);

        let dark = c.dark_fg;
        let glass_running = c.glass_running;
        let bg_fill = if glass_running {
            hsla(0., 0., 0., 0.0)
        } else if dark {
            hsla(220. / 360., 0.14, 0.11, if c.rf_prefs.opaque { 0.98 } else { 0.84 })
        } else {
            hsla(210. / 360., 0.18, 0.95, if c.rf_prefs.opaque { 0.98 } else { 0.86 })
        };
        let border_col = if glass_running {
            hsla(0., 0., 1., 0.0)
        } else if dark {
            hsla(0., 0., 1., 0.12)
        } else {
            hsla(0., 0., 0., 0.10)
        };

        let text_primary = if dark { hsla(0., 0., 0.98, 1.0) } else { hsla(220. / 360., 0.18, 0.12, 1.0) };
        let text_secondary = if dark { hsla(0., 0., 0.86, 0.72) } else { hsla(220. / 360., 0.14, 0.24, 0.74) };
        let hover_fill = if dark { hsla(0., 0., 1., 0.10) } else { hsla(0., 0., 0., 0.08) };
        let plate_fill = if dark { hsla(0., 0., 1., 0.16) } else { hsla(0., 0., 0., 0.14) };

        let alpha = if s.playing || c.hovered { 1.0 } else { 0.80 };

        let cover_el: AnyElement = match &c.art {
            Some((_, im)) => gpui_kit::img(im.clone()).size(px(COVER * k)).rounded(px(7. * k)).opacity(alpha).flex_shrink_0().into_any_element(),
            None => div()
                .size(px(COVER * k))
                .rounded(px(6. * k))
                .bg(plate_fill)
                .opacity(alpha)
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(Icon::new(L::Music).size(px(13. * k)).text_color(text_primary))
                .into_any_element(),
        };

        let primary_row = div()
            .relative()
            .w_full()
            .h(px(16.5 * k))
            .overflow_hidden()
            .children(c.prev_primary.clone().filter(|_| transitioning).map(|prev| {
                div()
                    .absolute()
                    .left_0()
                    .top(px(-14.0 * tr * k))
                    .whitespace_nowrap()
                    .text_size(px(PRIMARY_SIZE * k))
                    .line_height(px(16. * k))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(text_primary)
                    .opacity((1.0 - tr) * alpha)
                    .child(prev)
            }))
            .child(
                div()
                    .absolute()
                    .left(px(-scroll_primary * k))
                    .top(px(12.0 * (1.0 - tr) * k))
                    .whitespace_nowrap()
                    .text_size(px(PRIMARY_SIZE * k))
                    .line_height(px(16. * k))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(text_primary)
                    .opacity(tr * alpha)
                    .child(ly.primary.clone()),
            );

        let secondary_row = (!ly.secondary.is_empty()).then(|| {
            div()
                .relative()
                .w_full()
                .h(px(13.5 * k))
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .left(px(-scroll_secondary * k))
                        .top(px(5.0 * (1.0 - tr) * k))
                        .whitespace_nowrap()
                        .text_size(px(SECONDARY_SIZE * k))
                        .line_height(px(13. * k))
                        .text_color(text_secondary)
                        .opacity((0.6 + 0.4 * tr) * alpha)
                        .child(ly.secondary.clone()),
                )
        });

        let text_col = v_flex()
            .w(px(text_w * k))
            .flex_shrink_0()
            .overflow_hidden()
            .child(primary_row)
            .children(secondary_row);

        let media_btn = |id: &'static str, icon: L, enabled: bool, cmd: Transport| {
            div()
                .id(id)
                .size(px(BTN * k))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .rounded(px(6. * k))
                .opacity(if enabled { 1.0 } else { 0.4 })
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(hover_fill))
                        .active(move |s| s.bg(plate_fill))
                })
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    if enabled {
                        send_transport(cmd, cx);
                    }
                })
                .child(Icon::new(icon).size(px(12.5 * k)).text_color(text_primary))
        };

        let controls = (ht > 0.01).then(|| {
            h_flex()
                .w(px(CONTROLS_W * ht * k))
                .flex_shrink_0()
                .overflow_hidden()
                .opacity(ht * alpha)
                .items_center()
                .justify_end()
                .gap(px(BTN_GAP * k))
                .child(media_btn("dl-prev", L::SkipBack, s.can_previous, Transport::Previous))
                .child(media_btn("dl-play", if s.playing { L::Pause } else { L::Play }, s.can_toggle, Transport::PlayPause))
                .child(media_btn("dl-next", L::SkipForward, s.can_next, Transport::Next))
        });

        div()
            .size_full()
            .child(
                h_flex()
                    .id("docklyrics-pill")
                    .w(px(pill_w))
                    .h_full()
                    .px(px(if glass_running { PAD_X * k } else { (PAD_X * k - 1.0).max(0.0) }))
                    .items_center()
                    .rounded(px(radius))
                    .bg(bg_fill)
                    .when(!glass_running, |d| d.border_1().border_color(border_col))
                    .cursor_pointer()
                    .on_hover(|on: &bool, _, cx| set_hovered(*on, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                        send_transport(Transport::PlayPause, cx);
                    })
                    .on_mouse_down(MouseButton::Middle, |_, _, cx| {
                        cx.stop_propagation();
                        send_transport(Transport::Next, cx);
                    })
                    .on_mouse_up(MouseButton::Right, |_, _, cx| {
                        cx.stop_propagation();
                        open_settings_window(cx);
                    })
                    .child(div().w(px(layout.cover_space * k)).flex_shrink_0().overflow_hidden()
                        .opacity((layout.cover_space / COVER).min(1.0)).child(cover_el))
                    .child(text_col)
                    .children(controls),
            )
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Settings Window (opened from rustyfiles Add-ons -> Open, or right-click)
// ---------------------------------------------------------------------------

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
            let dark = cx.global::<Core>().rf_prefs.dark_theme;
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
                    sync_dock_watch(cx);
                });
                true
            });
            window.activate_window();
        });
        cx.activate(true);
        cx.global_mut::<Core>().settings_win = Some(handle);
        sync_dock_watch(cx);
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
        let dark = c.rf_prefs.dark_theme;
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

        let (dock_label, status_color) = match c.slot {
            _ if !enabled => ("Lyrics turned off", muted),
            _ if c.rf_prefs.native_lyrics => ("RustyFiles is showing lyrics", muted),
            DockSlot::Ready { .. } if Layout::fit(c.slot, 0.0).is_none() =>
                ("Waiting for more space on the Dock", color(0xf7b55b, 0xb76311)),
            DockSlot::Ready { .. } => ("Connected to rustyfiles Dock", color(0x50d6a0, 0x148760)),
            DockSlot::PanelOpen => ("Hidden while a Dock panel is open", muted),
            DockSlot::Hidden => ("Waiting for rustyfiles Dock", muted),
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
            _ if c.rf_prefs.native_lyrics => ("DockLyrics is on standby".into(), "Turn off built-in lyrics to use the add-on.".into(), None),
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
                    .child(label("Show lyrics", "Follow the current and next lines on the Dock."))
                    .child(toggle("sw-enabled", enabled).on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                        let cfg = &mut cx.global_mut::<Core>().cfg;
                        cfg.enabled = !cfg.enabled;
                        save_config(cfg);
                        sync_enabled(cx);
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
                        let hwnd = cx.global::<Core>().island_hwnd;
                        if hwnd != 0 {
                            rf_glass::detach(hwnd);
                        }
                        cx.quit();
                    })
                    .child("Quit DockLyrics")))
    }
}

#[cfg(test)]
mod tests {
    use super::{UserConfig, marquee_offset_units};

    #[test]
    fn older_settings_keep_the_enabled_flag_with_zero_delay() {
        let cfg: UserConfig = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.delay_ms, 0);
    }

    #[test]
    fn scrolling_holds_both_ends_and_never_moves_text_that_fits() {
        assert_eq!(marquee_offset_units(110., 110., 2500, 3000), 0.);
        assert_eq!(marquee_offset_units(180., 110., 100, 3000), 0.);
        assert_eq!(marquee_offset_units(180., 110., 1500, 3000), 36.);
        assert_eq!(marquee_offset_units(180., 110., 2900, 3000), 72.);
    }
}
