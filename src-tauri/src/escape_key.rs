//! Escape throws away a recording that is running (`recorder::cancel`): a
//! low-level keyboard hook exists only while one runs, sees the key go down,
//! swallows it so the window in front doesn't react, and calls the handler.
//! Outside a recording Escape is its usual self.
//!
//! Windows only, like the other hooks; elsewhere `start` says so and a
//! recording simply can't be cancelled with Escape.

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
        WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
    };

    /// Where a swallowed Escape goes; set only while the hook exists
    static HANDLER: Mutex<Option<Sender<()>>> = Mutex::new(None);
    /// The thread that owns the hook and runs its message loop; holding the
    /// lock also keeps two starts or stops from mixing
    static HOOK_THREAD: Mutex<Option<u32>> = Mutex::new(None);

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs for every key event in the system: Escape goes to the recording,
    /// everything else on its way.
    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let info = &*(lparam as *const KBDLLHOOKSTRUCT);
            let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            // Keys simulated by programs don't count
            if down && info.vkCode == VK_ESCAPE as u32 && info.flags & LLKHF_INJECTED == 0 {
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
        // Dropping the sender ends the handler thread
        *lock(&HANDLER) = None;
        if let Some(thread) = hook_thread.take() {
            unsafe {
                PostThreadMessageW(thread, WM_QUIT, 0, 0);
            }
        }
    }

    pub fn start(handler: Box<dyn Fn() + Send>) -> Result<(), String> {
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

        if let Err(e) = install_hook().map(|thread| *hook_thread = Some(thread)) {
            clear(&mut hook_thread);
            return Err(e);
        }
        Ok(())
    }

    pub fn stop() {
        let mut hook_thread = lock(&HOOK_THREAD);
        clear(&mut hook_thread);
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn start(_handler: Box<dyn Fn() + Send>) -> Result<(), String> {
        Err("Escape cancels a recording on Windows only".to_string())
    }

    pub fn stop() {}
}

/// Watches for Escape until `stop`: `handler` runs once per press, on a
/// thread of its own. Replaces a watch that is already running.
pub fn start(handler: impl Fn() + Send + 'static) -> Result<(), String> {
    imp::start(Box::new(handler))
}

/// Stops watching for Escape.
pub fn stop() {
    imp::stop();
}
