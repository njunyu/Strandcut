//! Split from main.rs (engineering batch A): ui_window domain.
use super::*;

/// True while Win32's modal move/size loop owns the GUI thread.
/// The 50ms playback tick checks this and stays out of the way so
/// dragging the borderless window never fights with decoding or
/// compositing for the same thread.
static NATIVE_MOVE_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn native_move_active() -> bool {
    NATIVE_MOVE_ACTIVE.load(Ordering::Relaxed)
}

/// Tint the native window caption to the app window
/// background (#191919, Theme.bg-window) so the title bar
/// and the in-app top bar read as one surface (Windows 11
/// DWM caption/text/border colors + immersive dark mode for
/// Windows 10). Returns true once applied (or on platforms
/// without a tintable caption). UNVERIFIED on real Windows
/// hardware in this batch; failure leaves the native caption
/// untouched and retries next tick only until first success.
#[cfg(windows)]
pub(crate) fn tint_window_caption(window: &MainWindow) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let adapter = window.window().window_handle();
    let Ok(handle) = adapter.window_handle() else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return true;
    };
    let hwnd = win32.hwnd.get() as *mut std::ffi::c_void;
    // COLORREF is 0x00BBGGRR (obsidian #0a0a0a).
    let caption: u32 = 0x000A_0A0A;
    let text: u32 = 0x00CC_CCCC;
    let dark: i32 = 1;
    // SAFETY: plain DWM attribute writes on our own window.
    unsafe {
        extern "system" {
            fn DwmSetWindowAttribute(
                hwnd: *mut std::ffi::c_void,
                attribute: u32,
                value: *const std::ffi::c_void,
                size: u32,
            ) -> i32;
        }
        let set = |attribute: u32, value: *const std::ffi::c_void, size: u32| {
            DwmSetWindowAttribute(hwnd, attribute, value, size)
        };
        set(20, &dark as *const i32 as *const std::ffi::c_void, 4);
        let result = set(35, &caption as *const u32 as *const std::ffi::c_void, 4);
        set(36, &text as *const u32 as *const std::ffi::c_void, 4);
        set(34, &caption as *const u32 as *const std::ffi::c_void, 4);
        result == 0
    }
}

#[cfg(windows)]
pub(crate) fn window_hwnd(window: &MainWindow) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let adapter = window.window().window_handle();
    let handle = adapter.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) fn drag_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn ReleaseCapture() -> i32;
                fn SendMessageW(
                    hwnd: *mut std::ffi::c_void,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                ) -> isize;
            }
            const WM_NCLBUTTONDOWN: u32 = 0x00A1;
            const HTCAPTION: usize = 2;
            NATIVE_MOVE_ACTIVE.store(true, Ordering::Relaxed);
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
            NATIVE_MOVE_ACTIVE.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn drag_window(_window: &MainWindow) {}

#[cfg(windows)]
pub(crate) fn resize_window(window: &MainWindow, edge: i32) {
    // Win32 HT* hit-test codes for native frameless edge/corner resize.
    let ht = match edge {
        0 => 10usize, // HTLEFT
        1 => 11usize, // HTRIGHT
        2 => 12usize, // HTTOP
        3 => 13usize, // HTTOPLEFT
        4 => 14usize, // HTTOPRIGHT
        5 => 15usize, // HTBOTTOM
        6 => 16usize, // HTBOTTOMLEFT
        7 => 17usize, // HTBOTTOMRIGHT
        _ => return,
    };
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn ReleaseCapture() -> i32;
                fn SendMessageW(
                    hwnd: *mut std::ffi::c_void,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                ) -> isize;
            }
            const WM_NCLBUTTONDOWN: u32 = 0x00A1;
            NATIVE_MOVE_ACTIVE.store(true, Ordering::Relaxed);
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, ht, 0);
            NATIVE_MOVE_ACTIVE.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn resize_window(_window: &MainWindow, _edge: i32) {}

#[cfg(windows)]
pub(crate) fn minimize_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd: i32) -> i32;
            }
            ShowWindow(hwnd, 6); // SW_MINIMIZE
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn minimize_window(window: &MainWindow) {
    window.window().set_minimized(true);
}

#[cfg(windows)]
pub(crate) fn toggle_maximize_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn IsZoomed(hwnd: *mut std::ffi::c_void) -> i32;
                fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd: i32) -> i32;
            }
            let cmd = if IsZoomed(hwnd) != 0 { 9 } else { 3 }; // SW_RESTORE / SW_MAXIMIZE
            ShowWindow(hwnd, cmd);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn toggle_maximize_window(window: &MainWindow) {
    let zoomed = window.window().is_maximized();
    window.window().set_maximized(!zoomed);
}

#[cfg(windows)]
pub(crate) fn close_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn PostMessageW(
                    hwnd: *mut std::ffi::c_void,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                ) -> i32;
            }
            PostMessageW(hwnd, 0x0010, 0, 0); // WM_CLOSE
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn close_window(window: &MainWindow) {
    let _ = window.hide();
}

#[cfg(not(windows))]
pub(crate) fn tint_window_caption(_window: &MainWindow) -> bool {
    true
}
