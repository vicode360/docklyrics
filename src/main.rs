#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod lyrics;
mod media;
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
use crate::win::{DockSlot, PxRect, RfPrefs, RfPrefsReader};

/// Base dock units (matching rustyfiles' `SIDE_HEIGHT = 48.0` side island scale).
const BASE_H: f32 = 48.0;
const PAD_X: f32 = 12.0;
const COVER: f32 = 24.0;
const COVER_GAP: f32 = 8.0;
const TEXT_W: f32 = 228.0;
const BTN: f32 = 22.0;
const BTN_GAP: f32 = 2.0;
const CONTROLS_W: f32 = 6.0 + 3.0 * BTN + 2.0 * BTN_GAP;
const REST_UNITS: f32 = PAD_X * 2.0 + COVER + COVER_GAP + TEXT_W;
const MAX_UNITS: f32 = REST_UNITS + CONTROLS_W;

const TRANSITION_MS: f32 = 300.0;
const HOVER_MS: f32 = 180.0;
const TICK_FAST: Duration = Duration::from_millis(16);
const TICK_DOCK: Duration = Duration::from_millis(140);

pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

pub fn estimate_text_units(s: &str, font_size: f32) -> f32 {
    let w: f32 = s
        .chars()
        .map(|c| match c {
            ' ' | 'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '1' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 0.34,
            'W' | 'M' | 'w' | 'm' | '@' | '%' => 0.84,
            'A'..='Z' => 0.66,
            c if c.is_ascii() => 0.54,
            c if c as u32 >= 0x2E80 => 1.02,
            _ => 0.58,
        })
        .sum();
    w * font_size * 1.06
}

pub fn marquee_offset_units(text_units: f32, box_units: f32, elapsed_ms: u64, duration_ms: u64) -> f32 {
    if text_units <= box_units {
        return 0.0;
    }
    let dur = duration_ms.max(1_800) as f32;
    let hold = (dur * 0.14).clamp(350.0, 850.0);
    let t = ((elapsed_ms as f32 - hold) / (dur - 2.0 * hold).max(900.0)).clamp(0.0, 1.0);
    (text_units - box_units + 12.0) * (t * t * (3.0 - 2.0 * t))
}

fn art_to_image(a: &Artwork) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(a.size, a.size, a.bgra.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

#[derive(Clone, Serialize, Deserialize)]
struct UserConfig {
    enabled: bool,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("docklyrics").join("config.json"))
}

fn load_config() -> UserConfig {
    config_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_config(cfg: &UserConfig) {
    if let Some(p) = config_path() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, serde_json::to_vec_pretty(cfg).unwrap_or_default());
    }
}

#[derive(Clone)]
struct DisplayLine {
    primary: String,
    prev_primary: Option<String>,
    transition: f32,
    scroll_primary: f32,
    secondary: String,
    scroll_secondary: f32,
    playing: bool,
    can_previous: bool,
    can_toggle: bool,
    can_next: bool,
    cover: Option<Arc<RenderImage>>,
    app: String,
    title: String,
    artist: String,
}

struct Core {
    cfg: UserConfig,
    media: Option<Media>,
    snap: MediaSnapshot,
    track_key: Option<(String, String)>,
    fetch_gen: u64,
    lyrics: Option<TrackLyrics>,
    art: Option<(u64, Arc<RenderImage>)>,
    cur_primary: String,
    prev_primary: Option<String>,
    changed_at: Instant,

    rf_reader: RfPrefsReader,
    rf_prefs: RfPrefs,
    slot: DockSlot,
    dark_fg: bool,

    island_win: Option<WindowHandle<IslandView>>,
    island_hwnd: isize,
    island_visible: bool,
    glass_attached: bool,
    last_win_rect: PxRect,
    last_shape_px: (i32, i32, i32),

    hovered: bool,
    hover_t: f32,
    hover_anim: Option<Task<()>>,

