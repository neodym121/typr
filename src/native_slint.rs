//! Shared Windows software-renderer and Slint platform primitives used by
//! both the Quick Ask layered popup (`ask::native`) and the main window
//! (`main_window`).

use std::cell::Cell;
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};
use slint::platform::{Clipboard, Key, WindowEvent};
use slint::{LogicalPosition, SharedString, Window};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows_sys::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, MapVirtualKeyW, MAPVK_VSC_TO_VK_EX, VIRTUAL_KEY, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT,
    VK_LSHIFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RSHIFT, VK_SHIFT,
    VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    LoadCursorW, MsgWaitForMultipleObjects, SetCursor, IDC_ARROW, IDC_HAND, IDC_IBEAM, QS_ALLINPUT,
};

/// Frames while something animates.
pub const FRAME: Duration = Duration::from_micros(16_667);
/// One notch of the wheel scrolls this far (logical pixels), matching Slint backends.
pub const WHEEL_STEP: f32 = 60.0;

/// The mouse cursor Slint asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    Arrow,
    Hand,
    Text,
}

impl Pointer {
    pub fn apply(self) {
        let cursor = match self {
            Pointer::Arrow => IDC_ARROW,
            Pointer::Hand => IDC_HAND,
            Pointer::Text => IDC_IBEAM,
        };
        unsafe {
            SetCursor(LoadCursorW(std::ptr::null_mut(), cursor));
        }
    }
}

/// A pixel formatted for Windows GDI 32-bit DIBs: premultiplied BGRA.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Bgra {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl TargetPixel for Bgra {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let keep = (255 - color.alpha) as u16;
        let mix = |under: u8, over: u8| ((under as u16 * keep / 255) as u8).saturating_add(over);
        self.r = mix(self.r, color.red);
        self.g = mix(self.g, color.green);
        self.b = mix(self.b, color.blue);
        self.a = mix(self.a, color.alpha);
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self { b, g, r, a: 255 }
    }

    fn background() -> Self {
        Self::default()
    }
}

/// A top-down 32-bit GDI DIB section backed by CPU-writable `Bgra` pixels.
pub struct Surface {
    pub dc: HDC,
    pub bitmap: HBITMAP,
    pub previous: HGDIOBJ,
    pub bits: *mut Bgra,
    pub width: u32,
    pub height: u32,
}

impl Surface {
    pub fn new(width: u32, height: u32) -> Option<Surface> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            ReleaseDC(std::ptr::null_mut(), screen);
            if dc.is_null() {
                return None;
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width as i32;
            info.bmiHeader.biHeight = -(height as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = windows_sys::Win32::Graphics::Gdi::SelectObject(dc, bitmap);
            Some(Surface {
                dc,
                bitmap,
                previous,
                bits: bits as *mut Bgra,
                width,
                height,
            })
        }
    }

    pub fn pixels(&mut self) -> &mut [Bgra] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

const MODIFIERS: [(Key, VIRTUAL_KEY); 5] = [
    (Key::Shift, VK_LSHIFT),
    (Key::ShiftR, VK_RSHIFT),
    (Key::Control, VK_LCONTROL),
    (Key::ControlR, VK_RCONTROL),
    (Key::Alt, VK_MENU),
];

/// Tracks held modifiers and UTF-16 surrogate pairs for translating Win32 key
/// and character messages into Slint `WindowEvent`s.
#[derive(Default)]
pub struct KeyTracker {
    held: Cell<u8>,
    surrogate: Cell<u16>,
}

impl KeyTracker {
    pub const fn new() -> Self {
        Self {
            held: Cell::new(0),
            surrogate: Cell::new(0),
        }
    }

    pub fn key(&self, window: &Window, key: Key, down: bool, repeat: bool) {
        if let Some(index) = MODIFIERS.iter().position(|(modifier, _)| *modifier == key) {
            let bit = 1u8 << index;
            let held = self.held.get();
            if down == (held & bit != 0) {
                return;
            }
            self.held.set(held ^ bit);
        }
        let text = SharedString::from(key);
        window.dispatch_event(match (down, repeat) {
            (true, false) => WindowEvent::KeyPressed { text },
            (true, true) => WindowEvent::KeyPressRepeated { text },
            (false, _) => WindowEvent::KeyReleased { text },
        });
    }

    pub fn release_modifiers(&self, window: &Window, stale: bool) {
        for (index, (key, vk)) in MODIFIERS.into_iter().enumerate() {
            let down = unsafe { GetAsyncKeyState(vk as i32) } < 0;
            if self.held.get() & (1 << index) != 0 && !(stale && down) {
                self.key(window, key, false, false);
            }
        }
    }

