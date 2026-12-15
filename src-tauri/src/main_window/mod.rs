//! Native Win32 + Slint main window host (`MainShell` in Stage 3; full UI pages
//! arrive in Stage 4 and wire into `main.rs` in Stage 5).
//!
//! Spawns a dedicated `typr-main-window` thread when opened, and destroys the
//! thread, Slint context, HWND, HICONs, WaitableTimer, and bitmap surface
//! completely on close so Typr uses 0% UI CPU and minimal memory while idling.

pub mod audio_player;
pub mod file_dialog;
pub mod platform;

mod ui {
    include!(concat!(env!("OUT_DIR"), "/main_ui.rs"));
}

#[derive(Debug)]
pub enum WindowCommand {
    Focus,
    Close,
    PickAudioFile {
        language: String,
        reply: std::sync::mpsc::SyncSender<Option<std::path::PathBuf>>,
    },
}

#[cfg(target_os = "windows")]
mod host {
    use std::path::PathBuf;
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    use slint::ComponentHandle;

    use super::{file_dialog, platform, ui, WindowCommand};

    struct ActiveThread {
        commands: Sender<WindowCommand>,
        thread_id: u32,
        closing: bool,
        join: Option<JoinHandle<()>>,
    }

    static ACTIVE: Mutex<Option<ActiveThread>> = Mutex::new(None);
    /// Serializes `open_shell` transitions so two concurrent callers never spawn
    /// competing window threads or race against class unregistration on close.
    static STARTUP_LOCK: Mutex<()> = Mutex::new(());