    settings_win: Option<WindowHandle<SettingsView>>,
    _media_task: Option<Task<()>>,
    fetch_task: Option<Task<()>>,
    _loop_task: Option<Task<()>>,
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
                fetch_gen: 0,
                lyrics: None,
                art: None,
                cur_primary: String::new(),
                prev_primary: None,
                changed_at: Instant::now() - Duration::from_secs(1),
                rf_reader,
                rf_prefs,
                slot: win::find_dock_slot(),
                dark_fg: rf_prefs.dark_theme,
                island_win: None,
                island_hwnd: 0,
                island_visible: false,
                glass_attached: false,
                last_win_rect: PxRect::default(),
                last_shape_px: (0, 0, 0),
                hovered: false,
                hover_t: 0.0,
                hover_anim: None,
                settings_win: None,
                _media_task: None,
                fetch_task: None,
                _loop_task: None,
            });

            open_island_window(cx);
            sync_enabled(cx);
            start_main_loop(cx);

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
        let hwnd = handle.update(cx, |_, window, cx| {
            window.on_window_should_close(cx, |_, _| false);
            win::hwnd_of(window)
        }).unwrap_or(0);
        win::style_island(hwnd);
        win::set_island_visible(hwnd, false);
        let c = cx.global_mut::<Core>();
        c.island_win = Some(handle);
        c.island_hwnd = hwnd;
    }
}

fn sync_enabled(cx: &mut App) {
    let enabled = cx.global::<Core>().cfg.enabled;
    let has_media = cx.global::<Core>().media.is_some();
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
        c.fetch_task = None;
        c.snap = MediaSnapshot::default();
        c.lyrics = None;
        c.track_key = None;
        sync_island_geometry(cx);
        notify_views(cx);
    }
}

fn on_media_snapshot(snap: MediaSnapshot, cx: &mut App) {
    let mut fetch_req = None;
    {
        let c = cx.global_mut::<Core>();
        let art_id = snap.session.as_ref().and_then(|s| s.artwork.as_ref()).map(|a| a.id);
        if c.art.as_ref().map(|(id, _)| *id) != art_id {
            c.art = snap.session.as_ref().and_then(|s| s.artwork.as_deref()).and_then(|a| art_to_image(a).map(|im| (a.id, im)));
        }
        let new_key = snap.session.as_ref().filter(|s| !s.title.trim().is_empty()).map(|s| (s.title.clone(), s.artist.clone()));
        if new_key != c.track_key {
            c.track_key = new_key.clone();
            c.lyrics = None;
            c.fetch_gen = c.fetch_gen.wrapping_add(1);
            c.fetch_task = None;
            if let Some((title, artist)) = new_key {
                fetch_req = Some((c.fetch_gen, title, artist, snap.timeline.map(|t| t.duration_ms)));
            }
        }
        c.snap = snap;
    }

    if let Some((generation, title, artist, dur)) = fetch_req {
        let task = cx.spawn(async move |cx| {
            let fetched = cx.background_executor().spawn(async move { lyrics::fetch(&title, &artist, dur) }).await;
            cx.update(|cx| {
                if cx.global::<Core>().fetch_gen == generation {
                    cx.global_mut::<Core>().lyrics = fetched;
                    step_lyrics_and_ui(cx);
                }
            });
        });
        cx.global_mut::<Core>().fetch_task = Some(task);
    }
    step_lyrics_and_ui(cx);
}

fn start_main_loop(cx: &mut App) {
    let task = cx.spawn(async move |cx| {
        let mut last_dock_check = Instant::now() - Duration::from_secs(1);
        loop {
            let delay = cx.update(|cx| {
                let now = Instant::now();
                if now.saturating_duration_since(last_dock_check) >= TICK_DOCK {
                    last_dock_check = now;
                    poll_dock_and_prefs(cx);
                }
                step_lyrics_and_ui(cx);
                let c = cx.global::<Core>();
                let transitioning = now.saturating_duration_since(c.changed_at).as_millis() < TRANSITION_MS as u128 + 32;
                let playing = c.snap.session.as_ref().is_some_and(|s| s.playing);
                let scrolling = playing && estimate_text_units(&c.cur_primary, 12.5) > TEXT_W;
                if c.island_visible && (transitioning || scrolling) {
                    TICK_FAST
                } else {
                    TICK_DOCK
                }
            });
            cx.background_executor().timer(delay).await;
        }
    });
    cx.global_mut::<Core>()._loop_task = Some(task);
}

