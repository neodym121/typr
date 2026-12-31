//! Native Win32 frameless resizable main window rendered by Slint's software
//! renderer into a standard GDI bitmap (`BitBlt`), with no WebView or OpenGL.
//!
//! * Supports dark Windows 11 rounded corners + `#3d3d3a` border, multi-monitor
//!   Per-Monitor DPI v2 scaling (`WM_DPICHANGED`), `700x500` logical minimum size,
//!   edge resizing (`WM_NCHITTEST`), custom drag bar (`start_drag`), file drop
//!   (`WM_DROPFILES`), and raw key/mouse capture for hotkey recording.
//! * Closing the window destroys the HWND, HICONs, DIB surface, WaitableTimer,
//!   Slint context, and UI thread cleanly so Typr uses 0% UI CPU and minimal
//!   memory in the tray.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use i_slint_core::cursor::{MouseCursorHandling, MouseCursorInner};
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::items::BuiltInMouseCursor;
use i_slint_core::lengths::logical_point_from_api;
use i_slint_core::window::WindowAdapterInternal;
use slint::platform::software_renderer::{RepaintBufferType, SoftwareRenderer};
use slint::platform::{Clipboard, Platform, PointerEventButton, Renderer, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, LogicalSize, PhysicalSize, PlatformError, Window};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint,
    ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, VIRTUAL_KEY, VK_F4,
    TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetSystemMetrics, HICON, IsIconic, MINMAXINFO,
    MSG, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, SC_KEYMENU, SC_MAXIMIZE,
    SendMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage,
    UnregisterClassW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT,
    HTTOP, HTTOPLEFT, HTTOPRIGHT, PM_REMOVE, SIZE_MINIMIZED, SM_CXICON, SM_CXSMICON,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WM_ACTIVATE, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE, WM_NCCALCSIZE,
    WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCPAINT, WM_PAINT, WM_QUIT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_SYSCHAR, WM_SYSCOMMAND, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW, WS_CLIPCHILDREN, WS_MINIMIZEBOX,
    WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

use crate::native_slint::{
    self, clipboard_text, high_word, logical_pos, low_word, set_clipboard_text, KeyTracker,
    Pointer, Surface, WaitableTimer, FRAME, WHEEL_STEP,
};
use crate::tray;

const WM_MOUSELEAVE: u32 = 0x02A3;
pub const WM_WAKE: u32 = WM_APP + 1;

pub const DEFAULT_WIDTH: f32 = 900.0;
pub const DEFAULT_HEIGHT: f32 = 600.0;
pub const MIN_WIDTH: f32 = 700.0;
pub const MIN_HEIGHT: f32 = 500.0;
const RESIZE_EDGE_DP: f32 = 6.0;
const DWM_BORDER_COLOR: u32 = 0x002e_3031; // #31302e (--surface-raised)
const WINDOW_CLASS: &str = "TyprMainWindow";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureInput {
    Key {
        vk: u16,
        scan: u16,
        extended: bool,
        pressed: bool,
    },
    Mouse {
        button: CaptureMouseButton,
        pressed: bool,
    },
}

pub type CaptureHook = Box<dyn FnMut(CaptureInput) -> bool>;
pub type KeyHook = Box<dyn Fn(u16) -> bool>;
pub type DropHook = Box<dyn FnMut(PathBuf)>;

pub struct NativeMainWindow {
    window: Window,
    renderer: SoftwareRenderer,
    hwnd: Cell<HWND>,
    size: Cell<PhysicalSize>,
    scale: Cell<f32>,
    needs_redraw: Cell<bool>,
    surface: RefCell<Option<Surface>>,
    pointer: Cell<Pointer>,
    tracking: Cell<bool>,
    lbutton_down: Cell<bool>,
    drag_pending: Cell<bool>,
    last_cursor: Cell<LogicalPosition>,
    opening: Cell<bool>,
    shown: Cell<bool>,
    activation: Cell<Option<bool>>,
    keys: KeyTracker,
    capture_hook: RefCell<Option<CaptureHook>>,
    capture_gen: Cell<u64>,
    key_hook: RefCell<Option<KeyHook>>,
    drop_hook: RefCell<Option<DropHook>>,
    drop_gen: Cell<u64>,
}