    pub fn is_open() -> bool {
        ACTIVE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|t| !t.closing)
    }

    /// Opens the main window shell, or focuses it if already open.
    pub fn open_shell() -> Result<(), String> {
        open_shell_inner(true)
    }

    pub(crate) fn open_shell_inner(show_window: bool) -> Result<(), String> {
        let _startup = STARTUP_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let closing_join = {
                let mut guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
                match guard.as_mut() {
                    Some(active) if !active.closing => {
                        if show_window {
                            send_inner(active, WindowCommand::Focus);
                        }
                        return Ok(());
                    }
                    Some(active) => active.join.take(),
                    None => break,
                }
            };
            // Wait for the closing thread to finish tearing down its HWND and
            // window class before registering a fresh one.
            if let Some(join) = closing_join {
                let _ = join.join();
            } else {
                std::thread::yield_now();
            }
        }

        let (tx, rx) = mpsc::channel::<WindowCommand>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let join = std::thread::Builder::new()
            .name("typr-main-window".to_string())
            .spawn(move || {
                use windows_sys::Win32::System::Threading::GetCurrentThreadId;
                use windows_sys::Win32::UI::HiDpi::{
                    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                };
                use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_NOREMOVE};

                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                }

                if let Err(e) = platform::install() {
                    let _ = ready_tx.send(Err(e));
                    return;
                }

                let Ok(component) = ui::MainShell::new() else {
                    let _ = ready_tx.send(Err("Failed to build Slint MainShell".to_string()));
                    return;
                };
                let Some(win) = platform::current() else {
                    let _ = ready_tx.send(Err("Slint MainShell window adapter missing".to_string()));
                    return;
                };
                if let Err(e) = win.open() {
                    let _ = ready_tx.send(Err(e));
                    return;
                }

                component.on_start_drag({
                    let win = win.clone();
                    move || win.start_drag()
                });
                component.on_minimize_window({
                    let win = win.clone();
                    move || win.minimize()
                });
                component.on_close_window({
                    let win = win.clone();
                    move || win.close()
                });

                if show_window {
                    win.show_and_focus();
                } else {
                    slint::platform::update_timers_and_animations();
                    win.render_sync_paint();
                }

                let tid = unsafe { GetCurrentThreadId() };
                component.window().on_close_requested(move || {
                    mark_closing(tid);
                    slint::CloseRequestResponse::HideWindow
                });

                let _ = ready_tx.send(Ok(tid));

                platform::run(rx, |cmd| match cmd {
                    WindowCommand::Focus => win.show_and_focus(),
                    WindowCommand::Close => {
                        mark_closing(tid);
                        win.close();
                    }
                    WindowCommand::PickAudioFile { language, reply } => {
                        let picked = file_dialog::pick_audio_file(win.hwnd_raw(), &language);
                        let _ = reply.send(picked);
                    }
                });

                drop(component);
                platform::cleanup_class();
                let mut guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
                if guard.as_ref().is_some_and(|t| t.thread_id == tid) {
                    *guard = None;
                }
            })
            .map_err(|e| format!("Failed to start main window thread: {}", e))?;

        let tid = ready_rx
            .recv()
            .unwrap_or_else(|_| Err("Main window thread stopped unexpectedly".to_string()))?;

        let mut guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(ActiveThread {
            commands: tx,
            thread_id: tid,
            closing: false,
            join: Some(join),
        });
        Ok(())
    }

    /// Requests the open window to close and waits cleanly until its UI thread exits.
    pub fn close_shell() {
        let join = {
            let mut guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
            let Some(active) = guard.as_mut() else {
                return;
            };
            active.closing = true;
            send_inner(active, WindowCommand::Close);
            active.join.take()
        };
        if let Some(join) = join {
            if join.thread().id() != std::thread::current().id() {
                let _ = join.join();
            }
        }
    }

    /// Opens the modal file picker on the main window thread when open (so
    /// modality and STA COM are on the owning thread), else ownerless.
    pub fn pick_audio_file(language: &str) -> Option<PathBuf> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let sent = {
            let guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(active) = guard.as_ref().filter(|t| !t.closing) {
                send_inner(
                    active,
                    WindowCommand::PickAudioFile {
                        language: language.to_string(),
                        reply: reply_tx,
                    },
                )
            } else {
                false
            }
        };
        if sent {
            reply_rx.recv().ok().flatten()
        } else {
            file_dialog::pick_audio_file(None, language)
        }
    }

    fn mark_closing(tid: u32) {
        let mut guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(active) = guard.as_mut().filter(|t| t.thread_id == tid) {
            active.closing = true;
        }
    }

    fn send_inner(active: &ActiveThread, cmd: WindowCommand) -> bool {
        if active.commands.send(cmd).is_ok() {
            use windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
            unsafe {
                PostThreadMessageW(active.thread_id, platform::WM_WAKE, 0, 0);
            }
            true
        } else {
            false
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod host {
    use std::path::PathBuf;

    pub fn is_open() -> bool {
        false
    }

    pub fn open_shell() -> Result<(), String> {
        Ok(())
    }

    pub fn close_shell() {}

    pub fn pick_audio_file(_language: &str) -> Option<PathBuf> {
        None
    }
}

pub use host::{close_shell, is_open, open_shell, pick_audio_file};

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    /// Compiles and renders `MainShell` offscreen via `NativeMainWindow` to
    /// prove that embedded `.ttf` fonts (`Inter`, `Source Serif 4`), SVG brand
    /// logo, Lucide icons, and Twemoji flags load and paint cleanly.
    #[test]
    fn main_shell_renders_custom_fonts_and_svgs_offscreen() {
        let rendered = std::thread::spawn(|| {
            platform::install().expect("install MainPlatform");
            let shell = ui::MainShell::new().expect("create MainShell");
            let win = platform::current().expect("current NativeMainWindow");
            win.open().expect("open NativeMainWindow offscreen");
            slint::platform::update_timers_and_animations();
            win.render_sync_paint();
            let snap = win.snapshot_rgba().expect("snapshot pixels");
            win.close_immediately();
            drop(shell);
            platform::cleanup_class();
            snap
        })
        .join()
        .expect("render thread completed");

        let (w, h, rgba) = rendered;
        assert!(w >= 700 && h >= 500);
        let distinct_non_bg = rgba
            .chunks_exact(4)
            .filter(|px| px[0] != 0x26 || px[1] != 0x26 || px[2] != 0x24)
            .count();
        assert!(distinct_non_bg > 1000, "expected rendered sidebar, typography, and SVG pixels");
    }

    /// Pumps the full `typr-main-window` loop offscreen, closes via `WM_CLOSE`,
    /// verifies the thread exits cleanly (`is_open() == false`), and reopens a
    /// second instance cleanly (proving zero leaked `HICON`/class/thread locks).
    #[test]
    fn main_shell_opens_pumps_closes_and_reopens() {
        host::open_shell_inner(false).expect("first offscreen open");
        assert!(is_open());
        close_shell();
        assert!(!is_open());

        host::open_shell_inner(false).expect("reopen after close");
        assert!(is_open());
        close_shell();
        assert!(!is_open());
    }
}