fn poll_dock_and_prefs(cx: &mut App) {
    let (prefs, prefs_changed, slot, slot_changed, tone_changed) = {
        let c = cx.global_mut::<Core>();
        let (prefs, p_ch) = c.rf_reader.refresh();
        if p_ch {
            c.rf_prefs = prefs;
        }
        let slot = win::find_dock_slot();
        let s_ch = slot != c.slot;
        c.slot = slot;

        let want_dark = if prefs.adaptive_tone && c.glass_attached {
            rf_glass::backdrop_luma(c.island_hwnd).map_or(prefs.dark_theme, |luma| luma < 0.56)
        } else {
            prefs.dark_theme
        };
        let t_ch = want_dark != c.dark_fg;
        c.dark_fg = want_dark;
        (prefs, p_ch, slot, s_ch, t_ch)
    };

    if prefs_changed {
        apply_glass_look(&prefs);
    }
    let _ = slot;
    if slot_changed || prefs_changed || tone_changed {
        sync_island_geometry(cx);
        notify_views(cx);
    }
}

fn step_lyrics_and_ui(cx: &mut App) {
    let now = Instant::now();
    {
        let c = cx.global_mut::<Core>();
        let next_p = compute_raw_lines(c, now).map(|(p, ..)| p).unwrap_or_default();
        if next_p != c.cur_primary {
            c.prev_primary = (!c.cur_primary.is_empty() && !next_p.is_empty()).then(|| std::mem::take(&mut c.cur_primary));
            if c.prev_primary.is_some() {
                c.changed_at = now;
            }
            c.cur_primary = next_p;
        }
    }
    sync_island_geometry(cx);
    notify_views(cx);
}