thread_local! {
    static CURRENT: RefCell<Option<Rc<NativeMainWindow>>> = const { RefCell::new(None) };
    static CLASS_ICONS: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

pub fn current() -> Option<Rc<NativeMainWindow>> {
    CURRENT.with(|current| current.borrow().clone())
}

impl NativeMainWindow {
    fn new() -> Rc<Self> {
        Rc::new_cyclic(|weak: &std::rc::Weak<Self>| Self {
            window: Window::new(weak.clone() as std::rc::Weak<dyn WindowAdapter>),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer),
            hwnd: Cell::new(std::ptr::null_mut()),
            size: Cell::new(PhysicalSize::new(1, 1)),
            scale: Cell::new(1.0),
            needs_redraw: Cell::new(true),
            surface: RefCell::new(None),
            pointer: Cell::new(Pointer::Arrow),
            tracking: Cell::new(false),
            lbutton_down: Cell::new(false),
            drag_pending: Cell::new(false),
            last_cursor: Cell::new(LogicalPosition::default()),
            opening: Cell::new(false),
            shown: Cell::new(false),
            activation: Cell::new(None),
            keys: KeyTracker::new(),
            capture_hook: RefCell::new(None),
            capture_gen: Cell::new(0),
            key_hook: RefCell::new(None),
            drop_hook: RefCell::new(None),
            drop_gen: Cell::new(0),
        })
    }

    pub fn open(&self) -> Result<(), String> {
        let work = cursor_work_area();
        self.opening.set(true);
        let hwnd = match unsafe { create_hwnd(work) } {
            Ok(hwnd) => hwnd,
            Err(e) => {
                self.opening.set(false);
                return Err(e);
            }
        };
        self.hwnd.set(hwnd);

        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        self.scale.set(scale);
        // Tell Slint the monitor scale factor BEFORE sizing the HWND or Surface
        // so initial layout and caches match the real DPI cleanly.
        self.window
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });

        let work_w = (work.right - work.left).max(1) as u32;
        let work_h = (work.bottom - work.top).max(1) as u32;
        let width = ((DEFAULT_WIDTH * scale).round() as u32).min(work_w);
        let height = ((DEFAULT_HEIGHT * scale).round() as u32).min(work_h);
        let x = work.left + ((work_w - width) / 2) as i32;
        let y = work.top + ((work_h - height) / 2) as i32;

        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                width as i32,
                height as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            apply_dwm_style(hwnd);
            DragAcceptFiles(hwnd, 1);
        }
        self.opening.set(false);

        self.resize_surface(width, height);
        self.needs_redraw.set(true);
        Ok(())
    }

    pub fn hwnd_raw(&self) -> Option<isize> {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            None
        } else {
            Some(hwnd as isize)
        }
    }

    pub fn show_and_focus(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        if !self.shown.replace(true) {
            self.render();
        }
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            SetForegroundWindow(hwnd);
            BringWindowToTop(hwnd);
            SetFocus(hwnd);
        }
    }

    /// Defers native Win32 caption dragging until the current `PointerPressed`
    /// dispatch returns cleanly so Slint's internal `TouchArea` state never locks up.
    pub fn start_drag(&self) {
        if !self.hwnd.get().is_null() && self.lbutton_down.get() {
            self.drag_pending.set(true);
        }
    }

    fn execute_pending_drag(&self, hwnd: HWND, pos: LogicalPosition) {
        if !self.drag_pending.replace(false) {
            return;
        }
        self.lbutton_down.set(false);
        self.window.dispatch_event(WindowEvent::PointerReleased {
            position: pos,
            button: PointerEventButton::Left,
        });
        self.window.dispatch_event(WindowEvent::PointerExited);
        unsafe {
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
        }
    }

    pub fn minimize(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            unsafe {
                ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }

    pub fn close(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn close_immediately(&self) {
        self.destroy();
    }

    pub fn set_capture_hook(&self, hook: Option<CaptureHook>) {
        self.capture_gen.set(self.capture_gen.get().wrapping_add(1));
        *self.capture_hook.borrow_mut() = hook;
    }

    pub fn set_key_hook(&self, hook: Option<KeyHook>) {
        *self.key_hook.borrow_mut() = hook;
    }

    pub fn set_drop_hook(&self, hook: Option<DropHook>) {
        self.drop_gen.set(self.drop_gen.get().wrapping_add(1));
        *self.drop_hook.borrow_mut() = hook;
    }

    pub fn render(&self) -> bool {
        if !self.needs_redraw.replace(false) {
            return false;
        }
        let dirty = {
            let mut surface = self.surface.borrow_mut();
            let Some(surface) = surface.as_mut() else {
                return false;
            };
            let width = surface.width as usize;
            let region = self.renderer.render(surface.pixels(), width);
            let origin = region.bounding_box_origin();
            let size = region.bounding_box_size();
            (size.width > 0 && size.height > 0).then(|| RECT {
                left: origin.x,
                top: origin.y,
                right: origin.x + size.width as i32,
                bottom: origin.y + size.height as i32,
            })
        };
        if let Some(dirty) = dirty {
            let hwnd = self.hwnd.get();
            if !hwnd.is_null() && self.shown.get() {
                unsafe {
                    InvalidateRect(hwnd, &dirty, 0);
                }
            }
        }
        true
    }

    pub fn render_sync_paint(&self) {
        self.needs_redraw.set(true);
        self.render();
    }

    fn reset_renderer_cache(&self) {
        // Switching buffer modes clears `partial_rendering_state` so a newly
        // allocated DIB surface or new DPI scale always paints 100% of pixels.
        self.renderer
            .set_repaint_buffer_type(RepaintBufferType::NewBuffer);
        self.renderer
            .set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
    }

    fn resize_surface(&self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        self.size.set(PhysicalSize::new(width, height));
        let scale = self.scale.get();
        self.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(width as f32 / scale, height as f32 / scale),
        });
        let matches = self
            .surface
            .borrow()
            .as_ref()
            .is_some_and(|s| s.width == width && s.height == height);
        if !matches {
            *self.surface.borrow_mut() = Surface::new(width, height);
            self.reset_renderer_cache();
        }
        self.needs_redraw.set(true);
    }

    fn blit_rect(&self, hdc: windows_sys::Win32::Graphics::Gdi::HDC, paint_rc: &RECT) {
        let surface = self.surface.borrow();
        let Some(surface) = surface.as_ref() else {
            return;
        };
        let left = paint_rc.left.max(0);
        let top = paint_rc.top.max(0);
        let right = paint_rc.right.min(surface.width as i32);
        let bottom = paint_rc.bottom.min(surface.height as i32);
        if right <= left || bottom <= top {
            return;
        }
        unsafe {
            BitBlt(
                hdc,
                left,
                top,
                right - left,
                bottom - top,
                surface.dc,
                left,
                top,
                SRCCOPY,
            );
        }
    }

    fn destroy(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            // Keep `self.hwnd` intact while DestroyWindow runs so WM_DESTROY
            // sees it and posts WM_QUIT cleanly; WM_DESTROY clears `self.hwnd`.
            unsafe {
                DestroyWindow(hwnd);
            }
        }
        self.hwnd.set(std::ptr::null_mut());
        self.surface.borrow_mut().take();
        self.capture_hook.borrow_mut().take();
        self.key_hook.borrow_mut().take();
        self.drop_hook.borrow_mut().take();
        self.shown.set(false);
        CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            if current.as_ref().is_some_and(|w| std::ptr::eq(Rc::as_ptr(w), self)) {
                current.take();
            }
        });
    }

    fn settle_activation(&self) {
        let Some(active) = self.activation.take() else {
            return;
        };
        if !active {
            self.keys.release_modifiers(&self.window, false);
        }
        self.window
            .dispatch_event(WindowEvent::WindowActiveChanged(active));
    }

    fn try_capture(&self, input: CaptureInput) -> bool {
        let Some(mut cb) = self.capture_hook.borrow_mut().take() else {
            return false;
        };
        let gen = self.capture_gen.get();
        let consumed = cb(input);
        if self.capture_gen.get() == gen && !self.hwnd.get().is_null() {
            *self.capture_hook.borrow_mut() = Some(cb);
        }
        consumed
    }

    fn fire_drop(&self, path: PathBuf) {
        let Some(mut cb) = self.drop_hook.borrow_mut().take() else {
            return;
        };
        let gen = self.drop_gen.get();
        cb(path);
        if self.drop_gen.get() == gen && !self.hwnd.get().is_null() {
            *self.drop_hook.borrow_mut() = Some(cb);
        }
    }

    /// Reads the rendered client surface as top-down straight RGBA bytes (for tests).
    pub fn snapshot_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let mut surface = self.surface.borrow_mut();
        let surface = surface.as_mut()?;
        let (w, h) = (surface.width, surface.height);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for p in surface.pixels().iter() {
            let unprem = |c: u8| {
                if p.a == 0 {
                    0
                } else {
                    (c as u16 * 255 / p.a as u16).min(255) as u8
                }
            };
            out.extend_from_slice(&[unprem(p.r), unprem(p.g), unprem(p.b), p.a]);
        }
        Some((w, h, out))
    }
}

