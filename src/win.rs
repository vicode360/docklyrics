//! Win32 helpers: single-instance wake event, Start-with-Windows registry entry, rustyfiles Dock island discovery,
//! frameless non-activating island window styling, and rustyfiles `settings.toml` reader.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_NCRENDERING_POLICY,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, GetMonitorInfoW, GetWindowRgnBox, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, NULLREGION,
    RGN_ERROR, SetWindowRgn,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, EnumWindows, GCL_STYLE, GWL_EXSTYLE, GWL_STYLE, GWLP_WNDPROC, GetClassLongPtrW,
    GetClassNameW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, MINMAXINFO,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSENDCHANGING,
    SWP_NOSIZE, SWP_NOZORDER, SetClassLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_GETMINMAXINFO,
    WM_MOUSEACTIVATE, WM_NCCALCSIZE, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{PCWSTR, PWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PxRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PxRect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }
    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Claims the single instance. If another instance is already running, signals it to open its Settings window and returns `None`.
pub fn claim_single_instance() -> Option<UnboundedReceiver<()>> {
    unsafe {
        let event = CreateEventW(None, false, false, w!("Local\\DockLyricsShowSettings")).ok()?;
        let mutex = CreateMutexW(None, false, w!("Local\\DockLyricsSingleInstance")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = SetEvent(event);
            let _ = CloseHandle(mutex);
            let _ = CloseHandle(event);
            return None;
        }
        // Keep mutex handle alive for the lifetime of the process.
        let _ = mutex;
        let (tx, rx) = unbounded::<()>();
        let ev_raw = event.0 as usize;
        let _ = std::thread::Builder::new().name("dl-wake".into()).spawn(move || {
            let h = windows::Win32::Foundation::HANDLE(ev_raw as *mut _);
            loop {
                if WaitForSingleObject(h, INFINITE) == windows::Win32::Foundation::WAIT_OBJECT_0 {
                    if tx.unbounded_send(()).is_err() {
                        break;
                    }
                } else {
                    break;
                }
            }
        });
        Some(rx)
    }
}

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("DockLyrics");

pub fn startup_enabled() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_QUERY_VALUE, &mut key).is_err() {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(key, RUN_NAME, None, None, None, Some(&mut size)).is_ok() && size > 2;
        let _ = RegCloseKey(key);
        exists
    }
}

pub fn set_startup(enable: bool) -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None).is_err() {
            return false;
        }
        let ok = if enable {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --background", exe.display());
                let wide = wide_null(&cmd);
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(key, RUN_NAME, Some(0), REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            let _ = RegDeleteValueW(key, RUN_NAME);
            true
        };
        let _ = RegCloseKey(key);
        ok
    }
}

pub fn hwnd_of(window: &gpui_kit::Window) -> isize {
    match HasWindowHandle::window_handle(window) {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get(),
            _ => 0,
        },
        Err(_) => 0,
    }
}

const MA_NOACTIVATE: isize = 3;
const CS_DROPSHADOW: usize = 0x0002_0000;
static PREV_PROC: Mutex<Option<(isize, isize)>> = Mutex::new(None);

unsafe extern "system" fn island_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE);
    }
    if msg == WM_NCCALCSIZE {
        return LRESULT(0);
    }
    if msg == WM_GETMINMAXINFO && lp.0 != 0 {
        unsafe {
            let info = &mut *(lp.0 as *mut MINMAXINFO);
            info.ptMinTrackSize.x = 1;
            info.ptMinTrackSize.y = 1;
        }
        return LRESULT(0);
    }
    let prev = PREV_PROC.lock().ok().and_then(|g| g.filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, p)| p));
    unsafe {
        match prev {
            Some(p) => CallWindowProcW(Some(std::mem::transmute::<isize, unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>(p)), hwnd, msg, wp, lp),
            None => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Styles `hwnd` as a frameless, non-activating, topmost floating Dock island.
pub fn style_island(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let h = HWND(hwnd as *mut _);
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let next_ex = (ex | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) & !WS_EX_APPWINDOW.0;
        SetWindowLongPtrW(h, GWL_EXSTYLE, next_ex as isize);

        let cls = GetClassLongPtrW(h, GCL_STYLE) as usize;
        if cls & CS_DROPSHADOW != 0 {
            SetClassLongPtrW(h, GCL_STYLE, (cls & !CS_DROPSHADOW) as isize);
        }

        let no_border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &no_border as *const _ as *const _, size_of::<u32>() as u32);
        let ncrp = DWMNCRP_DISABLED;
        let _ = DwmSetWindowAttribute(h, DWMWA_NCRENDERING_POLICY, &ncrp as *const _ as *const _, size_of::<i32>() as u32);
        let corners = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &corners as *const _ as *const _, size_of::<i32>() as u32);
        let peek: u32 = 1;
        let _ = DwmSetWindowAttribute(h, DWMWA_EXCLUDED_FROM_PEEK, &peek as *const _ as *const _, size_of::<u32>() as u32);

        let prev = SetWindowLongPtrW(h, GWLP_WNDPROC, island_wndproc as *const () as usize as isize);
        if prev != 0
            && let Ok(mut g) = PREV_PROC.lock()
        {
            *g = Some((hwnd, prev));
        }

        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
    }
}