    pub fn on_key(&self, window: &Window, vk: VIRTUAL_KEY, lparam: LPARAM, down: bool) {
        let repeat = down && lparam & (1 << 30) != 0;
        if let Some(key) = named_key(vk, lparam) {
            self.key(window, key, down, repeat);
            return;
        }
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let alt = unsafe { GetKeyState(VK_MENU as i32) } < 0;
        let letter =
            (b'A' as u16..=b'Z' as u16).contains(&vk) || (b'0' as u16..=b'9' as u16).contains(&vk);
        if ctrl && !alt && letter {
            let text = SharedString::from((vk as u8 as char).to_ascii_lowercase().to_string());
            window.dispatch_event(match (down, repeat) {
                (true, false) => WindowEvent::KeyPressed { text },
                (true, true) => WindowEvent::KeyPressRepeated { text },
                (false, _) => WindowEvent::KeyReleased { text },
            });
        }
    }

    pub fn on_char(&self, window: &Window, unit: u16) {
        let text = match unit {
            0xD800..=0xDBFF => {
                self.surrogate.set(unit);
                return;
            }
            0xDC00..=0xDFFF => String::from_utf16(&[self.surrogate.replace(0), unit]).ok(),
            _ => char::from_u32(unit as u32).map(String::from),
        };
        let Some(text) = text.filter(|text| !text.chars().any(char::is_control)) else {
            return;
        };
        let text = SharedString::from(text);
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    pub fn type_text(&self, window: &Window, text: &str) {
        self.release_modifiers(window, true);
        let text = SharedString::from(text);
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
}

pub fn named_key(vk: VIRTUAL_KEY, lparam: LPARAM) -> Option<Key> {
    let extended = lparam & (1 << 24) != 0;
    Some(match vk {
        VK_BACK => Key::Backspace,
        VK_TAB => Key::Tab,
        VK_RETURN => Key::Return,
        VK_ESCAPE => Key::Escape,
        VK_DELETE => Key::Delete,
        VK_INSERT => Key::Insert,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_LEFT => Key::LeftArrow,
        VK_RIGHT => Key::RightArrow,
        VK_UP => Key::UpArrow,
        VK_DOWN => Key::DownArrow,
        VK_SHIFT => {
            let scan = ((lparam >> 16) & 0xff) as u32;
            if unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) } == VK_RSHIFT as u32 {
                Key::ShiftR
            } else {
                Key::Shift
            }
        }
        VK_CONTROL if extended => Key::ControlR,
        VK_CONTROL => Key::Control,
        VK_MENU => Key::Alt,
        _ => return None,
    })
}

pub fn set_clipboard_text(text: &str, clipboard: Clipboard) {
    if clipboard != Clipboard::DefaultClipboard {
        return;
    }
    if let Err(e) = arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)) {
        log::warn!("Clipboard copy failed: {}", e);
    }
}

pub fn clipboard_text(clipboard: Clipboard) -> Option<String> {
    if clipboard != Clipboard::DefaultClipboard {
        return None;
    }
    arboard::Clipboard::new().and_then(|mut cb| cb.get_text()).ok()
}

/// Owns a Win32 high-resolution waitable timer and closes its handle on drop.
pub struct WaitableTimer(HANDLE);

impl WaitableTimer {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        Self(handle)
    }

    /// Sleeps until a Win32 message arrives or `wait` expires cleanly.
    pub fn wait_for(&self, wait: Option<Duration>) {
        let timer = self.0;
        unsafe {
            match wait {
                Some(wait) if wait.is_zero() => {}
                Some(wait) if !timer.is_null() => {
                    let due = -((wait.as_nanos() / 100).max(1) as i64);
                    SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0);
                    MsgWaitForMultipleObjects(1, &timer, 0, INFINITE, QS_ALLINPUT);
                }
                Some(wait) => {
                    MsgWaitForMultipleObjects(
                        0,
                        std::ptr::null(),
                        0,
                        wait.as_millis().max(1) as u32,
                        QS_ALLINPUT,
                    );
                }
                None => {
                    MsgWaitForMultipleObjects(0, std::ptr::null(), 0, INFINITE, QS_ALLINPUT);
                }
            }
        }
    }
}

impl Default for WaitableTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WaitableTimer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn low_word(value: isize) -> i32 {
    (value & 0xffff) as i16 as i32
}

pub fn high_word(value: isize) -> i32 {
    ((value >> 16) & 0xffff) as i16 as i32
}

pub fn logical_pos(x: i32, y: i32, scale: f32) -> LogicalPosition {
    LogicalPosition::new(x as f32 / scale, y as f32 / scale)
}