impl WindowAdapter for NativeMainWindow {
    fn window(&self) -> &Window {
        &self.window
    }

    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
    }

    fn internal(&self, _: i_slint_core::InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

impl WindowAdapterInternal for NativeMainWindow {
    fn set_mouse_cursor(&self, cursor: MouseCursorInner) -> MouseCursorHandling {
        let pointer = match cursor {
            MouseCursorInner::BuiltIn(BuiltInMouseCursor::Pointer) => Pointer::Hand,
            MouseCursorInner::BuiltIn(BuiltInMouseCursor::Text) => Pointer::Text,
            _ => Pointer::Arrow,
        };
        if self.pointer.replace(pointer) != pointer && self.tracking.get() {
            pointer.apply();
        }
        MouseCursorHandling::Platform
    }
}

struct MainPlatform;

impl Platform for MainPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = NativeMainWindow::new();
        CURRENT.with(|current| *current.borrow_mut() = Some(window.clone()));
        Ok(window)
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        set_clipboard_text(text, clipboard);
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        clipboard_text(clipboard)
    }
}

pub fn install() -> Result<(), String> {
    slint::platform::set_platform(Box::new(MainPlatform))
        .map_err(|e| format!("Slint's main window platform couldn't be set: {}", e))
}

fn cursor_work_area() -> RECT {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 800,
            }
        }
    }
}

