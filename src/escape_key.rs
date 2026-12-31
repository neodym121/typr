//! Escape throws away a recording that is running (`recorder::cancel`): a
//! low-level keyboard hook exists only while one runs, sees the key go down,
//! swallows it so the window in front doesn't react, and calls the handler.
//! In TinyASR Realtime mode the same user-mode `WH_KEYBOARD_LL` hook (no
//! administrator rights required for normal apps) also swallows physical
//! non-modifier key presses and auto-repeats directed at the target window so
//! held keys never leak into live-typed text or desync in-place replacement.
//! Outside a recording Escape and all keys behave normally.
//!
//! Windows only, like the other hooks; elsewhere `start` says so and a
//! recording simply can't be cancelled with Escape.

/// Returns `true` for virtual keys that must be swallowed while live-typing
/// suppression is active (non-modifier, non-media, non-screenshot keys).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn should_swallow_typing_key(vk: u32) -> bool {
    const VK_SHIFT: u32 = 0x10;
    const VK_CONTROL: u32 = 0x11;
    const VK_MENU: u32 = 0x12;
    const VK_SNAPSHOT: u32 = 0x2C;
    const VK_LWIN: u32 = 0x5B;
    const VK_RWIN: u32 = 0x5C;
    const VK_LSHIFT: u32 = 0xA0;
    const VK_RSHIFT: u32 = 0xA1;
    const VK_LCONTROL: u32 = 0xA2;
    const VK_RCONTROL: u32 = 0xA3;
    const VK_LMENU: u32 = 0xA4;
    const VK_RMENU: u32 = 0xA5;
    const VK_VOLUME_MUTE: u32 = 0xAD;
    const VK_MEDIA_PLAY_PAUSE: u32 = 0xB3;

    if matches!(
        vk,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LWIN
            | VK_RWIN
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
            | VK_SNAPSHOT
    ) {
        return false;
    }
    if (VK_VOLUME_MUTE..=VK_MEDIA_PLAY_PAUSE).contains(&vk) {
        return false;
    }
    true
}

