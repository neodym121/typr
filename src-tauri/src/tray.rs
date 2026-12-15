//! Native Win32 system tray icon and popup menu.
//!
//! Replaces `tauri::tray::TrayIconBuilder` and `tauri::menu::*`. Runs on a
//! dedicated hidden top-level tool window thread so `TaskbarCreated` broadcasts
//! restore the tray icon if Explorer restarts, and dispatches chosen actions to
//! a worker thread without blocking the Win32 message loop.

use crate::settings::Engine;

/// An action triggered from the system tray icon or its context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    PasteLast,
    SwitchEngine(Engine),
    ToggleHotkey,
    OpenUpdate,
    Exit,
}

static ICON_BYTES: &[u8] = include_bytes!("../icons/icon.ico");

/// Selects the icon directory entry inside a `.ico` file whose pixel size best
/// matches `target_px` (preferring the smallest entry >= `target_px`, else the
/// largest available entry) and returns `(pixel_size, frame_bytes)`.
pub fn select_ico_frame(ico: &[u8], target_px: u32) -> Option<(u32, &[u8])> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let kind = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || kind != 1 || count == 0 || ico.len() < 6 + count * 16 {
        return None;
    }

    let mut best_ge: Option<(u32, &[u8])> = None;
    let mut largest: Option<(u32, &[u8])> = None;

    for i in 0..count {
        let entry = &ico[6 + i * 16..6 + (i + 1) * 16];
        let w = match entry[0] {
            0 => 256u32,
            n => n as u32,
        };
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset.checked_add(bytes_in_res)?;
        let slice = ico.get(offset..end)?;

        if w >= target_px && best_ge.map_or(true, |(cur, _)| w < cur) {
            best_ge = Some((w, slice));
        }
        if largest.map_or(true, |(cur, _)| w > cur) {
            largest = Some((w, slice));
        }
    }

    best_ge.or(largest)
}