unsafe fn apply_dwm_style(hwnd: HWND) {
    let dark: i32 = 1;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
        &dark as *const i32 as *const _,
        4,
    );
    let corner = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE as u32,
        &corner as *const _ as *const _,
        4,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR as u32,
        &DWM_BORDER_COLOR as *const u32 as *const _,
        4,
    );
}

unsafe fn destroy_class_icons() {
    let (big, small) = CLASS_ICONS.with(|c| c.replace((0, 0)));
    if big != 0 {
        DestroyIcon(big as HICON);
    }
    if small != 0 {
        DestroyIcon(small as HICON);
    }
}

unsafe fn create_hwnd(work: RECT) -> Result<HWND, String> {
    let instance = GetModuleHandleW(std::ptr::null());
    let class_name = native_slint::wide(WINDOW_CLASS);

    let big_px = GetSystemMetrics(SM_CXICON).max(32) as u32;
    let small_px = GetSystemMetrics(SM_CXSMICON).max(16) as u32;
    let hicon = tray::load_app_icon(big_px);
    let hicon_sm = tray::load_app_icon(small_px);

    let mut class: WNDCLASSEXW = std::mem::zeroed();
    class.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    class.lpfnWndProc = Some(window_proc);
    class.hInstance = instance;
    class.hIcon = hicon;
    class.hIconSm = hicon_sm;
    class.lpszClassName = class_name.as_ptr();
    if RegisterClassExW(&class) == 0 {
        if !hicon.is_null() {
            DestroyIcon(hicon);
        }
        if !hicon_sm.is_null() {
            DestroyIcon(hicon_sm);
        }
        let err = windows_sys::Win32::Foundation::GetLastError();
        if err != windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("Failed to register main window class (error {})", err));
        }
    } else {
        destroy_class_icons();
        CLASS_ICONS.with(|c| c.set((hicon as isize, hicon_sm as isize)));
    }

    let hwnd = CreateWindowExW(
        0,
        class_name.as_ptr(),
        native_slint::wide("Typr").as_ptr(),
        WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN,
        work.left,
        work.top,
        DEFAULT_WIDTH as i32,
        DEFAULT_HEIGHT as i32,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        instance,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        let _ = UnregisterClassW(class_name.as_ptr(), instance);
        destroy_class_icons();
        return Err("Failed to create main window".to_string());
    }
    Ok(hwnd)
}

