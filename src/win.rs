//! Settings window and optional sign-in launch. The Dock owns all lyric rendering.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, ShowWindow};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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

pub fn ensure_settings_visible(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !h.is_invalid() && !IsWindowVisible(h).as_bool() {
            let _ = ShowWindow(h, windows::Win32::UI::WindowsAndMessaging::SW_SHOW);
        }
    }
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
