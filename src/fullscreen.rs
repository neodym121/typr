//! Whether a window covers a whole screen. With Basics → Fullscreen apps on,
//! the hotkeys do nothing while one does: a game or a video player in the
//! foreground shouldn't start a dictation or open the quick ask window.
//!
//! A fullscreen window covers its monitor entirely, taskbar included, so a
//! maximized window doesn't count (it stops at the taskbar). The desktop and
//! its wallpaper, our own windows and the suspended UWP windows Windows keeps
//! hidden behind the desktop are not apps.

/// Whether any window of another program covers one of the monitors.
#[cfg(target_os = "windows")]
pub fn any_window_fullscreen() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow};

    #[derive(Default)]
    struct Search {
        found: bool,
    }

    unsafe extern "system" fn find_fullscreen(hwnd: HWND, lparam: LPARAM) -> i32 {
        let state = &mut *(lparam as *mut Search);
        if window_is_fullscreen(hwnd) {
            state.found = true;
            return 0; // stop enumerating
        }
        1
    }

    let mut search = Search::default();
    unsafe {
        // The window in front first: usually the one that matters
        if window_is_fullscreen(GetForegroundWindow()) {
            return true;
        }
        EnumWindows(Some(find_fullscreen), &mut search as *mut Search as LPARAM);
    }
    search.found
}

#[cfg(not(target_os = "windows"))]
pub fn any_window_fullscreen() -> bool {
    false
}

#[cfg(target_os = "windows")]
fn window_is_fullscreen(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        GWL_EXSTYLE, WS_EX_TOOLWINDOW,
    };

    if hwnd.is_null() {
        return false;
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return false;
        }
        // Our own windows (the main one, the quick ask card) never block
        let mut process = 0;
        GetWindowThreadProcessId(hwnd, &mut process);
        if process == GetCurrentProcessId() {
            return false;
        }
        // The desktop and the taskbar cover a monitor but are no app
        let mut class = [0u16; 64];
        let length = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..length]);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return false;
        }
        // A suspended UWP window is cloaked and only looks fullscreen
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        ) == 0
            && cloaked != 0
        {
            return false;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_TOOLWINDOW as u32 != 0 {
            return false;
        }
        let mut rect: RECT = zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return false;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return false;
        }
        covers(rect, info.rcMonitor)
    }
}

/// Whether a window's rectangle covers the monitor's entirely.
#[cfg(target_os = "windows")]
fn covers(window: windows_sys::Win32::Foundation::RECT, monitor: windows_sys::Win32::Foundation::RECT) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::RECT;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_window_covers_the_whole_monitor() {
        let monitor = rect(0, 0, 1920, 1080);
        assert!(covers(rect(0, 0, 1920, 1080), monitor));
        // Borderless windows may hang over the edges a little
        assert!(covers(rect(-1, -1, 1921, 1081), monitor));
    }

    #[test]
    fn a_maximized_window_stops_at_the_taskbar() {
        let monitor = rect(0, 0, 1920, 1080);
        assert!(!covers(rect(0, 0, 1920, 1040), monitor));
        assert!(!covers(rect(0, 24, 1920, 1080), monitor));
    }
}
