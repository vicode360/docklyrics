#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dock;
mod lyrics;
mod media;
mod playback;
mod win;
mod worker;

use std::path::PathBuf;
use std::sync::Arc;
use std::io::{BufRead, Write};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::media::{Artwork, MediaSession};
use crate::playback::Cue;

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

// The settings process shares only display state with the playback worker.
#[derive(Default, Serialize, Deserialize)]
struct Status {
    connected: bool,
    session: Option<MediaSession>,
    timed: bool,
    loading: bool,
    instrumental: Option<bool>,
    cover: Option<u64>,
    artwork: Option<Artwork>,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Configure(UserConfig),
    Quit,
}

fn request(req: Request) {
    if let Ok(line) = serde_json::to_string(&req) {
        let _ = writeln!(std::io::stdout().lock(), "{line}");
    }
}

struct Core {
    cfg: UserConfig,
    info: Status,
    art: Option<(u64, Arc<RenderImage>)>,
    settings_win: Option<WindowHandle<SettingsView>>,
    dark: bool,
}

impl Global for Core {}

fn main() {
    if !std::env::args().any(|a| a == "--settings-ui") {
        return worker::run();
    }
    let (tx, mut rx) = unbounded();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let msg = if line == "focus" {
                None
            } else if let Ok(info) = serde_json::from_str::<Status>(&line) {
                Some(info)
            } else {
                continue;
            };
            if tx.unbounded_send(msg).is_err() { break; }
        }
    });
    gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.set_global(Core {
                cfg: load_config(),
                info: Status::default(),
                art: None,
                settings_win: None,
                dark: win::system_is_dark(),
            });
            cx.spawn(async move |cx| {
                while let Some(msg) = rx.next().await {
                    cx.update(|cx| {
                        let Some(mut info) = msg else { return open_settings_window(cx) };
                        let c = cx.global_mut::<Core>();
                        let old = if c.art.as_ref().map(|a| a.0) != info.cover {
                            let old = c.art.take();
                            c.art = info.artwork.take().and_then(|a| art_to_image(&a).map(|im| (a.id, im)));
                            old
                        } else { None };
                        c.info = info;
                        if let Some((_, image)) = old { cx.drop_image(image, None); }
                        if cx.global::<Core>().settings_win.is_none() {
                            open_settings_window(cx);
                        } else {
                            notify_settings(cx);
                        }
                    });
                }
                cx.update(|cx| cx.quit());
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
                    cx.quit();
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
    request(Request::Configure(cfg.clone()));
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
        } else if c.info.connected {
            ("Connected to the left Dock island", color(0x50d6a0, 0x148760))
        } else {
            ("Waiting for a compatible rustyfiles Dock", muted)
        };
        let (title, subtitle, status) = match &c.info.session {
            Some(s) if !s.title.trim().is_empty() => {
                let detail = if s.artist.is_empty() { s.app.clone() } else { format!("{} · {}", s.artist, s.app) };
                let state = match &c.info.instrumental {
                    _ if !s.playing => "Paused",
                    _ if c.info.loading => "Loading",
                    Some(true) => "Instrumental",
                    _ if !c.info.timed => "No timing",
                    Some(_) => "Synced",
                    None => "No lyrics",
                };
                (s.title.clone(), detail, Some(state))
            }
            _ if !enabled => ("Music detection is off".into(), "Turn on lyrics to follow your music.".into(), None),
            _ if !c.info.connected => ("Waiting for the Dock".into(), "Install from Add-ons and enable the updated Dock.".into(), None),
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
                        request(Request::Configure(cfg.clone()));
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
                    .on_mouse_down(MouseButton::Left, |_, _, _| {
                        request(Request::Quit);
                    })
                    .child("Quit DockLyrics")))
    }
}

#[cfg(test)]
mod tests {
    use super::{Request, Status, UserConfig};

    #[test]
    fn settings_commands_preserve_negative_offsets_and_quit_separately() {
        let cfg = UserConfig { enabled: false, delay_ms: -250 };
        let line = serde_json::to_string(&Request::Configure(cfg)).unwrap();
        let Request::Configure(value) = serde_json::from_str(&line).unwrap() else { panic!() };
        assert!(!value.enabled);
        assert_eq!(value.delay_ms, -250);
        assert!(matches!(serde_json::from_str::<Request>(r#""Quit""#), Ok(Request::Quit)));
    }

    #[test]
    fn status_identifies_a_retained_cover_without_retransmitting_pixels() {
        let info = Status { cover: Some(42), timed: true, instrumental: Some(false), ..Default::default() };
        let line = serde_json::to_string(&info).unwrap();
        let received: Status = serde_json::from_str(&line).unwrap();
        assert_eq!(received.cover, Some(42));
        assert!(received.artwork.is_none());
        assert_eq!(received.instrumental, Some(false));
    }

    #[test]
    fn older_settings_keep_the_enabled_flag_with_zero_delay() {
        let cfg: UserConfig = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.delay_ms, 0);
    }
}