fn sync_island_geometry(cx: &mut App) {
    let (hwnd, want_show, target_win, shape_w, shape_h, radius_px, opaque, dark_fg, was_vis, was_glass, prev_rect, prev_shape) = {
        let c = cx.global_mut::<Core>();
        let has_track = c.cfg.enabled && c.snap.session.as_ref().is_some_and(|s| !s.title.trim().is_empty());
        match (has_track, c.slot) {
            (true, DockSlot::Ready { left_island, max_right, scale }) => {
                let h_px = left_island.height().max(24);
                let unit_px = h_px as f32 / BASE_H;
                let gap_px = (8.0 * scale).round() as i32;
                let x = left_island.right + gap_px;
                let max_w_px = (MAX_UNITS * unit_px).round() as i32;
                let rest_w_px = (REST_UNITS * unit_px).round() as i32;
                let cur_w_px = ((REST_UNITS + CONTROLS_W * c.hover_t) * unit_px).round() as i32;

                if x + rest_w_px > max_right {
                    // Not enough horizontal room between Left Island and Middle Island.
                    (c.island_hwnd, false, c.last_win_rect, 0, 0, 0.0, c.rf_prefs.opaque, c.dark_fg, c.island_visible, c.glass_attached, c.last_win_rect, c.last_shape_px)
                } else {
                    let allowed_max = max_w_px.min((max_right - x).max(rest_w_px));
                    let shape_w = cur_w_px.min(allowed_max);
                    let win_rect = PxRect { left: x, top: left_island.top, right: x + allowed_max, bottom: left_island.top + h_px };
                    let r_px = (c.rf_prefs.corner_radius * unit_px).min(h_px as f32 * 0.5);
                    (c.island_hwnd, true, win_rect, shape_w, h_px, r_px, c.rf_prefs.opaque, c.dark_fg, c.island_visible, c.glass_attached, c.last_win_rect, c.last_shape_px)
                }
            }
            _ => {
                if c.hovered || c.hover_t > 0.0 {
                    c.hovered = false;
                    c.hover_t = 0.0;
                    c.hover_anim = None;
                }
                (c.island_hwnd, false, c.last_win_rect, 0, 0, 0.0, c.rf_prefs.opaque, c.dark_fg, c.island_visible, c.glass_attached, c.last_win_rect, c.last_shape_px)
            }
        }
    };

    if hwnd == 0 {
        return;
    }

    if !want_show {
        if was_vis {
            win::set_island_visible(hwnd, false);
            cx.global_mut::<Core>().island_visible = false;
        }
        if was_glass {
            rf_glass::detach(hwnd);
            cx.global_mut::<Core>().glass_attached = false;
        }
        return;
    }

    if target_win != prev_rect {
        win::place_island_window(hwnd, target_win.left, target_win.top, target_win.width(), target_win.height());
        cx.global_mut::<Core>().last_win_rect = target_win;
    }

    let r_i = radius_px.round() as i32;
    if (shape_w, shape_h, r_i) != prev_shape {
        win::set_rounded_region(hwnd, shape_w, shape_h, radius_px);
        cx.global_mut::<Core>().last_shape_px = (shape_w, shape_h, r_i);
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
        }
    } else if !was_glass {
        if rf_glass::attach_with(hwnd, opts) {
            cx.global_mut::<Core>().glass_attached = true;
        }
    } else {
        rf_glass::set_options(hwnd, opts);
    }

    if !was_vis {
        win::set_island_visible(hwnd, true);
        rf_glass::shown(hwnd);
        cx.global_mut::<Core>().island_visible = true;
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
                if let Some(w) = cx.global::<Core>().island_win {
                    let _ = w.update(cx, |_, _, cx| cx.notify());
                }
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

fn notify_views(cx: &mut App) {
    if let Some(w) = cx.global::<Core>().island_win {
        let _ = w.update(cx, |_, _, cx| cx.notify());
    }
    if let Some(w) = cx.global::<Core>().settings_win {
        let _ = w.update(cx, |_, _, cx| cx.notify());
    }
}

fn compute_raw_lines(c: &Core, now: Instant) -> Option<(String, String, u64, u64)> {
    let session = c.snap.session.as_ref()?;
    let (title, artist) = (session.title.trim(), session.artist.trim());
    if title.is_empty() {
        return None;
    }
    if let (Some(tl), Some(timeline)) = (c.lyrics.as_ref(), c.snap.timeline) {
        let pos = timeline.position_at(now, session.playing);
        if !tl.lines.is_empty() {
            let idx = tl.lines.partition_point(|l| l.time_ms <= pos);
            let next = tl.lines[idx..].iter().find(|l| !l.text.is_empty()).map(|l| l.text.as_str());
            if idx == 0 {
                return Some((title.into(), next.unwrap_or(artist).into(), pos, tl.lines[0].time_ms.max(2_500)));
            }
            let cur = &tl.lines[idx - 1];
            let end = tl.lines.get(idx).map_or(timeline.duration_ms.max(cur.time_ms + 4_000), |l| l.time_ms);
            let primary = if cur.text.is_empty() { title } else { &cur.text };
            let secondary = match next {
                Some(n) => n.into(),
                None if !artist.is_empty() => format!("{title} · {artist}"),
                None => title.into(),
            };
            return Some((primary.into(), secondary, pos.saturating_sub(cur.time_ms), end.saturating_sub(cur.time_ms).max(1_800)));
        }
        if tl.instrumental {
            let sec = if artist.is_empty() { "♪ Instrumental".into() } else { format!("♪ {artist}") };
            return Some((title.into(), sec, now.saturating_duration_since(c.changed_at).as_millis() as u64 % 8_000, 8_000));
        }
    }
    Some((title.into(), artist.into(), now.saturating_duration_since(c.changed_at).as_millis() as u64 % 8_000, 8_000))
}

fn current_display(c: &Core) -> Option<DisplayLine> {
    let s = c.snap.session.as_ref()?;
    let now = Instant::now();
    let (primary, secondary, elapsed, dur) = compute_raw_lines(c, now)?;
    let raw_t = (now.saturating_duration_since(c.changed_at).as_secs_f32() * 1000.0 / TRANSITION_MS).clamp(0.0, 1.0);
    Some(DisplayLine {
        scroll_primary: marquee_offset_units(estimate_text_units(&primary, 12.5), TEXT_W, elapsed, dur),
        scroll_secondary: marquee_offset_units(estimate_text_units(&secondary, 10.5), TEXT_W, elapsed, dur),
        primary,
        prev_primary: (raw_t < 1.0).then(|| c.prev_primary.clone()).flatten(),
        transition: ease_out_cubic(raw_t),
        secondary,
        playing: s.playing,
        can_previous: s.can_previous,
        can_toggle: s.can_toggle,
        can_next: s.can_next,
        cover: c.art.as_ref().map(|(_, im)| im.clone()),
        app: s.app.clone(),
        title: s.title.clone(),
        artist: s.artist.clone(),
    })
}

struct IslandView;

impl Render for IslandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<Core>();
        let Some(ly) = current_display(c).filter(|_| c.island_visible) else {
            return div().size_full().into_any_element();
        };

        let win_h_logical = f32::from(window.bounds().size.height).max(24.0);
        let k = (win_h_logical / BASE_H).clamp(0.6, 1.8);
        let ht = c.hover_t;
        let pill_w = (REST_UNITS + CONTROLS_W * ht) * k;
        let radius = (c.rf_prefs.corner_radius * k).min(win_h_logical * 0.5);

        let dark = c.dark_fg;
        let glass_running = !c.rf_prefs.opaque && matches!(rf_glass::state(c.island_hwnd), rf_glass::GlassState::Running);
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

        let alpha = if ly.playing || c.hovered { 1.0 } else { 0.70 };
        let tr = ly.transition;

        let cover_el: AnyElement = match ly.cover {
            Some(im) => gpui_kit::img(im).size(px(COVER * k)).rounded(px(6. * k)).opacity(alpha).flex_shrink_0().into_any_element(),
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
            .children(ly.prev_primary.map(|prev| {
                div()
                    .absolute()
                    .left_0()
                    .top(px(-14.0 * tr * k))
                    .whitespace_nowrap()
                    .text_size(px(12.5 * k))
                    .line_height(px(16. * k))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_primary)
                    .opacity((1.0 - tr) * alpha)
                    .child(prev)
            }))
            .child(
                div()
                    .absolute()
                    .left(px(-ly.scroll_primary * k))
                    .top(px(12.0 * (1.0 - tr) * k))
                    .whitespace_nowrap()
                    .text_size(px(12.5 * k))
                    .line_height(px(16. * k))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_primary)
                    .opacity(tr * alpha)
                    .child(ly.primary),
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
                        .left(px(-ly.scroll_secondary * k))
                        .top(px(5.0 * (1.0 - tr) * k))
                        .whitespace_nowrap()
                        .text_size(px(10.5 * k))
                        .line_height(px(13. * k))
                        .text_color(text_secondary)
                        .opacity((0.6 + 0.4 * tr) * alpha)
                        .child(ly.secondary),
                )
        });

        let text_col = v_flex()
            .w(px(TEXT_W * k))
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
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            send_transport(cmd, cx);
                        })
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
                .child(media_btn("dl-prev", L::SkipBack, ly.can_previous, Transport::Previous))
                .child(media_btn("dl-play", if ly.playing { L::Pause } else { L::Play }, ly.can_toggle, Transport::PlayPause))
                .child(media_btn("dl-next", L::SkipForward, ly.can_next, Transport::Next))
        });

        div()
            .size_full()
            .child(
                h_flex()
                    .id("docklyrics-pill")
                    .w(px(pill_w))
                    .h_full()
                    .px(px(PAD_X * k))
                    .gap(px(COVER_GAP * k))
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
                    .child(cover_el)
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
    if let Some(existing) = cx.global::<Core>().settings_win {
        if existing
            .update(cx, |_, window, cx| {
                window.activate_window();
                cx.activate(true);
            })
            .is_ok()
        {
            return;
        }
    }

    let bounds = Bounds::centered(None, size(px(440.), px(350.)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(400.), px(330.))),
        titlebar: Some(TitlebarOptions { title: Some("DockLyrics".into()), ..Default::default() }),
        is_resizable: false,
        ..Default::default()
    };

    if let Ok(handle) = cx.open_window_sync(opts, |_, cx| cx.new(|_| SettingsView { startup: win::startup_enabled() })) {
        let _ = handle.update(cx, |_, window, cx| {
            let dark = cx.global::<Core>().rf_prefs.dark_theme;
            unsafe {
                let h = windows::Win32::Foundation::HWND(win::hwnd_of(window) as *mut _);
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
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<Core>();
        let dark = c.rf_prefs.dark_theme;
        let enabled = c.cfg.enabled;
        let startup = self.startup;

        let bg = if dark { hsla(222. / 360., 0.16, 0.10, 1.0) } else { hsla(210. / 360., 0.20, 0.97, 1.0) };
        let card_bg = if dark { hsla(222. / 360., 0.14, 0.14, 1.0) } else { hsla(0., 0., 1.0, 1.0) };
        let border = if dark { hsla(0., 0., 1., 0.09) } else { hsla(0., 0., 0., 0.09) };
        let fg = if dark { hsla(0., 0., 0.96, 1.0) } else { hsla(222. / 360., 0.20, 0.12, 1.0) };
        let sub = if dark { hsla(0., 0., 0.72, 1.0) } else { hsla(222. / 360., 0.12, 0.40, 1.0) };
        let accent = hsla(212. / 360., 0.88, 0.55, 1.0);
        let danger = hsla(0. / 360., 0.72, 0.54, 1.0);

        let dock_status = match c.slot {
            DockSlot::Ready { .. } => ("Connected to rustyfiles Dock", hsla(142. / 360., 0.70, 0.45, 1.0)),
            DockSlot::PanelOpen => ("Start / panel open (lyrics paused)", hsla(38. / 360., 0.85, 0.52, 1.0)),
            DockSlot::Hidden => ("Waiting for rustyfiles Dock...", sub),
        };

        let track_status = match current_display(c) {
            Some(d) if !d.artist.is_empty() => format!("{}: {} — {}", d.app, d.title, d.artist),
            Some(d) => format!("{}: {}", d.app, d.title),
            None => "No active music session (Spotify, Apple Music, YouTube Music)".to_string(),
        };

        let toggle_pill = |id: &'static str, on: bool| {
            let track_col = if on { accent } else if dark { hsla(0., 0., 1., 0.18) } else { hsla(0., 0., 0., 0.18) };
            div()
                .id(id)
                .w(px(40.))
                .h(px(22.))
                .rounded_full()
                .bg(track_col)
                .p(px(2.))
                .flex()
                .items_center()
                .when(on, |d| d.justify_end())
                .cursor_pointer()
                .child(div().size(px(18.)).rounded_full().bg(hsla(0., 0., 1., 1.0)))
        };

        v_flex()
            .size_full()
            .bg(bg)
            .p(px(20.))
            .justify_between()
            .child(
                v_flex()
                    .gap(px(14.))
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .items_center()
                            .child(
                                div()
                                    .size(px(36.))
                                    .rounded(px(10.))
                                    .bg(accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(L::Music).size(px(18.)).text_color(hsla(0., 0., 1., 1.0))),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child("DockLyrics"))
                                    .child(div().text_size(px(12.)).text_color(sub).child("v0.1.0 · Synchronized lyrics for the rustyfiles Dock")),
                            ),
                    )
                    .child(
                        v_flex()
                            .p(px(12.))
                            .gap(px(4.))
                            .rounded(px(10.))
                            .bg(card_bg)
                            .border_1()
                            .border_color(border)
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(div().size(px(8.)).rounded_full().bg(dock_status.1))
                                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(fg).child(dock_status.0)),
                            )
                            .child(div().text_size(px(11.5)).text_color(sub).truncate().child(track_status)),
                    )
                    .child(
                        v_flex()
                            .rounded(px(10.))
                            .bg(card_bg)
                            .border_1()
                            .border_color(border)
                            .child(
                                h_flex()
                                    .px(px(14.))
                                    .py(px(11.))
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        v_flex()
                                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(fg).child("Show synchronized lyrics"))
                                            .child(div().text_size(px(11.)).text_color(sub).child("Display synced LRCLIB lyrics next to the Left Island")),
                                    )
                                    .child(toggle_pill("sw-enabled", enabled).on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        let next = !cx.global::<Core>().cfg.enabled;
                                        cx.global_mut::<Core>().cfg.enabled = next;
                                        save_config(&cx.global::<Core>().cfg);
                                        sync_enabled(cx);
                                        notify_views(cx);
                                    })),
                            )
                            .child(div().h(px(1.)).w_full().bg(border))
                            .child(
                                h_flex()
                                    .px(px(14.))
                                    .py(px(11.))
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        v_flex()
                                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(fg).child("Start with Windows"))
                                            .child(div().text_size(px(11.)).text_color(sub).child("Launch silently in the background when you sign in")),
                                    )
                                    .child(toggle_pill("sw-startup", startup).on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|me, _, _, cx| {
                                            let want = !me.startup;
                                            if win::set_startup(want) {
                                                me.startup = want;
                                                cx.notify();
                                            }
                                        }),
                                    )),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(11.)).text_color(sub).child("Closing this window keeps DockLyrics active."))
                    .child(
                        div()
                            .id("btn-quit")
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(7.))
                            .bg(danger)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                let hwnd = cx.global::<Core>().island_hwnd;
                                if hwnd != 0 {
                                    rf_glass::detach(hwnd);
                                }
                                cx.quit();
                            })
                            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(hsla(0., 0., 1., 1.0)).child("Quit DockLyrics")),
                    ),
            )
    }
}