#[cfg(target_os = "windows")]
mod imp {
    use std::cell::RefCell;
    use std::ptr;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread::JoinHandle;

    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CheckMenuRadioItem, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, GetSystemMetrics, HICON, HMENU, InsertMenuItemW, LR_DEFAULTCOLOR,
        MENUITEMINFOW, MF_BYCOMMAND, MFS_CHECKED, MFS_DISABLED, MFS_ENABLED, MFS_UNCHECKED,
        MFT_SEPARATOR, MFT_STRING, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU,
        MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, UnregisterClassW,
        WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    };

    use super::{select_ico_frame, TrayAction, ICON_BYTES};
    use crate::app::AppHandle as CoreApp;
    use crate::i18n;
    use crate::settings::Engine;
    use crate::updates::UpdateInfo;

    const WM_TRAY_ICON: u32 = WM_APP + 1;
    const TRAY_UID: u32 = 1;

    const CMD_OPEN: u32 = 1001;
    const CMD_PASTE_LAST: u32 = 1002;
    const CMD_TOGGLE_HOTKEY: u32 = 1003;
    const CMD_UPDATE: u32 = 1004;
    const CMD_EXIT: u32 = 1005;
    const CMD_ENGINE_BASE: u32 = 2000;

    #[derive(Clone, Debug)]
    struct TraySnapshot {
        language: String,
        engine: Engine,
        hotkey_enabled: bool,
        has_last_dictation: bool,
        update: Option<UpdateInfo>,
    }

    impl TraySnapshot {
        fn from_core(core: &CoreApp) -> Self {
            let settings = core.settings();
            Self {
                language: i18n::resolve(&settings.language).to_string(),
                engine: settings.engine,
                hotkey_enabled: core.is_hotkey_enabled(),
                has_last_dictation: core.last_dictation().is_some(),
                update: core.update_info(),
            }
        }
    }

    struct TrayInner {
        snapshot: Arc<Mutex<TraySnapshot>>,
        hwnd: AtomicIsize,
        thread: Mutex<Option<JoinHandle<()>>>,
    }

    fn shutdown_inner(hwnd: &AtomicIsize, thread: &Mutex<Option<JoinHandle<()>>>) {
        let raw = hwnd.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_CLOSE, 0, 0);
            }
        }
        if let Some(thread) = thread.lock().unwrap_or_else(|p| p.into_inner()).take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }

    impl Drop for TrayInner {
        fn drop(&mut self) {
            shutdown_inner(&self.hwnd, &self.thread);
        }
    }

    /// Handle to the native tray icon. Dropping the last clone removes the icon.
    #[derive(Clone)]
    pub struct TrayHandle {
        inner: Arc<TrayInner>,
    }

    impl TrayHandle {
        /// Updates the snapshot reflected the next time the tray menu opens.
        pub fn refresh(&self, core: &CoreApp) {
            let next = TraySnapshot::from_core(core);
            *self.inner.snapshot.lock().unwrap_or_else(|p| p.into_inner()) = next;
        }

        /// Removes the tray icon and stops the tray thread immediately before exit.
        pub fn shutdown(&self) {
            shutdown_inner(&self.inner.hwnd, &self.inner.thread);
        }
    }

    struct WindowContext {
        snapshot: Arc<Mutex<TraySnapshot>>,
        actions: mpsc::Sender<TrayAction>,
        taskbar_created_msg: u32,
        nid: NOTIFYICONDATAW,
        added: bool,
        menu_open: bool,
    }

    thread_local! {
        static CTX: RefCell<Option<WindowContext>> = const { RefCell::new(None) };
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn insert_item(
        menu: HMENU,
        pos: u32,
        id: u32,
        text: &str,
        enabled: bool,
        checked: bool,
    ) {
        let mut label = wide(text);
        let state = (if enabled { MFS_ENABLED } else { MFS_DISABLED })
            | (if checked { MFS_CHECKED } else { MFS_UNCHECKED });
        let item = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_ID | MIIM_FTYPE | MIIM_STATE | MIIM_STRING,
            fType: MFT_STRING,
            fState: state,
            wID: id,
            hSubMenu: ptr::null_mut(),
            hbmpChecked: ptr::null_mut(),
            hbmpUnchecked: ptr::null_mut(),
            dwItemData: 0,
            dwTypeData: label.as_mut_ptr(),
            cch: 0,
            hbmpItem: ptr::null_mut(),
        };
        InsertMenuItemW(menu, pos, 1, &item);
    }

    unsafe fn insert_submenu(menu: HMENU, pos: u32, submenu: HMENU, text: &str) {
        let mut label = wide(text);
        let item = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_SUBMENU | MIIM_FTYPE | MIIM_STRING | MIIM_STATE,
            fType: MFT_STRING,
            fState: MFS_ENABLED,
            wID: 0,
            hSubMenu: submenu,
            hbmpChecked: ptr::null_mut(),
            hbmpUnchecked: ptr::null_mut(),
            dwItemData: 0,
            dwTypeData: label.as_mut_ptr(),
            cch: 0,
            hbmpItem: ptr::null_mut(),
        };
        InsertMenuItemW(menu, pos, 1, &item);
    }

    unsafe fn insert_separator(menu: HMENU, pos: u32) {
        let item = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE,
            fType: MFT_SEPARATOR,
            ..Default::default()
        };
        InsertMenuItemW(menu, pos, 1, &item);
    }

    fn show_context_menu(hwnd: HWND, snapshot: &TraySnapshot, actions: &mpsc::Sender<TrayAction>) {
        unsafe {
            let popup = CreatePopupMenu();
            if popup.is_null() {
                return;
            }
            let engine_sub = CreatePopupMenu();
            if engine_sub.is_null() {
                DestroyMenu(popup);
                return;
            }

            let lang = snapshot.language.as_str();
            let mut pos = 0u32;

            if let Some(update) = &snapshot.update {
                insert_item(
                    popup,
                    pos,
                    CMD_UPDATE,
                    &i18n::tray_update(lang, &update.version),
                    true,
                    false,
                );
                pos += 1;
            }

            insert_item(popup, pos, CMD_OPEN, i18n::tray_open(lang), true, false);
            pos += 1;

            insert_item(
                popup,
                pos,
                CMD_PASTE_LAST,
                i18n::tray_paste_last(lang),
                snapshot.has_last_dictation,
                false,
            );
            pos += 1;

            let mut selected_idx = 0usize;
            for (idx, &engine) in Engine::ALL.iter().enumerate() {
                if engine == snapshot.engine {
                    selected_idx = idx;
                }
                insert_item(
                    engine_sub,
                    idx as u32,
                    CMD_ENGINE_BASE + idx as u32,
                    i18n::engine_label(lang, engine),
                    true,
                    engine == snapshot.engine,
                );
            }
            CheckMenuRadioItem(
                engine_sub,
                CMD_ENGINE_BASE,
                CMD_ENGINE_BASE + Engine::ALL.len() as u32 - 1,
                CMD_ENGINE_BASE + selected_idx as u32,
                MF_BYCOMMAND,
            );
            insert_submenu(popup, pos, engine_sub, i18n::tray_engine(lang));
            pos += 1;

            insert_separator(popup, pos);
            pos += 1;

            insert_item(
                popup,
                pos,
                CMD_TOGGLE_HOTKEY,
                i18n::tray_hotkey(lang, snapshot.hotkey_enabled),
                true,
                snapshot.hotkey_enabled,
            );
            pos += 1;

            insert_separator(popup, pos);
            pos += 1;

            insert_item(popup, pos, CMD_EXIT, i18n::tray_exit(lang), true, false);

            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            // Move the hidden window to the cursor's monitor so TrackPopupMenuEx
            // inherits that monitor's DPI under Per-Monitor DPI Awareness v2.
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                pt.x,
                pt.y,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
            );
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(
                popup,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                pt.x,
                pt.y,
                hwnd,
                ptr::null(),
            ) as u32;
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(popup);

            if cmd == 0 {
                return;
            }
            if cmd >= CMD_ENGINE_BASE {
                let idx = (cmd - CMD_ENGINE_BASE) as usize;
                if let Some(&engine) = Engine::ALL.get(idx) {
                    let _ = actions.send(TrayAction::SwitchEngine(engine));
                }
                return;
            }
            let action = match cmd {
                CMD_OPEN => Some(TrayAction::Open),
                CMD_PASTE_LAST => Some(TrayAction::PasteLast),
                CMD_TOGGLE_HOTKEY => Some(TrayAction::ToggleHotkey),
                CMD_UPDATE => Some(TrayAction::OpenUpdate),
                CMD_EXIT => Some(TrayAction::Exit),
                _ => None,
            };
            if let Some(action) = action {
                let _ = actions.send(action);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY_ICON {
            let mouse_msg = lparam as u32;
            match mouse_msg {
                WM_LBUTTONUP => {
                    CTX.with(|cell| {
                        if let Some(ctx) = cell.borrow().as_ref() {
                            let _ = ctx.actions.send(TrayAction::Open);
                        }
                    });
                    return 0;
                }
                WM_RBUTTONUP => {
                    // Snapshot and action sender are cloned out so the borrow
                    // drops before TrackPopupMenuEx pumps messages recursively.
                    let open_params = CTX.with(|cell| {
                        let mut borrow = cell.borrow_mut();
                        let ctx = borrow.as_mut()?;
                        if ctx.menu_open {
                            return None;
                        }
                        ctx.menu_open = true;
                        let snap = ctx
                            .snapshot
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        Some((snap, ctx.actions.clone()))
                    });
                    if let Some((snap, actions)) = open_params {
                        show_context_menu(hwnd, &snap, &actions);
                        CTX.with(|cell| {
                            if let Some(ctx) = cell.borrow_mut().as_mut() {
                                ctx.menu_open = false;
                            }
                        });
                    }
                    return 0;
                }
                _ => return 0,
            }
        }

        if msg == WM_CLOSE {
            DestroyWindow(hwnd);
            return 0;
        }
        if msg == WM_DESTROY {
            CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().take() {
                    if ctx.added {
                        Shell_NotifyIconW(NIM_DELETE, &ctx.nid);
                    }
                    if !ctx.nid.hIcon.is_null() {
                        DestroyIcon(ctx.nid.hIcon);
                    }
                }
            });
            PostQuitMessage(0);
            return 0;
        }

        let is_taskbar_created = CTX.with(|cell| {
            cell.borrow()
                .as_ref()
                .is_some_and(|ctx| ctx.taskbar_created_msg != 0 && msg == ctx.taskbar_created_msg)
        });
        if is_taskbar_created {
            CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    ctx.added = Shell_NotifyIconW(NIM_ADD, &ctx.nid) != 0;
                }
            });
            return 0;
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    /// Loads `icon.ico` resized to `target_px` (for tray icons or window icons).
    pub unsafe fn load_app_icon(target_px: u32) -> HICON {
        let px = target_px.max(16);
        let Some((_, frame)) = select_ico_frame(ICON_BYTES, px) else {
            return ptr::null_mut();
        };
        CreateIconFromResourceEx(
            frame.as_ptr(),
            frame.len() as u32,
            1,
            0x0003_0000,
            px as i32,
            px as i32,
            LR_DEFAULTCOLOR,
        )
    }

    unsafe fn create_tray_icon() -> HICON {
        let sm = GetSystemMetrics(SM_CXSMICON).max(16) as u32;
        load_app_icon(sm)
    }

    pub fn start<F>(core: &CoreApp, on_action: F) -> Result<TrayHandle, String>
    where
        F: Fn(TrayAction) + Send + Sync + 'static,
    {
        let snapshot = Arc::new(Mutex::new(TraySnapshot::from_core(core)));
        let (action_tx, action_rx) = mpsc::channel::<TrayAction>();

        std::thread::Builder::new()
            .name("typr-tray-actions".to_string())
            .spawn(move || {
                while let Ok(action) = action_rx.recv() {
                    on_action(action);
                }
            })
            .map_err(|e| format!("Failed to start tray action thread: {}", e))?;

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);
        let thread_snapshot = Arc::clone(&snapshot);

        let thread = std::thread::Builder::new()
            .name("typr-tray".to_string())
            .spawn(move || unsafe {
                let hinstance = GetModuleHandleW(ptr::null());
                let class = wide("typr-tray-window");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                    let _ = ready_tx.send(Err(format!(
                        "Failed to register tray window class (error {})",
                        GetLastError()
                    )));
                    return;
                }

                // A regular hidden tool window (rather than HWND_MESSAGE) receives
                // the TaskbarCreated broadcast if Explorer restarts.
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class.as_ptr(),
                    wide("Typr Tray").as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    hinstance,
                    ptr::null(),
                );
                if hwnd.is_null() {
                    let err = GetLastError();
                    UnregisterClassW(class.as_ptr(), hinstance);
                    let _ = ready_tx.send(Err(format!(
                        "Failed to create tray window (error {})",
                        err
                    )));
                    return;
                }

                let hicon = create_tray_icon();
                let mut tip = [0u16; 128];
                for (dst, src) in tip.iter_mut().zip("Typr".encode_utf16()) {
                    *dst = src;
                }
                let nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: TRAY_UID,
                    uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                    uCallbackMessage: WM_TRAY_ICON,
                    hIcon: hicon,
                    szTip: tip,
                    ..std::mem::zeroed()
                };
                // At login (--autostart), Explorer's tray may not exist yet; keep
                // the window alive so TaskbarCreated adds the icon once ready.
                let added = Shell_NotifyIconW(NIM_ADD, &nid) != 0;
                if !added {
                    log::warn!("Tray icon could not be added at startup; waiting for Explorer TaskbarCreated");
                }

                let taskbar_msg_name = wide("TaskbarCreated");
                let taskbar_created_msg = RegisterWindowMessageW(taskbar_msg_name.as_ptr());

                CTX.with(|cell| {
                    *cell.borrow_mut() = Some(WindowContext {
                        snapshot: thread_snapshot,
                        actions: action_tx,
                        taskbar_created_msg,
                        nid,
                        added,
                        menu_open: false,
                    });
                });

                let _ = ready_tx.send(Ok(hwnd as isize));

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                UnregisterClassW(class.as_ptr(), hinstance);
            })
            .map_err(|e| format!("Failed to start tray thread: {}", e))?;

        let hwnd = ready_rx
            .recv()
            .unwrap_or_else(|_| Err("Tray thread stopped unexpectedly".to_string()))?;

        Ok(TrayHandle {
            inner: Arc::new(TrayInner {
                snapshot,
                hwnd: AtomicIsize::new(hwnd),
                thread: Mutex::new(Some(thread)),
            }),
        })
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::TrayAction;
    use crate::app::AppHandle as CoreApp;

    #[derive(Clone)]
    pub struct TrayHandle;

    impl TrayHandle {
        pub fn refresh(&self, _core: &CoreApp) {}
        pub fn shutdown(&self) {}
    }

    pub fn start<F>(_core: &CoreApp, _on_action: F) -> Result<TrayHandle, String>
    where
        F: Fn(TrayAction) + Send + Sync + 'static,
    {
        Ok(TrayHandle)
    }
}

#[cfg(target_os = "windows")]
pub use imp::load_app_icon;
pub use imp::{start, TrayHandle};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_ico_selects_small_icon_frame() {
        let (px, bytes) = select_ico_frame(ICON_BYTES, 16).expect("icon.ico must have frames");
        assert!(px >= 16);
        assert!(!bytes.is_empty());

        let (px32, bytes32) = select_ico_frame(ICON_BYTES, 32).expect("icon.ico must have 32px+");
        assert!(px32 >= 32);
        assert!(!bytes32.is_empty());
    }

    #[test]
    fn invalid_ico_returns_none() {
        assert!(select_ico_frame(&[], 16).is_none());
        assert!(select_ico_frame(&[0, 0, 2, 0, 1, 0], 16).is_none());
    }
}
