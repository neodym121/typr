//! System-wide key-combination hotkeys via Win32 `RegisterHotKey`.
//!
//! Native global key-combination shortcuts
//! (modifiers alone live in `modifier_hotkey.rs`, mouse buttons in `mouse.rs`).
//! Each registered hotkey belongs to one `Slot`, runs on a dedicated hidden
//! message-only window thread, detects releases with a lightweight 10 ms timer
//! while the key is held (avoiding spinloops), and delivers events to a per-slot
//! worker thread so callbacks never block the Win32 message loop.

/// Which feature owns a registered key combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Dictation = 1,
    Ask = 2,
    SelectEdit = 3,
    PostProcess = 4,
}

#[cfg(target_os = "windows")]
mod imp {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::ptr;
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_CLASS_ALREADY_EXISTS, ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM,
        LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
        MOD_SHIFT, MOD_WIN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer,
        MSG, PostMessageW, RegisterClassW, SetTimer, TranslateMessage, UnregisterClassW, WM_APP,
        WM_HOTKEY, WM_TIMER, WNDCLASSW,
    };

    use super::Slot;
    use crate::keyboard::{HotkeyKeys, ShortcutSpec};

    const SLOTS: usize = 4;
    const WM_APP_CMD: u32 = WM_APP + 1;
    const RELEASE_TIMER_ID: usize = 1;
    const RELEASE_POLL_MS: u32 = 10;

    fn slot_index(slot: Slot) -> usize {
        match slot {
            Slot::Dictation => 0,
            Slot::Ask => 1,
            Slot::SelectEdit => 2,
            Slot::PostProcess => 3,
        }
    }

    fn slot_id(index: usize) -> i32 {
        (index + 1) as i32
    }

    pub(crate) fn fs_modifiers(spec: &ShortcutSpec) -> u32 {
        let mut mods = MOD_NOREPEAT;
        if spec.alt {
            mods |= MOD_ALT;
        }
        if spec.ctrl {
            mods |= MOD_CONTROL;
        }
        if spec.shift {
            mods |= MOD_SHIFT;
        }
        if spec.win {
            mods |= MOD_WIN;
        }
        mods
    }

    fn is_vk_down(vk: u8) -> bool {
        let state = unsafe { GetAsyncKeyState(vk as i32) };
        (state as u16) & 0x8000 != 0
    }

    struct ActiveSlot {
        label: String,
        spec: ShortcutSpec,
        pressed: bool,
        tx: mpsc::Sender<bool>,
    }

    #[derive(Default)]
    struct ThreadState {
        entries: [Option<ActiveSlot>; SLOTS],
        timer_running: bool,
    }

    enum Command {
        Register {
            slot: Slot,
            label: String,
            spec: ShortcutSpec,
            tx: mpsc::Sender<bool>,
            reply: mpsc::SyncSender<Result<(), String>>,
        },
        UnregisterAll {
            reply: mpsc::SyncSender<()>,
        },
    }

    static COMMANDS: Mutex<VecDeque<Command>> = Mutex::new(VecDeque::new());
    static WINDOW: OnceLock<Result<isize, String>> = OnceLock::new();

    thread_local! {
        static THREAD_STATE: RefCell<ThreadState> = RefCell::new(ThreadState::default());
    }

    fn ensure_timer(hwnd: HWND, state: &mut ThreadState) {
        let any_pressed = state.entries.iter().flatten().any(|e| e.pressed);
        if any_pressed && !state.timer_running {
            unsafe {
                SetTimer(hwnd, RELEASE_TIMER_ID, RELEASE_POLL_MS, None);
            }
            state.timer_running = true;
        } else if !any_pressed && state.timer_running {
            unsafe {
                KillTimer(hwnd, RELEASE_TIMER_ID);
            }
            state.timer_running = false;
        }
    }

    fn handle_commands(hwnd: HWND) {
        loop {
            let cmd = COMMANDS.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
            let Some(cmd) = cmd else {
                break;
            };
            match cmd {
                Command::Register {
                    slot,
                    label,
                    spec,
                    tx,
                    reply,
                } => {
                    let idx = slot_index(slot);
                    let id = slot_id(idx);
                    let result = THREAD_STATE.with(|cell| {
                        let mut state = cell.borrow_mut();
                        if state.entries[idx].take().is_some() {
                            unsafe {
                                UnregisterHotKey(hwnd, id);
                            }
                        }
                        let ok =
                            unsafe { RegisterHotKey(hwnd, id, fs_modifiers(&spec), spec.vk as u32) };
                        if ok == 0 {
                            let err = unsafe { GetLastError() };
                            ensure_timer(hwnd, &mut state);
                            if err == ERROR_HOTKEY_ALREADY_REGISTERED {
                                Err(format!("'{}' is already in use by another program", label))
                            } else {
                                Err(format!("Failed to register '{}' (Windows error {})", label, err))
                            }
                        } else {
                            state.entries[idx] = Some(ActiveSlot {
                                label,
                                spec,
                                pressed: false,
                                tx,
                            });
                            ensure_timer(hwnd, &mut state);
                            Ok(())
                        }
                    });
                    let _ = reply.send(result);
                }
                Command::UnregisterAll { reply } => {
                    THREAD_STATE.with(|cell| {
                        let mut state = cell.borrow_mut();
                        for (idx, entry) in state.entries.iter_mut().enumerate() {
                            if entry.take().is_some() {
                                unsafe {
                                    UnregisterHotKey(hwnd, slot_id(idx));
                                }
                            }
                        }
                        ensure_timer(hwnd, &mut state);
                    });
                    let _ = reply.send(());
                }
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_APP_CMD => {
                handle_commands(hwnd);
                return 0;
            }
            WM_HOTKEY => {
                let id = wparam as i32;
                if (1..=SLOTS as i32).contains(&id) {
                    let idx = (id - 1) as usize;
                    THREAD_STATE.with(|cell| {
                        let mut state = cell.borrow_mut();
                        if let Some(entry) = state.entries[idx].as_mut() {
                            if !entry.pressed {
                                entry.pressed = true;
                                let _ = entry.tx.send(true);
                                ensure_timer(hwnd, &mut state);
                            }
                        }
                    });
                }
                return 0;
            }
            WM_TIMER if wparam == RELEASE_TIMER_ID => {
                THREAD_STATE.with(|cell| {
                    let mut state = cell.borrow_mut();
                    for entry in state.entries.iter_mut().flatten() {
                        if entry.pressed && !is_vk_down(entry.spec.vk) {
                            entry.pressed = false;
                            if entry.tx.send(false).is_err() {
                                log::debug!("Hotkey handler channel closed for {}", entry.label);
                            }
                        }
                    }
                    ensure_timer(hwnd, &mut state);
                });
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn window_hwnd() -> Result<isize, String> {
        let res = WINDOW.get_or_init(|| {
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);

            std::thread::Builder::new()
                .name("hotkey-combo".to_string())
                .spawn(move || unsafe {
                    let hinstance = GetModuleHandleW(ptr::null());
                    let class: Vec<u16> = "typr-hotkey-combo\0".encode_utf16().collect();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(wnd_proc),
                        hInstance: hinstance,
                        lpszClassName: class.as_ptr(),
                        ..std::mem::zeroed()
                    };
                    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                        let _ = ready_tx.send(Err(format!(
                            "Failed to register hotkey window class (error {})",
                            GetLastError()
                        )));
                        return;
                    }

                    let hwnd = CreateWindowExW(
                        0,
                        class.as_ptr(),
                        class.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        ptr::null_mut(),
                        hinstance,
                        ptr::null(),
                    );
                    if hwnd.is_null() {
                        let err = GetLastError();
                        UnregisterClassW(class.as_ptr(), hinstance);
                        let _ = ready_tx.send(Err(format!(
                            "Failed to create hotkey window (error {})",
                            err
                        )));
                        return;
                    }

                    let _ = ready_tx.send(Ok(hwnd as isize));

                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                })
                .map_err(|e| format!("Failed to start the hotkey thread: {}", e))?;

            ready_rx
                .recv()
                .unwrap_or_else(|_| Err("Hotkey thread stopped unexpectedly".to_string()))
        });
        res.clone()
    }

    /// Registers a key combination (such as `"Ctrl+Shift+Space"`) for `slot`.
    /// Calls `on_event(true)` on press and `on_event(false)` on release.
    pub fn register<F>(slot: Slot, hotkey: &str, on_event: F) -> Result<(), String>
    where
        F: Fn(bool) + Send + Sync + 'static,
    {
        let spec = HotkeyKeys::parse(hotkey).shortcut_spec()?;
        let hwnd = window_hwnd()?;
        let (tx, rx) = mpsc::channel::<bool>();
        let label = hotkey.to_string();
        std::thread::Builder::new()
            .name(format!("hotkey-combo-{}", slot as i32))
            .spawn(move || {
                while let Ok(pressed) = rx.recv() {
                    on_event(pressed);
                }
            })
            .map_err(|e| format!("Failed to start hotkey handler: {}", e))?;

        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        COMMANDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_back(Command::Register {
                slot,
                label,
                spec,
                tx,
                reply: reply_tx,
            });
        let posted = unsafe { PostMessageW(hwnd as HWND, WM_APP_CMD, 0, 0) };
        if posted == 0 {
            return Err("Failed to send command to the hotkey window".to_string());
        }
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|_| Err("Hotkey worker did not reply in time".to_string()))
    }

    /// Unregisters every active key-combination shortcut cleanly.
    pub fn unregister_all() {
        let Some(Ok(hwnd)) = WINDOW.get() else {
            return;
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        COMMANDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_back(Command::UnregisterAll { reply: reply_tx });
        let posted = unsafe { PostMessageW(*hwnd as HWND, WM_APP_CMD, 0, 0) };
        if posted != 0 {
            let _ = reply_rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::Slot;

    pub fn register<F>(_slot: Slot, _hotkey: &str, _on_event: F) -> Result<(), String>
    where
        F: Fn(bool) + Send + Sync + 'static,
    {
        Ok(())
    }

    pub fn unregister_all() {}
}

pub use imp::{register, unregister_all};

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use crate::keyboard::ShortcutSpec;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    };

    #[test]
    fn builds_expected_win32_modifier_mask() {
        let spec = ShortcutSpec {
            ctrl: true,
            shift: true,
            alt: true,
            win: true,
            vk: 0x20,
        };
        assert_eq!(
            imp::fs_modifiers(&spec),
            MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT | MOD_ALT | MOD_WIN
        );
    }

    #[test]
    fn rejects_hotkey_without_non_modifier_key() {
        let res = register(Slot::Dictation, "Ctrl+Alt", |_| {});
        assert!(res.is_err());
    }
}