pub fn ensure_settings_visible(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !h.is_invalid() && !IsWindowVisible(h).as_bool() {
            let _ = ShowWindow(h, windows::Win32::UI::WindowsAndMessaging::SW_SHOW);
        }
    }
}

pub fn set_island_visible(hwnd: isize, visible: bool) {
    if hwnd == 0 {
        return;
    }
    let h = HWND(hwnd as *mut _);
    unsafe {
        if visible {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        } else {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

pub fn place_island_window(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    if hwnd == 0 {
        return;
    }
    let _aware = DpiAware::enter();
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            Some(HWND_TOPMOST),
            x,
            y,
            w.max(1),
            h.max(1),
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING,
        );
    }
}

pub fn set_rounded_region(hwnd: isize, w_px: i32, h_px: i32, radius_px: f32) {
    if hwnd == 0 {
        return;
    }
    let d = (radius_px * 2.0).round() as i32;
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, w_px.max(1) + 1, h_px.max(1) + 1, d, d);
        // Windows takes ownership of the region only on success.
        if !rgn.is_invalid() && SetWindowRgn(HWND(hwnd as *mut _), Some(rgn), true) == 0 {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(rgn.into());
        }
    }
}

struct DpiAware(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);
impl DpiAware {
    fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for DpiAware {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DockSlot {
    /// Dock not running or hidden (e.g. full-screen app or auto-hide).
    Hidden,
    /// Start menu or left-side panel is currently open: hide lyrics until it closes.
    PanelOpen,
    /// Free rectangles in device pixels, with the Dock's margins already removed.
    Ready {
        left: PxRect,
        right: Option<PxRect>,
    },
}

fn is_rustyfiles_pid(pid: u32, cache: &mut HashMap<u32, bool>) -> bool {
    if let Some(&v) = cache.get(&pid) {
        return v;
    }
    let is_rf = unsafe {
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            if ok {
                let p = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
                p.ends_with("\\rustyfiles.exe") || p.ends_with("/rustyfiles.exe")
            } else {
                false
            }
        } else {
            false
        }
    };
    cache.insert(pid, is_rf);
    is_rf
}

fn effective_glass_rect(hwnd: HWND, win: PxRect) -> PxRect {
    unsafe {
        let mut rgn = RECT::default();
        let kind = GetWindowRgnBox(hwnd, &mut rgn);
        if kind != RGN_ERROR && kind != NULLREGION && rgn.right > rgn.left && rgn.bottom > rgn.top {
            PxRect {
                left: win.left + rgn.left,
                top: win.top + rgn.top,
                right: win.left + rgn.right,
                bottom: win.top + rgn.bottom,
            }
        } else {
            win
        }
    }
}

/// Locates rustyfiles' primary-monitor Left Island (and checks whether Start/panels are open).
pub fn find_dock_slot() -> DockSlot {
    let _aware = DpiAware::enter();
    let (mon, scale) = unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if hmon.is_invalid() {
            return DockSlot::Hidden;
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return DockSlot::Hidden;
        }
        let (mut dx, mut dy) = (0u32, 0u32);
        let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 { dx } else { 96 };
        let r = mi.rcMonitor;
        (PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }, dpi as f32 / 96.0)
    };

    struct WalkCtx {
        mon: PxRect,
        scale: f32,
        pids: HashMap<u32, bool>,
        panel_open: bool,
        islands: Vec<PxRect>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        unsafe {
            let ctx = &mut *(lparam.0 as *mut WalkCtx);
            if !IsWindowVisible(hwnd).as_bool() {
                return true.into();
            }
            // Reject non-GPUI windows before opening processes to query their paths.
            let mut cls_buf = [0u16; 16];
            let cls_len = GetClassNameW(hwnd, &mut cls_buf);
            if !cls_buf[..cls_len as usize].iter().copied().eq("Zed::Window".encode_utf16()) {
                return true.into();
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == std::process::id() || !is_rustyfiles_pid(pid, &mut ctx.pids) {
                return true.into();
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return true.into();
            }
            let win = PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
            if win.width() <= 0 || win.height() <= 0 {
                return true.into();
            }
            // Must overlap the primary monitor horizontally and vertically.
            if win.right <= ctx.mon.left + 8 || win.left >= ctx.mon.right - 8 || win.bottom <= ctx.mon.top + 8 || win.top >= ctx.mon.bottom + 8 {
                return true.into();
            }
            // Ignore the full-screen desktop cover (`shell_desktop_cover`, e.g. 1920x1079).
            if win.width() >= ctx.mon.width() - 16 && win.height() >= ctx.mon.height() - 16 {
                return true.into();
            }

            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
            let is_tool = (ex & WS_EX_TOOLWINDOW.0) != 0;
            let no_activate = (ex & WS_EX_NOACTIVATE.0) != 0;

            let glass = effective_glass_rect(hwnd, win);

            // Detect an open Start / Search popup on the left side of the primary monitor (frameless popup >= 160 px tall).
            if !has_caption
                && glass.height() >= (160.0 * ctx.scale) as i32
                && glass.width() >= (180.0 * ctx.scale) as i32
                && glass.left < ctx.mon.left + (ctx.mon.width() * 3) / 5
            {
                ctx.panel_open = true;
                return true.into();
            }

            // Detect horizontal bottom Dock islands (toolwindow + noactivate, near bottom edge, not full-width backdrop bar).
            if is_tool
                && no_activate
                && glass.height() >= (24.0 * ctx.scale) as i32
                && glass.height() <= (135.0 * ctx.scale) as i32
                && glass.width() >= (36.0 * ctx.scale) as i32
                && glass.width() < ctx.mon.width() - (24.0 * ctx.scale) as i32
                && glass.bottom >= ctx.mon.bottom - (180.0 * ctx.scale) as i32
            {
                ctx.islands.push(glass);
            }
            true.into()
        }
    }

    let mut ctx = WalkCtx { mon, scale, pids: HashMap::new(), panel_open: false, islands: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut WalkCtx as isize));
    }

    if ctx.panel_open {
        return DockSlot::PanelOpen;
    }
    dock_gaps(&mut ctx.islands, mon, scale)
}