pub(crate) fn hit_test_edge(x: i32, y: i32, width: i32, height: i32, border: i32) -> u32 {
    let left = x < border;
    let right = x >= width - border;
    let top = y < border;
    let bottom = y >= height - border;
    match (left, top, right, bottom) {
        (true, true, _, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, _, true, true) => HTBOTTOMRIGHT,
        (true, _, _, _) => HTLEFT,
        (_, _, true, _) => HTRIGHT,
        (_, true, _, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => HTCLIENT,
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(window) = current().filter(|w| w.hwnd.get() == hwnd) else {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    };
    match message {
        WM_NCCALCSIZE if wparam != 0 => 0,
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: low_word(lparam),
                y: high_word(lparam),
            };
            ScreenToClient(hwnd, &mut pt);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let border = (RESIZE_EDGE_DP * window.scale.get()).round().max(4.0) as i32;
            hit_test_edge(pt.x, pt.y, rc.right, rc.bottom, border) as LRESULT
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam as *mut MINMAXINFO);
            let scale = window.scale.get();
            mmi.ptMinTrackSize.x = (MIN_WIDTH * scale).round() as i32;
            mmi.ptMinTrackSize.y = (MIN_HEIGHT * scale).round() as i32;
            0
        }
        WM_NCLBUTTONDBLCLK if wparam as u32 == HTCAPTION => 0,
        WM_SYSCOMMAND => {
            let cmd = (wparam & 0xFFF0) as u32;
            if cmd == SC_MAXIMIZE || (cmd == SC_KEYMENU && lparam == 0) {
                return 0;
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as f32;
            let scale = if new_dpi <= 0.0 { 1.0 } else { new_dpi / 96.0 };
            window.scale.set(scale);
            window
                .window
                .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
            window.reset_renderer_cache();
            let rect = &*(lparam as *const RECT);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            0
        }
        WM_SIZE => {
            if !window.opening.get() && wparam != SIZE_MINIMIZED as usize {
                let w = low_word(lparam).max(1) as u32;
                let h = high_word(lparam).max(1) as u32;
                window.resize_surface(w, h);
                window.render_sync_paint();
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            window.blit_rect(hdc, &ps.rcPaint);
            EndPaint(hwnd, &ps);
            0
        }
        WM_ACTIVATE => {
            window.activation.set(Some((wparam & 0xffff) as u32 != 0));
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_NCACTIVATE => 1,
        WM_NCPAINT => 0,
        WM_CAPTURECHANGED => {
            if window.lbutton_down.replace(false) {
                window.window.dispatch_event(WindowEvent::PointerReleased {
                    position: window.last_cursor.get(),
                    button: PointerEventButton::Left,
                });
                window.window.dispatch_event(WindowEvent::PointerExited);
            }
            0
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let vk = wparam as VIRTUAL_KEY;
            let pressed = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            if message == WM_SYSKEYDOWN && vk == VK_F4 {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            let scan = ((lparam >> 16) & 0xff) as u16;
            let extended = (lparam & (1 << 24)) != 0;
            if window.try_capture(CaptureInput::Key {
                vk,
                scan,
                extended,
                pressed,
            }) {
                return 0;
            }
            if pressed {
                let consumed = window
                    .key_hook
                    .borrow()
                    .as_ref()
                    .is_some_and(|hook| hook(vk as u16));
                if consumed {
                    return 0;
                }
            }
            window.keys.on_key(&window.window, vk, lparam, pressed);
            0
        }
        WM_CHAR => {
            if window.capture_hook.borrow().is_none() {
                window.keys.on_char(&window.window, wparam as u16);
            }
            0
        }
        WM_SYSCHAR => 0,
        WM_MOUSEMOVE => {
            if !window.tracking.replace(true) {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
            }
            let position = logical_pos(low_word(lparam), high_word(lparam), window.scale.get());
            window.last_cursor.set(position);
            window
                .window
                .dispatch_event(WindowEvent::PointerMoved { position });
            0
        }
        WM_MOUSELEAVE => {
            window.tracking.set(false);
            window.window.dispatch_event(WindowEvent::PointerExited);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let down = message == WM_LBUTTONDOWN;
            if window.try_capture(CaptureInput::Mouse {
                button: CaptureMouseButton::Left,
                pressed: down,
            }) {
                return 0;
            }
            let position = logical_pos(low_word(lparam), high_word(lparam), window.scale.get());
            window.last_cursor.set(position);
            if down {
                window.lbutton_down.set(true);
                SetFocus(hwnd);
                SetCapture(hwnd);
            } else {
                window.lbutton_down.set(false);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
            let button = PointerEventButton::Left;
            window.window.dispatch_event(if down {
                WindowEvent::PointerPressed { position, button }
            } else {
                WindowEvent::PointerReleased { position, button }
            });
            if down {
                window.execute_pending_drag(hwnd, position);
            }
            0
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            let down = message == WM_RBUTTONDOWN;
            if window.try_capture(CaptureInput::Mouse {
                button: CaptureMouseButton::Right,
                pressed: down,
            }) {
                return 0;
            }
            let position = logical_pos(low_word(lparam), high_word(lparam), window.scale.get());
            let button = PointerEventButton::Right;
            window.window.dispatch_event(if down {
                WindowEvent::PointerPressed { position, button }
            } else {
                WindowEvent::PointerReleased { position, button }
            });
            0
        }
        WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let down = message == WM_MBUTTONDOWN;
            if window.try_capture(CaptureInput::Mouse {
                button: CaptureMouseButton::Middle,
                pressed: down,
            }) {
                return 0;
            }
            let position = logical_pos(low_word(lparam), high_word(lparam), window.scale.get());
            let button = PointerEventButton::Middle;
            window.window.dispatch_event(if down {
                WindowEvent::PointerPressed { position, button }
            } else {
                WindowEvent::PointerReleased { position, button }
            });
            0
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let xbutton = ((wparam >> 16) & 0xFFFF) as u16;
            let btn = match xbutton {
                1 => Some(CaptureMouseButton::Back),
                2 => Some(CaptureMouseButton::Forward),
                _ => None,
            };
            if let Some(button) = btn {
                let down = message == WM_XBUTTONDOWN;
                if window.try_capture(CaptureInput::Mouse {
                    button,
                    pressed: down,
                }) {
                    return 1;
                }
            }
            1
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let mut point = POINT {
                x: low_word(lparam),
                y: high_word(lparam),
            };
            ScreenToClient(hwnd, &mut point);
            let notches = high_word(wparam as isize) as f32 / 120.0;
            let (delta_x, delta_y) = if message == WM_MOUSEWHEEL {
                (0.0, notches * WHEEL_STEP)
            } else {
                (-notches * WHEEL_STEP, 0.0)
            };
            // Use the internal wheel event with phase `Moved` so Slint's
            // Flickable runs its smooth wheel animation; the public
            // PointerScrolled event is treated as `Cancelled` (instant jump).
            let position = logical_pos(point.x, point.y, window.scale.get());
            window
                .window
                .dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
                    position: logical_point_from_api(position),
                    delta_x,
                    delta_y,
                    phase: TouchPhase::Moved,
                }));
            0
        }
        WM_DROPFILES => {
            let hdrop = wparam as HDROP;
            let len = DragQueryFileW(hdrop, 0, std::ptr::null_mut(), 0);
            if len > 0 {
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), buf.len() as u32);
                if copied > 0 {
                    let path = PathBuf::from(String::from_utf16_lossy(&buf[..copied as usize]));
                    window.fire_drop(path);
                }
            }
            DragFinish(hdrop);
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            window.pointer.get().apply();
            1
        }
        WM_CLOSE => {
            window.window.dispatch_event(WindowEvent::CloseRequested);
            window.destroy();
            0
        }
        WM_DESTROY => {
            window.hwnd.set(std::ptr::null_mut());
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// Runs the native main window loop until closed (`WM_QUIT`) or channel disconnect.
pub fn run<C>(commands: Receiver<C>, mut handle: impl FnMut(C)) {
    let timer = WaitableTimer::new();
    let mut last_frame = Instant::now();
    loop {
        unsafe {
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if message.message == WM_QUIT {
                    return;
                }
                if message.hwnd.is_null() {
                    continue; // WM_WAKE
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        loop {
            match commands.try_recv() {
                Ok(cmd) => handle(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        let window = current();
        if let Some(window) = &window {
            window.settle_activation();
        }
        slint::platform::update_timers_and_animations();
        if let Some(window) = &window {
            if window.render() {
                last_frame = Instant::now();
            }
        }

        let animating = window
            .as_ref()
            .is_some_and(|w| w.shown.get() && w.window.has_active_animations());
        let frame = animating.then(|| FRAME.saturating_sub(last_frame.elapsed()));
        let wait = match (frame, slint::platform::duration_until_next_timer_update()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        timer.wait_for(wait);
    }
}

/// Unregisters the main window class and destroys its icons cleanly.
pub fn cleanup_class() {
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        UnregisterClassW(native_slint::wide(WINDOW_CLASS).as_ptr(), instance);
        destroy_class_icons();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_detects_all_edges_and_client() {
        assert_eq!(hit_test_edge(0, 0, 900, 600, 6), HTTOPLEFT);
        assert_eq!(hit_test_edge(898, 2, 900, 600, 6), HTTOPRIGHT);
        assert_eq!(hit_test_edge(2, 598, 900, 600, 6), HTBOTTOMLEFT);
        assert_eq!(hit_test_edge(899, 599, 900, 600, 6), HTBOTTOMRIGHT);
        assert_eq!(hit_test_edge(2, 300, 900, 600, 6), HTLEFT);
        assert_eq!(hit_test_edge(896, 300, 900, 600, 6), HTRIGHT);
        assert_eq!(hit_test_edge(450, 2, 900, 600, 6), HTTOP);
        assert_eq!(hit_test_edge(450, 596, 900, 600, 6), HTBOTTOM);
        assert_eq!(hit_test_edge(450, 300, 900, 600, 6), HTCLIENT);
    }
}
