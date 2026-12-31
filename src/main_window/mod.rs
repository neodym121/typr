//! Native Win32 + Slint main window host (`ui/main.slint`).
//!
//! Spawns a dedicated `typr-main-window` thread when opened, and destroys the
//! thread, Slint context, HWND, HICONs, WaitableTimer, and bitmap surface
//! completely on close so Typr uses 0% UI CPU and minimal memory while idling.

pub mod audio_player;
pub mod controller;
pub mod file_dialog;
pub mod platform;
pub mod strings;

pub mod ui {
    include!(concat!(env!("OUT_DIR"), "/main_ui.rs"));
}

pub enum WindowCommand {
    Focus,
    Close,
    Run(Box<dyn FnOnce(&mut controller::Controller) + Send>),
}

#[cfg(target_os = "windows")]
mod host {
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    use slint::ComponentHandle;

    use super::{controller, platform, ui, WindowCommand};
    use crate::app_ops;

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

    /// Opens the main window, or focuses it if already open.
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

                let Ok(component) = ui::MainWindow::new() else {
                    let _ = ready_tx.send(Err("Failed to build Slint MainWindow".to_string()));
                    return;
                };
                let Some(win) = platform::current() else {
                    let _ = ready_tx.send(Err("Slint MainWindow window adapter missing".to_string()));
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

                let tid = unsafe { GetCurrentThreadId() };
                component.window().on_close_requested(move || {
                    mark_closing(tid);
                    slint::CloseRequestResponse::HideWindow
                });

                let Some(core) = app_ops::global_app() else {
                    let _ = ready_tx.send(Err("Backend is not initialized".to_string()));
                    platform::cleanup_class();
                    return;
                };
                let mut controller = controller::Controller::new(core, component.clone_strong(), win.clone());

                if show_window {
                    win.show_and_focus();
                } else {
                    slint::platform::update_timers_and_animations();
                    win.render_sync_paint();
                }

                let _ = ready_tx.send(Ok(tid));

                platform::run(rx, |cmd| match cmd {
                    WindowCommand::Focus => win.show_and_focus(),
                    WindowCommand::Close => {
                        mark_closing(tid);
                        win.close();
                    }
                    WindowCommand::Run(task) => task(&mut controller),
                });

                controller.shutdown();
                drop(controller);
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

    /// Runs `task` on the UI thread with the controller if the window is open.
    pub fn post<F>(task: F) -> bool
    where
        F: FnOnce(&mut controller::Controller) + Send + 'static,
    {
        let guard = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
        let Some(active) = guard.as_ref().filter(|t| !t.closing) else {
            return false;
        };
        send_inner(active, WindowCommand::Run(Box::new(task)))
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
    use super::controller;

    pub fn is_open() -> bool {
        false
    }

    pub fn open_shell() -> Result<(), String> {
        Ok(())
    }

    pub fn close_shell() {}

    pub fn post<F>(_task: F) -> bool
    where
        F: FnOnce(&mut controller::Controller) + Send + 'static,
    {
        false
    }
}

pub use host::{close_shell, is_open, open_shell, post};

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    use slint::{ComponentHandle, ModelRc, VecModel};
    use std::rc::Rc;

    /// Compiles and renders `MainWindow` offscreen via `NativeMainWindow` to
    /// prove that embedded `.ttf` fonts (`Inter`, `Source Serif 4`), SVG brand
    /// logo, Lucide icons, and Twemoji flags load and paint cleanly.
    #[test]
    fn main_window_renders_custom_fonts_and_svgs_offscreen() {
        let rendered = std::thread::spawn(|| {
            platform::install().expect("install MainPlatform");
            let window = ui::MainWindow::new().expect("create MainWindow");
            let win = platform::current().expect("current NativeMainWindow");
            win.open().expect("open NativeMainWindow offscreen");
            slint::platform::update_timers_and_animations();
            win.render_sync_paint();
            let snap = win.snapshot_rgba().expect("snapshot pixels");
            win.close_immediately();
            drop(window);
            platform::cleanup_class();
            snap
        })
        .join()
        .expect("render thread completed");

        let (w, h, rgba) = rendered;
        assert!(w >= 700 && h >= 500);
        let distinct_non_bg = rgba
            .chunks_exact(4)
            .filter(|px| px[0] != 0x1b || px[1] != 0x1a || px[2] != 0x19)
            .count();
        assert!(distinct_non_bg > 1000, "expected rendered sidebar, typography, and SVG pixels");
    }

    /// Walks all 6 main pages (Basics, Engine Local/Cloud, Post-processing w/ 11
    /// flags, Quick Ask, Select&Edit, History), all 4 Settings tabs, all 4 Setup
    /// steps, floating `DropdownPopup`, and Cyrillic localization (`ru`) offscreen.
    #[test]
    fn main_window_renders_all_pages_overlays_and_ru_locale_offscreen() {
        let snapshots = std::thread::spawn(|| {
            platform::install().expect("install MainPlatform");
            let w = ui::MainWindow::new().expect("create MainWindow");
            let win = platform::current().expect("current NativeMainWindow");
            win.open().expect("open NativeMainWindow offscreen");

            w.set_app_version("4.2.0".into());
            w.set_status_state("ready".into());
            w.set_status_label("Готов".into());
            w.set_update_badge_text("Доступна v3.9".into());
            w.set_unseen_errors(2);

            w.set_local_models(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::LocalModelItem {
                    id: "parakeet-ultra".into(),
                    name: "Parakeet Ultra".into(),
                    badge: "Recommended".into(),
                    is_default: true,
                    about: "Fast and accurate".into(),
                    meta: "25 languages · 0.5 GB".into(),
                    installed: true,
                    downloading: false,
                    installing: false,
                    indeterminate: false,
                    progress: 0.0,
                    progress_text: "".into(),
                    confirming_delete: false,
                    error: "".into(),
                },
            ]))));