fn dock_gaps(islands: &mut [PxRect], mon: PxRect, scale: f32) -> DockSlot {
    islands.sort_unstable_by_key(|r| r.left);
    let Some(&first) = islands.first() else { return DockSlot::Hidden };
    if first.left > mon.left + mon.width() / 2 {
        return DockSlot::Hidden;
    }
    let gap = (8.0 * scale).round() as i32;
    let between = |start: i32, end: i32, anchor: PxRect| PxRect {
        left: start + gap,
        right: end - gap,
        ..anchor
    };
    let left = between(first.right, islands.get(1).map_or(mon.right, |r| r.left), first);
    // An expanded left island (e.g. the built-in player) can consume the entire first gap.
    let right = (islands.len() >= 3).then(|| {
        let last = islands[islands.len() - 1];
        let previous_end = islands[..islands.len() - 1].iter().map(|r| r.right).max().unwrap_or(first.right);
        between(previous_end, last.left, last)
    });
    DockSlot::Ready { left, right }
}

/// Visual preferences synced from `%APPDATA%\rustyfiles\settings.toml`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RfPrefs {
    pub native_lyrics: bool,
    pub corner_radius: f32,
    pub opaque: bool,
    pub adaptive_tone: bool,
    pub dark_theme: bool,
    pub hg_frost: f32,
    pub hg_tint: f32,
    pub hg_refraction: f32,
    pub hg_saturation: f32,
    pub hg_freeze_behind: bool,
}

impl Default for RfPrefs {
    fn default() -> Self {
        Self {
            native_lyrics: false,
            corner_radius: 24.0,
            opaque: false,
            adaptive_tone: true,
            dark_theme: true,
            hg_frost: 52.0,
            hg_tint: 50.0,
            hg_refraction: 67.0,
            hg_saturation: 62.0,
            hg_freeze_behind: false,
        }
    }
}

