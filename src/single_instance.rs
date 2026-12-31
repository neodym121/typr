//! Single-instance enforcement using a per-session named mutex and IPC window.
//!
//! Acquires a per-session named mutex on Windows. A second launch detects the
//! existing mutex, asks the running process's hidden IPC window to show the
//! main window, and exits immediately.

#[derive(Debug, PartialEq, Eq)]
pub enum Acquire {
    Primary(InstanceGuard),
    Secondary,
}

#[cfg(target_os = "windows")]
mod imp {
    use std::cell::RefCell;
    use std::ptr;
    use std::sync::mpsc;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
        ERROR_CLASS_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, FindWindowExW, GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE,
        MSG, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, UnregisterClassW,
        WM_APP, WM_CLOSE, WM_DESTROY, WNDCLASSW,
    };

    use super::Acquire;

    const DEFAULT_MUTEX: &str = "Local\\com.typr.app.single_instance";
    const DEFAULT_CLASS: &str = "typr-single-instance-ipc";
    const WM_SHOW_EXISTING: u32 = WM_APP + 1;

    thread_local! {
        static IPC_SENDER: RefCell<Option<mpsc::Sender<()>>> = const { RefCell::new(None) };
    }

    /// Holds the OS mutex and IPC window alive until the process exits.
    #[derive(Debug)]
    pub struct InstanceGuard {
        mutex: isize,
        hwnd: isize,
        thread: Option<JoinHandle<()>>,
    }

    impl PartialEq for InstanceGuard {
        fn eq(&self, other: &Self) -> bool {
            self.mutex == other.mutex && self.hwnd == other.hwnd
        }
    }

    impl Eq for InstanceGuard {}

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if self.hwnd != 0 {
                unsafe {
                    PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0);
                }
            }
            if let Some(thread) = self.thread.take() {
                if thread.thread().id() != std::thread::current().id() {
                    let _ = thread.join();
                }
            }
            if self.mutex != 0 {
                unsafe {
                    CloseHandle(self.mutex as HANDLE);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_SHOW_EXISTING => {
                IPC_SENDER.with(|cell| {
                    if let Some(sender) = cell.borrow().as_ref() {
                        let _ = sender.send(());
                    }
                });
                return 0;
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                return 0;
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn notify_primary(class_name: &str, window_title: &str) {
        let wide_class = wide(class_name);
        let wide_title = wide(window_title);
        // The primary process may still be finishing its window creation just
        // after taking the mutex, so poll briefly before giving up.
        for attempt in 0..25 {
            let hwnd = unsafe {
                FindWindowExW(
                    HWND_MESSAGE,
                    ptr::null_mut(),
                    wide_class.as_ptr(),
                    wide_title.as_ptr(),
                )
            };
            if !hwnd.is_null() {
                unsafe {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    if pid != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                    PostMessageW(hwnd, WM_SHOW_EXISTING, 0, 0);
                }
                return;
            }
            if attempt < 24 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        log::warn!("Secondary instance could not locate the primary IPC window");
    }

    pub fn acquire<F>(on_second: F) -> Acquire
    where
        F: Fn() + Send + Sync + 'static,
    {
        acquire_named(DEFAULT_MUTEX, DEFAULT_CLASS, on_second)
    }

    pub(crate) fn acquire_named<F>(mutex_name: &str, class_name: &str, on_second: F) -> Acquire
    where
        F: Fn() + Send + Sync + 'static,
    {
        let wide_mutex = wide(mutex_name);
        let mutex = unsafe { CreateMutexW(ptr::null(), 0, wide_mutex.as_ptr()) };
        let last_err = unsafe { GetLastError() };
        if !mutex.is_null() && last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(mutex);
            }
            notify_primary(class_name, mutex_name);
            return Acquire::Secondary;
        }
        if mutex.is_null() {
            if last_err == ERROR_ACCESS_DENIED {
                notify_primary(class_name, mutex_name);
                return Acquire::Secondary;
            }
            log::warn!(
                "Failed to create single-instance mutex (Windows error {}); continuing anyway",
                last_err
            );
            return Acquire::Primary(InstanceGuard {
                mutex: 0,
                hwnd: 0,
                thread: None,
            });
        }

        let (notify_tx, notify_rx) = mpsc::channel::<()>();
        if let Err(e) = std::thread::Builder::new()
            .name("typr-single-instance-cb".to_string())
            .spawn(move || {
                while notify_rx.recv().is_ok() {
                    on_second();
                }
            })
        {
            log::warn!("Failed to spawn single-instance callback thread: {}", e);
        }

        let (ready_tx, ready_rx) = mpsc::sync_channel::<isize>(1);
        let class_owned = class_name.to_string();
        let title_owned = mutex_name.to_string();
        let thread = std::thread::Builder::new()
            .name("typr-single-instance".to_string())
            .spawn(move || unsafe {
                let hinstance = GetModuleHandleW(ptr::null());
                let wide_class = wide(&class_owned);
                let wide_title = wide(&title_owned);

                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: wide_class.as_ptr(),
                    ..std::mem::zeroed()
                };
                if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                    log::warn!("Failed to register single-instance class (error {})", GetLastError());
                    let _ = ready_tx.send(0);
                    return;
                }

                let hwnd = CreateWindowExW(
                    0,
                    wide_class.as_ptr(),
                    wide_title.as_ptr(),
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
                    log::warn!("Failed to create single-instance window (error {})", GetLastError());
                    UnregisterClassW(wide_class.as_ptr(), hinstance);
                    let _ = ready_tx.send(0);
                    return;
                }

                IPC_SENDER.with(|cell| *cell.borrow_mut() = Some(notify_tx));
                let _ = ready_tx.send(hwnd as isize);

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                IPC_SENDER.with(|cell| *cell.borrow_mut() = None);
                UnregisterClassW(wide_class.as_ptr(), hinstance);
            });

        let (hwnd, thread) = match thread {
            Ok(t) => (ready_rx.recv().unwrap_or(0), Some(t)),
            Err(e) => {
                log::warn!("Failed to start single-instance IPC thread: {}", e);
                (0, None)
            }
        };

        Acquire::Primary(InstanceGuard {
            mutex: mutex as isize,
            hwnd,
            thread,
        })
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::Acquire;

    #[derive(Debug, PartialEq, Eq)]
    pub struct InstanceGuard;

    pub fn acquire<F>(_on_second: F) -> Acquire
    where
        F: Fn() + Send + Sync + 'static,
    {
        Acquire::Primary(InstanceGuard)
    }
}

pub use imp::{acquire, InstanceGuard};

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    static SEQ: AtomicU32 = AtomicU32::new(1);

    #[test]
    fn second_launch_notifies_primary_and_releases_on_drop() {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let mutex = format!("Local\\typr_test_si_{}_{}", std::process::id(), id);
        let class = format!("typr-test-si-class-{}-{}", std::process::id(), id);
        let (tx, rx) = mpsc::channel();

        let guard = match imp::acquire_named(&mutex, &class, move || {
            let _ = tx.send(());
        }) {
            Acquire::Primary(g) => g,
            Acquire::Secondary => panic!("first acquire should become primary"),
        };

        let second = imp::acquire_named(&mutex, &class, || {});
        assert_eq!(second, Acquire::Secondary);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());

        drop(guard);

        let reacquired = imp::acquire_named(&mutex, &class, || {});
        assert!(matches!(reacquired, Acquire::Primary(_)));
    }
}