#[cfg(target_os = "windows")]
mod imp {
    use super::should_swallow_typing_key;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, PostThreadMessageW,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT,
        LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
    };

    /// Where a swallowed Escape goes; set only while the hook exists
    static HANDLER: Mutex<Option<Sender<()>>> = Mutex::new(None);
    /// The thread that owns the hook and runs its message loop; holding the
    /// lock also keeps two starts or stops from mixing
    static HOOK_THREAD: Mutex<Option<u32>> = Mutex::new(None);
    static CANCEL_ENABLED: AtomicBool = AtomicBool::new(false);
    static BLOCK_TYPING: AtomicBool = AtomicBool::new(false);
    static BLOCK_HWND: AtomicIsize = AtomicIsize::new(0);

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn should_block_foreground() -> bool {
        let target = BLOCK_HWND.load(Ordering::Acquire);
        target == 0 || unsafe { GetForegroundWindow() as isize } == target
    }

    /// Runs for every key event in the system: Escape cancels the recording,
    /// and in Realtime mode physical non-modifier key-downs aimed at the
    /// target window are swallowed. Key-up events, modifiers, and injected
    /// input always pass through.
    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let info = &*(lparam as *const KBDLLHOOKSTRUCT);
            let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            // Keys simulated by programs (including Typr's SendInput) always pass through.
            if down && info.flags & LLKHF_INJECTED == 0 {
                if info.vkCode == VK_ESCAPE as u32 {
                    if CANCEL_ENABLED.load(Ordering::Acquire) {
                        if let Some(events) = lock(&HANDLER).as_ref() {
                            let _ = events.send(());
                            // The key was meant for the recording, not the window in
                            // front. A hotkey of modifiers alone that is held must
                            // still count itself spoiled, or letting it go later
                            // would fire it (a toggle would start a new dictation).
                            crate::modifier_hotkey::note_other_key();
                            return 1;
                        }
                    }
                    if BLOCK_TYPING.load(Ordering::Acquire) && should_block_foreground() {
                        return 1;
                    }
                } else if BLOCK_TYPING.load(Ordering::Acquire)
                    && should_swallow_typing_key(info.vkCode)
                    && should_block_foreground()
                {
                    return 1;
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    /// Installs the hook on a thread of its own; returns that thread's id.
    fn install_hook() -> Result<u32, String> {
        let (ready, started) = mpsc::channel::<Result<u32, String>>();
        std::thread::Builder::new()
            .name("escape-key-hook".to_string())
            .spawn(move || unsafe {
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
                if hook.is_null() {
                    let _ = ready.send(Err("Windows refused the keyboard hook".to_string()));
                    return;
                }
                let _ = ready.send(Ok(GetCurrentThreadId()));
                log::debug!("Escape key hook installed");
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                UnhookWindowsHookEx(hook);
                log::debug!("Escape key hook removed");
            })
            .map_err(|e| format!("Failed to start the Escape key hook: {}", e))?;
        started
            .recv()
            .unwrap_or_else(|_| Err("The Escape key hook stopped unexpectedly".to_string()))
    }

    /// Clears the handler; the hook goes too. The caller holds `HOOK_THREAD`.
    fn clear(hook_thread: &mut Option<u32>) {
        CANCEL_ENABLED.store(false, Ordering::Release);
        BLOCK_TYPING.store(false, Ordering::Release);
        BLOCK_HWND.store(0, Ordering::Release);
        // Dropping the sender ends the handler thread
        *lock(&HANDLER) = None;
        if let Some(thread) = hook_thread.take() {
            unsafe {
                PostThreadMessageW(thread, WM_QUIT, 0, 0);
            }
        }
    }

    pub fn start(
        handler: Box<dyn Fn() + Send>,
        block_typing: bool,
        target_hwnd: isize,
    ) -> Result<(), String> {
        let mut hook_thread = lock(&HOOK_THREAD);
        clear(&mut hook_thread);

        // The handler runs on its own thread, never inside the hook
        let (events, received) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("escape-key".to_string())
            .spawn(move || {
                while received.recv().is_ok() {
                    handler();
                }
            })
            .map_err(|e| format!("Failed to start the Escape key: {}", e))?;
        *lock(&HANDLER) = Some(events);
        CANCEL_ENABLED.store(true, Ordering::Release);
        BLOCK_HWND.store(target_hwnd, Ordering::Release);
        BLOCK_TYPING.store(block_typing, Ordering::Release);

        if let Err(e) = install_hook().map(|thread| *hook_thread = Some(thread)) {
            clear(&mut hook_thread);
            return Err(e);
        }
        Ok(())
    }

    pub fn set_cancel_enabled(enabled: bool) {
        CANCEL_ENABLED.store(enabled, Ordering::Release);
    }

    pub fn stop() {
        let mut hook_thread = lock(&HOOK_THREAD);
        clear(&mut hook_thread);
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn start(
        _handler: Box<dyn Fn() + Send>,
        _block_typing: bool,
        _target_hwnd: isize,
    ) -> Result<(), String> {
        Err("Escape cancels a recording on Windows only".to_string())
    }

    pub fn set_cancel_enabled(_enabled: bool) {}

    pub fn stop() {}
}

/// Watches for Escape until `stop`: `handler` runs once per press, on a
/// thread of its own. Replaces a watch that is already running.
pub fn start(handler: impl Fn() + Send + 'static) -> Result<(), String> {
    imp::start(Box::new(handler), false, 0)
}

/// Same as [`start`], and also swallows physical non-modifier key-down events
/// (including auto-repeat) aimed at `target_hwnd` while live typing runs.
pub fn start_realtime(
    target_hwnd: isize,
    handler: impl Fn() + Send + 'static,
) -> Result<(), String> {
    imp::start(Box::new(handler), true, target_hwnd)
}

/// Turns Escape cancellation on or off without removing the typing block hook.
pub fn set_cancel_enabled(enabled: bool) {
    imp::set_cancel_enabled(enabled);
}

/// Stops watching for Escape and removes any active typing block.
pub fn stop() {
    imp::stop();
}

#[cfg(test)]
mod tests {
    use super::should_swallow_typing_key;

    #[test]
    fn test_should_swallow_typing_key_rules() {
        // Regular typing keys, Space, digits, editing keys are swallowed.
        for vk in [0x20, 0x08, 0x0D, 0x09, 0x30, 0x41, 0x45, 0x51, 0x54, 0xBA] {
            assert!(should_swallow_typing_key(vk), "expected vk {vk:#x} swallowed");
        }
        // Modifiers, PrintScreen, and volume/media keys pass through.
        for vk in [0x10, 0x11, 0x12, 0x2C, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xAD, 0xB3] {
            assert!(!should_swallow_typing_key(vk), "expected vk {vk:#x} allowed");
        }
    }
}