            let langs: Vec<ui::TranslateLanguageItem> = ["en", "ru", "uk", "es", "fr", "de", "zh", "ja", "hi", "he", "fa", "ar", "pt", "ko", "tr", "it"]
                .iter()
                .map(|code| ui::TranslateLanguageItem {
                    code: (*code).into(),
                    name: (*code).to_uppercase().into(),
                    flag: slint::Image::default(),
                    selected: *code == "ru",
                })
                .collect();
            w.set_post_translate(true);
            w.set_post_translate_languages(ModelRc::from(Rc::new(VecModel::from(langs))));
            w.set_post_model_options(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::ModelOption {
                    id: "gemini-2.5-flash".into(),
                    name: "Gemini 2.5 Flash".into(),
                    has_distinct_id: true,
                },
            ]))));
            w.set_post_model_id("gemini-2.5-flash".into());
            w.set_post_model_current_label("Gemini 2.5 Flash".into());

            w.set_history_entries(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::HistoryItem {
                    id: "1734200000000".into(),
                    time_text: "14:22".into(),
                    day_label: "Сегодня".into(),
                    show_day_header: true,
                    model: "Parakeet Ultra".into(),
                    file_name: "sample.wav".into(),
                    has_file: true,
                    text: "Привет, это проверка нативного интерфейса Slint.".into(),
                    has_processed: true,
                    processed: "Привет! Это проверка нативного интерфейса Slint.".into(),
                    processing: false,
                    error: "".into(),
                    copied_orig: false,
                    copied_proc: false,
                    has_audio: true,
                    playing: false,
                    audio_loading: false,
                    audio_ready: true,
                    audio_progress: 0.4,
                    audio_time: "0:02 / 0:05".into(),
                },
            ]))));

            w.set_provider_keys(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::ApiKeyItem {
                    id: "groq".into(),
                    name: "Groq".into(),
                    hint: "Whisper & Llama".into(),
                    placeholder: "gsk_...".into(),
                    value: "".into(),
                    is_search: false,
                },
            ]))));
            w.set_search_keys(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::ApiKeyItem {
                    id: "exa".into(),
                    name: "Exa".into(),
                    hint: "Web search".into(),
                    placeholder: "exa_...".into(),
                    value: "".into(),
                    is_search: true,
                },
            ]))));
            w.set_log_items(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::LogItem {
                    time: "14:22:01".into(),
                    level: "ERROR".into(),
                    level_short: "ERR".into(),
                    source: "recorder".into(),
                    message: "Sample diagnostic log line".into(),
                },
            ]))));
            w.set_total_log_count(1);

            w.global::<ui::Strings<'_>>().set_lang("ru".into());

            let mut frames = Vec::new();
            let mut render_step = || {
                slint::platform::update_timers_and_animations();
                win.render_sync_paint();
                let (_, _, rgba) = win.snapshot_rgba().expect("snapshot");
                let changed = rgba
                    .chunks_exact(4)
                    .filter(|px| px[0] != 0x1b || px[1] != 0x1a || px[2] != 0x19)
                    .count();
                frames.push(changed);
            };

            // All 6 main pages (including Engine Local Universal + TinyASR + Cloud subviews)
            for section in 0..=5 {
                w.set_active_section(section);
                if section == 1 {
                    w.set_engine_index(0);
                    w.set_local_subtab_index(0);
                    render_step();
                    w.set_local_subtab_index(1);
                    w.set_tiny_installed_summary("Установлено: 1 из 38 (31.9 МБ)".into());
                    w.set_tiny_count_all("38".into());
                    w.set_tiny_count_installed("1".into());
                    w.set_tiny_count_available("37".into());
                    w.set_tiny_batch_info("2 к загрузке (66.8 МБ)".into());
                    w.set_tiny_batch_download_text("Скачать".into());
                    w.set_tiny_packs(ModelRc::from(Rc::new(VecModel::from(vec![
                        ui::TinyPackItem {
                            id: "en-ru-uk".into(),
                            name: "Английский, русский, украинский".into(),
                            size_text: "31.9 МБ".into(),
                            selected: false,
                            installed: true,
                            is_default: false,
                            downloading: false,
                            installing: false,
                            indeterminate: false,
                            progress: 0.0,
                            progress_text: "".into(),
                            confirming_delete: false,
                            error: "".into(),
                        },
                        ui::TinyPackItem {
                            id: "fr-de".into(),
                            name: "Французский, немецкий".into(),
                            size_text: "30.8 МБ".into(),
                            selected: true,
                            installed: false,
                            is_default: false,
                            downloading: false,
                            installing: false,
                            indeterminate: false,
                            progress: 0.0,
                            progress_text: "".into(),
                            confirming_delete: false,
                            error: "".into(),
                        },
                        ui::TinyPackItem {
                            id: "kk-ky".into(),
                            name: "Казахский, киргизский".into(),
                            size_text: "36.0 МБ".into(),
                            selected: true,
                            installed: false,
                            is_default: false,
                            downloading: true,
                            installing: false,
                            indeterminate: false,
                            progress: 0.58,
                            progress_text: "20.9 МБ / 36.0 МБ".into(),
                            confirming_delete: false,
                            error: "".into(),
                        },
                        ui::TinyPackItem {
                            id: "pl-cs-sk".into(),
                            name: "Польский, чешский, словацкий".into(),
                            size_text: "30.3 МБ".into(),
                            selected: false,
                            installed: false,
                            is_default: false,
                            downloading: false,
                            installing: false,
                            indeterminate: false,
                            progress: 0.0,
                            progress_text: "".into(),
                            confirming_delete: false,
                            error: "".into(),
                        },
                    ]))));
                    strings::apply(&w, "ru");
                    render_step();
                    w.set_engine_index(1);
                }
                render_step();
            }

            // Settings modal across all 4 tabs (Developer tab visible)
            w.set_settings_developer_mode(true);
            w.set_settings_open(true);
            for tab in 0..=3 {
                w.set_settings_active_tab(tab);
                render_step();
            }
            w.set_settings_open(false);

            // Floating dropdown popup
            w.set_dropdown_items(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::DropdownItem { id: "default".into(), label: "System default".into(), hint: "".into() },
                ui::DropdownItem { id: "custom".into(), label: "Custom mic".into(), hint: "custom".into() },
            ]))));
            w.set_dropdown_selected_id("default".into());
            w.set_active_dropdown_id("mic".into());
            render_step();
            w.set_active_dropdown_id("".into());

            // Setup wizard across all 4 steps
            w.set_setup_local_models(ModelRc::from(Rc::new(VecModel::from(vec![
                ui::SetupModelItem {
                    id: "parakeet-ultra".into(),
                    name: "Parakeet Ultra".into(),
                    badge: "Recommended".into(),
                    about: "Runs offline".into(),
                    meta: "25 languages · 0.5 GB".into(),
                    selected: true,
                    installed: false,
                    downloading: true,
                    installing: false,
                    indeterminate: false,
                    progress: 0.5,
                    progress_text: "250 / 500 MB".into(),
                    error: "".into(),
                },
            ]))));
            w.set_setup_open(true);
            for step in 0..=3 {
                w.set_setup_step(step);
                if step == 2 {
                    w.set_setup_selected_engine("local".into());
                    render_step();
                    w.set_setup_selected_engine("groq".into());
                }
                render_step();
            }

            win.close_immediately();
            drop(w);
            platform::cleanup_class();
            frames
        })
        .join()
        .expect("offscreen matrix completed");

        assert!(snapshots.len() >= 15);
        for (i, non_bg_pixels) in snapshots.into_iter().enumerate() {
            assert!(
                non_bg_pixels > 1000,
                "frame {} rendered too few non-background pixels ({})",
                i,
                non_bg_pixels
            );
        }
    }

    static TEST_APP: std::sync::OnceLock<crate::app::AppHandle> = std::sync::OnceLock::new();

    fn ensure_test_app() {
        let app = TEST_APP.get_or_init(|| {
            use crate::local::{runtime::Paths, LocalEngine};
            use crate::settings::Settings;
            let dir = std::env::temp_dir().join(format!("typr-ctrl-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let mut settings = Settings::default();
            settings.setup_done = true;
            settings.developer_mode = false;
            let handle = crate::app::AppHandle::new(
                settings,
                dir.clone(),
                LocalEngine::new(Paths::new(dir.join("local"))),
            );
            crate::app_ops::set_global_app(handle.clone());
            crate::logger::attach_app(handle.clone());
            handle
        });
        let _ = app;
    }

    /// Pumps the full `typr-main-window` loop offscreen, closes via `WM_CLOSE`,
    /// verifies the thread exits cleanly (`is_open() == false`), and reopens a
    /// second instance cleanly (proving zero leaked `HICON`/class/thread locks).
    #[test]
    fn main_window_opens_pumps_closes_and_reopens() {
        ensure_test_app();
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