pub struct RfPrefsReader {
    path: Option<PathBuf>,
    last_mod: Option<SystemTime>,
    cached: RfPrefs,
}

impl RfPrefsReader {
    pub fn new() -> Self {
        let path = std::env::var_os("RUSTYFILES_CONFIG_DIR").filter(|p| !p.is_empty())
            .map(PathBuf::from).or_else(|| dirs::config_dir().map(|d| d.join("rustyfiles")))
            .map(|d| d.join("settings.toml"));
        Self { path, last_mod: None, cached: RfPrefs::default() }
    }

    /// Re-reads `settings.toml` only when its modification timestamp changed. Returns `(prefs, changed)`.
    pub fn refresh(&mut self) -> (RfPrefs, bool) {
        let Some(path) = &self.path else { return (self.cached, false) };
        let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if mtime == self.last_mod {
            return (self.cached, false);
        }
        if mtime.is_none() {
            self.last_mod = None;
            let changed = self.cached.native_lyrics;
            self.cached.native_lyrics = false;
            return (self.cached, changed);
        }
        let Ok(raw) = std::fs::read_to_string(path) else { return (self.cached, false) };
        let Ok(tbl) = raw.parse::<toml::Table>() else { return (self.cached, false) };
        self.last_mod = mtime;

        let num = |k: &str, def: f32| tbl.get(k).and_then(|v| v.as_integer().map(|i| i as f32).or_else(|| v.as_float().map(|f| f as f32))).unwrap_or(def);
        let flag = |k: &str, def: bool| tbl.get(k).and_then(|v| v.as_bool()).unwrap_or(def);
        let dark_theme = match tbl.get("theme").and_then(|v| v.as_str()) {
            Some("light") => false,
            Some("dark") => true,
            _ => system_is_dark(),
        };

        let next = RfPrefs {
            native_lyrics: flag("dock_lyrics", false),
            corner_radius: num("dock_corner_radius", 24.0).clamp(4.0, 32.0),
            opaque: flag("dock_opaque", false),
            adaptive_tone: flag("dock_adaptive_tone", true),
            dark_theme,
            hg_frost: num("hg_frost", 52.0),
            hg_tint: num("hg_tint", 50.0),
            hg_refraction: num("hg_refraction", 67.0),
            hg_saturation: num("hg_saturation", 62.0),
            hg_freeze_behind: flag("hg_freeze_behind", false),
        };
        let changed = next != self.cached;
        self.cached = next;
        (self.cached, changed)
    }
}

#[test]
fn native_lyrics_standby_follows_rustyfiles_preferences() {
    use std::io::Write;
    let path = std::env::temp_dir().join(format!("docklyrics-prefs-{}.toml", std::process::id()));
    let mut reader = RfPrefsReader { path: Some(path.clone()), last_mod: None, cached: RfPrefs::default() };
    assert!(!reader.refresh().0.native_lyrics);
    std::fs::File::create_new(&path).unwrap().write_all(b"dock_lyrics = true\n").unwrap();
    let (active, changed) = reader.refresh();
    std::fs::remove_file(path).unwrap();
    assert!(changed && active.native_lyrics);
    let (inactive, changed) = reader.refresh();
    assert!(changed && !inactive.native_lyrics);
}

pub fn system_is_dark() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            Some(0),
            KEY_QUERY_VALUE,
            &mut key,
        )
        .is_err()
        {
            return true;
        }
        let mut val: u32 = 0;
        let mut len = size_of::<u32>() as u32;
        let ok = RegQueryValueExW(key, w!("AppsUseLightTheme"), None, None, Some(&mut val as *mut u32 as *mut u8), Some(&mut len)).is_ok();
        let _ = RegCloseKey(key);
        !ok || val == 0
    }
}

#[test]
fn expanded_player_leaves_room_on_the_right() {
    let rect = |left, right| PxRect { left, top: 1028, right, bottom: 1078 };
    let mut islands = [rect(1567, 1911), rect(9, 577), rect(673, 1247)];
    let slot = dock_gaps(&mut islands, rect(0, 1920), 1.0);
    assert_eq!(slot, DockSlot::Ready { left: rect(585, 665), right: Some(rect(1255, 1559)) });
    for hover in [0.0, 1.0] {
        let layout = crate::layout::Layout::fit(slot, hover).unwrap();
        assert_eq!(layout.window, rect(1255, 1559));
    }
}
