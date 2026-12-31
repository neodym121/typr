//! Native application orchestration: settings application, hotkeys, tray
//! actions, recording control and backend operations shared by the Slint
//! main window and the startup code.

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::app::{self, AppEvent, AppHandle, LastDictation, UpdateDownload};
use crate::keyboard::{self, HotkeyKeys};
use crate::local::LocalStatus;
use crate::logger::{self, LogEntry};
use crate::postprocess::{self, ModelInfo};
use crate::recorder::{self, Outcome, Purpose, RecordingState};
use crate::settings::{Engine, NoThinkMode, PostProvider, RecordingMode, Settings};
use crate::updates::{self, UpdateInfo};
use crate::{
    ask, audio, autostart, cleanup, escape_key, fullscreen, history, hotkey_combo, i18n, links,
    modifier_hotkey, mouse, overlay, paste, sounds, tray,
};

/// First check a little after startup, then this often
const UPDATE_CHECK_DELAY: Duration = Duration::from_secs(15);
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

static GLOBAL_APP: OnceLock<AppHandle> = OnceLock::new();
static TRAY: Mutex<Option<tray::TrayHandle>> = Mutex::new(None);

pub fn set_global_app(app: AppHandle) {
    let _ = GLOBAL_APP.set(app);
}

pub fn global_app() -> Option<AppHandle> {
    GLOBAL_APP.get().cloned()
}

pub fn start_tray(app: &AppHandle) -> Result<(), String> {
    let tray_app = app.clone();
    let handle = tray::start(app, move |action| match action {
        tray::TrayAction::Open => {
            log::debug!("Tray open triggered, showing the main window");
            show_main_window();
        }
        tray::TrayAction::PasteLast => paste_last_dictation(&tray_app),
        tray::TrayAction::SwitchEngine(engine) => set_engine_from_tray(&tray_app, engine),
        tray::TrayAction::ToggleHotkey => {
            let enabled = !tray_app.is_hotkey_enabled();
            set_hotkey_enabled(&tray_app, enabled);
        }
        tray::TrayAction::OpenUpdate => start_update_install(&tray_app),
        tray::TrayAction::Exit => {
            log::info!("Tray Exit clicked, terminating application");
            shutdown_tray();
            std::process::exit(0);
        }
    })?;
    *TRAY.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
    Ok(())
}

pub fn shutdown_tray() {
    if let Some(handle) = TRAY.lock().unwrap_or_else(|p| p.into_inner()).take() {
        handle.shutdown();
    }
}

pub fn refresh_tray(app: &AppHandle) {
    let handle = TRAY.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let Some(handle) = handle {
        handle.refresh(app);
    }
}

/// Keeps the tray menu in step with settings, engine switches, updates and
/// hotkey state even while the main window is closed.
pub fn install_event_bridge(app: &AppHandle) {
    let bridge_app = app.clone();
    let subscription = app.subscribe(move |event| match event {
        AppEvent::HotkeyEnabled(_)
        | AppEvent::EngineChanged(_)
        | AppEvent::UpdateAvailable(_)
        | AppEvent::TrayChanged => refresh_tray(&bridge_app),
        _ => {}
    });
    // The subscription lives for the whole process.
    std::mem::forget(subscription);
}

pub fn show_main_window() {
    if let Err(e) = crate::main_window::open_shell() {
        log::error!("Failed to open the main window: {}", e);
    }
}

pub fn on_second_instance() {
    log::info!("Second instance launched, focusing the existing window");
    show_main_window();
}

/// Turns global hotkey listening on or off (tray menu).
pub fn set_hotkey_enabled(app: &AppHandle, enabled: bool) {
    app.set_hotkey_enabled_flag(enabled);

    if enabled {
        if let Err(e) = register_hotkeys(app, &app.settings()) {
            log::error!("Failed to turn the hotkeys back on: {}", e);
        } else {
            log::info!("Hotkeys turned on from the tray");
        }
    } else {
        unregister_hotkeys();
        app.set_ptt_held(false);
        // Never paste into whatever is focused now (e.g. a game)
        cancel_recording(app);
        log::info!("Hotkey turned off from the tray, shortcuts are ignored until it is back on");
    }

    sync_overlay(app);
    refresh_tray(app);
    app.emit(AppEvent::HotkeyEnabled(enabled));
}

/// The recording indicator may appear only while it is switched on in General
/// and the hotkey is on (nothing pops up over games while it's off in the tray).
pub fn sync_overlay(app: &AppHandle) {
    let allowed = app.is_hotkey_enabled() && app.settings().show_indicator;
    overlay::set_enabled(allowed);
}

/// Applies settings saved from anywhere (the window or the tray): saves
/// them, logs what changed and updates everything that depends on them.
pub fn apply_settings(app: &AppHandle, settings: Settings) -> Result<(), String> {
    let old = app.settings();
    // While the hotkeys are off (tray), the new ones are registered when they're turned back on
    let hotkeys_changed = settings.hotkey != old.hotkey
        || settings.ask_hotkey != old.ask_hotkey
        // A hotkey of modifiers alone reports presses or releases depending on it
        || settings.recording_mode != old.recording_mode
        || settings.quick_ask.enabled != old.quick_ask.enabled
        || settings.select_edit_hotkey != old.select_edit_hotkey
        || settings.select_edit.enabled != old.select_edit.enabled
        || settings.post_process_hotkey != old.post_process_hotkey
        || settings.post_process.enabled != old.post_process.enabled
        || settings.post_process.work_on_hotkey != old.post_process.work_on_hotkey;
    if hotkeys_changed && app.is_hotkey_enabled() {
        if let Err(e) = register_hotkeys(app, &settings) {
            log::error!("Failed to register the new hotkeys: {}", e);
            let _ = register_hotkeys(app, &old);
            return Err(e);
        }
    }
    if let Err(e) = settings.save(app.config_dir()) {
        log::error!("Failed to save settings: {}", e);
        return Err(e);
    }

    if settings.developer_mode != old.developer_mode {
        logger::set_enabled(settings.developer_mode);
        if settings.developer_mode {
            log::info!("Developer mode enabled, logging started");
            log_environment(app.config_dir(), &settings);
        }
    }

    let changes = settings.describe_changes(&old);
    if !changes.is_empty() {
        log::info!("Settings saved: {}", changes.join("; "));
    }

    // Quick ask turned off: its window goes
    let close_ask_window = ask::is_open() && old.quick_ask.enabled && !settings.quick_ask.enabled;
    let save_chat_changed = settings.quick_ask.save_chat != old.quick_ask.save_chat;
    let save_chat = settings.quick_ask.save_chat;
    let indicator_changed = settings.show_indicator != old.show_indicator;
    let tray_changed = settings.language != old.language || settings.engine != old.engine;
    let updates_turned_on = settings.check_updates && !old.check_updates;
    // History drops what is over the new limit
    if settings.history_limit() != old.history_limit() {
        history::set_limit(app, settings.history_limit());
    }
    app.local_engine().settings_changed(&old, &settings);
    sounds::set_enabled(settings.sounds);
    app.set_settings(settings);
    if indicator_changed {
        sync_overlay(app);
    }
    if tray_changed {
        refresh_tray(app);
    }
    if save_chat_changed {
        ask::save_chat_changed(save_chat);
    }
    if close_ask_window {
        ask::close(app);
    }
    if updates_turned_on {
        let app = app.clone();
        app::spawn(async move {
            let _ = run_update_check(&app).await;
        });
    }
    Ok(())
}

/// Engine chosen in the tray menu. The window follows through `engine-changed`.
pub fn set_engine_from_tray(app: &AppHandle, engine: Engine) {
    let mut settings = app.settings();
    if settings.engine != engine {
        log::info!("Engine switched to {} from the tray", engine.label());
        settings.engine = engine;
        if let Err(e) = apply_settings(app, settings) {
            log::error!("Failed to switch the engine: {}", e);
        }
    }
    refresh_tray(app);
    let current = app.settings().engine;
    app.emit(AppEvent::EngineChanged(current));
}

/// Pastes the last dictation again, into the window it went to. If that
/// window is gone, the text is put on the clipboard instead.
pub fn paste_last_dictation(app: &AppHandle) {
    if app.recorder().state() != RecordingState::Ready {
        log::info!("Paste last dictation ignored: a dictation is running");
        return;
    }
    let Some(last) = app.last_dictation() else {
        return;
    };
    // Off the event loop: the paste waits for the window and the clipboard
    std::thread::spawn(move || {
        if paste::focus_window(last.window) {
            // Let the window take the focus back from the tray menu
            std::thread::sleep(Duration::from_millis(150));
            match paste::paste_text(&last.text) {
                Ok(()) => log::info!("Last dictation pasted again"),
                Err(e) => log::error!("Failed to paste the last dictation: {}", e),
            }
        } else {
            match paste::copy_text(&last.text) {
                Ok(()) => log::info!(
                    "The window of the last dictation is gone; its text is on the clipboard"
                ),
                Err(e) => log::error!("Failed to copy the last dictation: {}", e),
            }
        }
    });
}

/// Looks for a newer release, remembers it and tells the window and the tray.
pub async fn run_update_check(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    let result = updates::check().await;
    match &result {
        Ok(update) => {
            app.set_update_info(update.clone());
            if update.is_none() && !app.is_update_busy() {
                app.set_update_download(None);
            }
            app.emit(AppEvent::UpdateAvailable(update.clone()));
            refresh_tray(app);
        }
        Err(e) => log::warn!("{}", e),
    }
    result
}

/// Downloads the newer release's installer, then closes Typr so the installer
/// can replace it and start the new version. Without an installer asset (an
/// older release), falls back to opening the release page in the browser.
pub fn start_update_install(app: &AppHandle) {
    let Some(update) = app.update_info() else {
        return;
    };
    if update.installer_url.is_none() {
        if let Err(e) = links::open(&update.url) {
            log::error!("Failed to open the release page: {}", e);
        }
        return;
    }
    if !app.try_start_update() {
        return;
    }
    log::info!("Downloading Typr {} update", update.version);
    app.set_update_download(Some(UpdateDownload::Downloading {
        downloaded: 0,
        total: update.installer_size,
    }));
    app.emit(AppEvent::UpdateDownload(app.update_download()));
    let task_app = app.clone();
    app::spawn(async move {
        let mut last_emit = std::time::Instant::now();
        let mut last_percent = u64::MAX;
        let progress_app = task_app.clone();
        let result = updates::download_installer(&update, move |downloaded, total| {
            let percent = total
                .filter(|total| *total > 0)
                .map(|total| (downloaded.saturating_mul(100) / total).min(100))
                .unwrap_or(0);
            let finished = total.is_some_and(|total| downloaded >= total);
            let now = std::time::Instant::now();
            if percent != last_percent
                || finished
                || now.duration_since(last_emit) >= Duration::from_millis(150)
            {
                last_percent = percent;
                last_emit = now;
                let state = UpdateDownload::Downloading { downloaded, total };
                progress_app.set_update_download(Some(state.clone()));
                progress_app.emit(AppEvent::UpdateDownload(Some(state)));
            }
        })
        .await;
        match result {
            Ok(path) => {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                log::info!("Typr {} update downloaded ({} bytes)", update.version, size);
                task_app.set_update_download(Some(UpdateDownload::Installing));
                task_app.emit(AppEvent::UpdateDownload(task_app.update_download()));
                match updates::launch_installer(&path) {
                    Ok(()) => {
                        log::info!("Update installer started, closing Typr for the update");
                        shutdown_tray();
                        std::process::exit(0);
                    }
                    Err(e) => {
                        log::error!("Failed to start the update installer: {}", e);
                        task_app.set_update_download(Some(UpdateDownload::Failed(e)));
                        task_app.finish_update();
                        task_app.emit(AppEvent::UpdateDownload(task_app.update_download()));
                    }
                }
            }
            Err(e) => {
                log::warn!("Update download failed: {}", e);
                task_app.set_update_download(Some(UpdateDownload::Failed(e)));
                task_app.finish_update();
                task_app.emit(AppEvent::UpdateDownload(task_app.update_download()));
            }
        }
    });
}

pub fn start_update_checks(app: &AppHandle) {
    let app = app.clone();
    app::spawn(async move {
        tokio::time::sleep(UPDATE_CHECK_DELAY).await;
        loop {
            let enabled = app.settings().check_updates;
            if enabled {
                let _ = run_update_check(&app).await;
            }
            tokio::time::sleep(UPDATE_CHECK_INTERVAL).await;
        }
    });
}

pub fn config_dir() -> std::path::PathBuf {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("TYPR_CONFIG_DIR") {
        return dir.into();
    }
    dirs::config_dir()
        .unwrap_or_default()
        .join("com.typr.app")
}

pub fn log_environment(config_dir: &Path, settings: &Settings) {
    log::info!(
        "Typr v{} on {} ({})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    log::info!("Config folder: {}", config_dir.display());
    log::info!("Settings: {}", settings.summary());
}

// ── Model lists and tests ───────────────────────────────────

/// Models of a language model provider, for Post-processing, Quick Ask or
/// Select&Edit. `api_key` is the key in the window, which may not be saved
/// yet; without it the saved one is used.
pub async fn list_models_for(
    app: &AppHandle,
    provider: PostProvider,
    api_key: Option<String>,
) -> Result<Vec<ModelInfo>, String> {
    let api_key = api_key
        .filter(|key| !key.trim().is_empty())
        .unwrap_or_else(|| app.settings().api_keys.model(provider).to_string());
    postprocess::list_models(provider, &api_key).await.map_err(|e| {
        log::warn!("Could not load post-processing models: {}", e);
        e
    })
}

pub async fn test_no_think(
    provider: PostProvider,
    api_key: &str,
    model: &str,
    sub_provider: &str,
    mode: NoThinkMode,
) -> Result<bool, String> {
    let messages = [ask::stream::ChatMessage {
        role: ask::stream::Role::User,
        content: "What is 237 × 481? Reply with only the number.".to_string(),
    }];
    let reasoning = match mode {
        NoThinkMode::None => ask::stream::Reasoning::None,
        NoThinkMode::Low => ask::stream::Reasoning::Low,
        NoThinkMode::Disabled => ask::stream::Reasoning::Disabled,
    };
    let request = ask::stream::Request {
        provider,
        api_key,
        model,
        sub_provider,
        system: "Answer the arithmetic question.",
        messages: &messages,
        tools: ask::stream::Tools::Off,
        reasoning: Some(reasoning),
        exchange: &[],
    };
    let reasoning = ask::stream::test_no_think(&request).await.map_err(|e| {
        log::warn!("NoThink test failed: {}", e);
        e
    })?;
    log::info!(
        "NoThink test with {} (model {}, parameter {}): reasoning {}",
        provider,
        model.trim(),
        mode,
        if reasoning { "detected" } else { "not detected" }
    );
    Ok(reasoning)
}

// ── History operations ──────────────────────────────────────

pub fn delete_history_entry(app: &AppHandle, id: u64) -> Vec<history::Entry> {
    let entries = history::delete(app, id);
    log::info!("History entry {} deleted, {} left", id, entries.len());
    entries
}

pub async fn postprocess_history_entry(
    app: &AppHandle,
    id: u64,
) -> Result<Vec<history::Entry>, String> {
    let settings = app.settings();
    let Some(entry) = history::entries().into_iter().find(|entry| entry.id == id) else {
        return Err("This History entry is gone".to_string());
    };
    log::info!(
        "Post-processing a History entry ({} characters)",
        entry.text.chars().count()
    );
    let processed = postprocess::process(&settings, &entry.text, None)
        .await
        .map_err(|e| {
            log::warn!("Post-processing a History entry failed: {}", e);
            e
        })?;
    history::set_processed(app, id, processed)
        .ok_or_else(|| "This History entry is gone".to_string())
}

/// Opens the folder of the History recordings in Explorer, creating it if it
/// isn't there yet.
pub fn open_history_folder() -> Result<(), String> {
    let dir = history::audio_dir().ok_or_else(|| "History isn't loaded yet".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {}", dir.display(), e))?;
    match std::process::Command::new("explorer").arg(&dir).spawn() {
        Ok(_) => {
            log::info!("Opened the recordings folder {}", dir.display());
            Ok(())
        }
        Err(e) => {
            log::warn!("Failed to open the recordings folder {}: {}", dir.display(), e);
            Err(format!("Failed to open {}: {}", dir.display(), e))
        }
    }
}

#[derive(Debug)]
pub enum UploadError {
    /// The file (or its WAV conversion) is over the limit; megabytes rounded up
    TooBig { size_mb: u64 },
    Convert(String),
    Upload(String),
}

fn needs_wav_conversion(name: &str, engine: Engine) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    (engine == Engine::Local || engine == Engine::Polza)
        && matches!(ext.as_str(), "mp3" | "mpeg" | "mpga" | "opus")
}

fn megabytes_ceil(bytes: usize) -> u64 {
    ((bytes as u64) + 1024 * 1024 - 1) / (1024 * 1024)
}

/// Reads, converts (when Local/Polza needs WAV), transcribes and stores an
/// uploaded audio file, returning the new History list.
pub async fn upload_history_file(
    app: &AppHandle,
    path: &Path,
) -> Result<Vec<history::Entry>, UploadError> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "audio".to_string());
    let settings = app.settings();
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| UploadError::Upload(format!("The file couldn't be read: {}", e)))?;
    if metadata.len() > recorder::MAX_FILE_BYTES as u64 {
        return Err(UploadError::TooBig {
            size_mb: megabytes_ceil(metadata.len() as usize),
        });
    }
    let original = tokio::fs::read(path)
        .await
        .map_err(|e| UploadError::Upload(format!("The file couldn't be read: {}", e)))?;
    let converting = needs_wav_conversion(&name, settings.engine);
    let converted_to_wav = converting;
    let bytes = if converting {
        let convert_name = name.clone();
        let input = original.clone();
        tokio::task::spawn_blocking(move || audio::convert_to_wav_16k(&convert_name, &input))
            .await
            .map_err(|e| UploadError::Convert(format!("Conversion stopped: {}", e)))?
            .map_err(UploadError::Convert)?
    } else {
        original
    };
    if bytes.len() > recorder::MAX_FILE_BYTES {
        return Err(UploadError::TooBig {
            size_mb: megabytes_ceil(bytes.len()),
        });
    }
    log::info!(
        "Uploaded file '{}' ({} KB) for transcription",
        name,
        bytes.len() / 1024
    );
    let upload_name = if converted_to_wav {
        "audio.wav".to_string()
    } else {
        name.clone()
    };
    let format = audio::format_for_file(&upload_name);
    let (text, duration) = recorder::transcribe_file(app, &settings, &upload_name, &bytes)
        .await
        .map_err(|e| {
            log::warn!("Uploaded file '{}' couldn't be transcribed: {}", name, e);
            UploadError::Upload(e)
        })?;
    let text = cleanup::cleanup_text(&text);
    if text.is_empty() {
        return Err(UploadError::Upload(format!(
            "Nothing was recognized in '{}'",
            name
        )));
    }
    let audio = history::Audio {
        bytes,
        extension: format.map_or_else(|| "wav".to_string(), |format| format.extension().to_string()),
    };
    let entry = history::Entry::uploaded(name, duration, text, history::model_label(&settings));
    Ok(history::add(app, entry, Some(audio), settings.history_limit()))
}

// ── Recording and hotkeys ───────────────────────────────────

pub fn pause_hotkeys(app: &AppHandle, paused: bool) {
    if app.swap_hotkeys_paused(paused) == paused {
        return;
    }
    if paused {
        unregister_hotkeys();
        log::debug!("Hotkeys paused while a new one is recorded");
    } else {
        resume_hotkeys(app);
    }
}

/// Listens to the hotkeys again after a pause, unless they are off in the tray.
pub fn resume_hotkeys(app: &AppHandle) {
    if !app.is_hotkey_enabled() {
        return;
    }
    if let Err(e) = register_hotkeys(app, &app.settings()) {
        log::error!("Failed to listen to the hotkeys again: {}", e);
    }
}

fn begin_recording(app: &AppHandle, purpose: Purpose) -> Result<(), String> {
    let settings = app.settings();
    let use_realtime = recorder::should_use_tiny_realtime(&settings, purpose);
    let realtime_settings = use_realtime.then_some(&settings);
    // In realtime mode install the user-mode WH_KEYBOARD_LL hook before
    // opening the microphone so held-key repeats cannot leak in while the
    // stream initializes.
    if use_realtime {
        let target_hwnd = paste::foreground_window();
        let handle = app.clone();
        if let Err(e) = escape_key::start_realtime(target_hwnd, move || cancel_recording(&handle)) {
            log::warn!("Realtime key guard unavailable (Escape won't cancel either): {}", e);
        }
    }
    if let Err(e) = app
        .recorder()
        .start(app, &settings.microphone, purpose, realtime_settings)
    {
        if use_realtime {
            escape_key::stop();
        }
        log::error!("Failed to start recording: {}", e);
        recorder::notify_error(app, &e);
        return Err(e);
    }
    // While the user speaks: the local model loads, or the connections to
    // the cloud open (TinyASR realtime loads its own pack on its worker thread)
    if settings.engine == Engine::Local && !use_realtime {
        app.local_engine().preload(
            &settings.local_model,
            &settings.local_backend,
            settings.tiny_auto_detect,
        );
    }
    recorder::warm_up_connections(&settings);
    // Quick ask: the selection is read meanwhile, it decides what this is.
    // Select&Edit: the recorder reads it, it is what the speech is about.
    // Realtime typing modifies the focused field directly, so it does not
    // start selection capture (Quick Ask follow-ups still work while open).
    if purpose == Purpose::Dictation && !use_realtime {
        ask::recording_started(&settings);
    }
    // Escape in the middle of a non-realtime recording throws it away: the
    // cancel sound plays and nothing is transcribed, pasted or kept in History
    if !use_realtime {
        let handle = app.clone();
        if let Err(e) = escape_key::start(move || cancel_recording(&handle)) {
            log::warn!("Escape won't cancel the recording: {}", e);
        } else if app.recorder().state() != RecordingState::Recording {
            // The recording ended while the hook was installing
            escape_key::stop();
        }
    } else if app.recorder().state() != RecordingState::Recording {
        escape_key::stop();
    }
    Ok(())
}

async fn finish_recording(app: &AppHandle) -> Result<String, String> {
    let keep_typing_guard = app.recorder().is_realtime_active();
    if keep_typing_guard {
        // The recording is over so Escape no longer cancels, but keep
        // swallowing physical non-modifier key-downs aimed at the target
        // window until the final in-place replacement (including any
        // post-processing) completes.
        escape_key::set_cancel_enabled(false);
    } else {
        // The recording is over: Escape is its usual self again, and it must not
        // swallow keys while the text is transcribed
        escape_key::stop();
    }
    let settings = app.settings();
    let result = app.recorder().stop_and_transcribe(app, &settings).await;
    if keep_typing_guard {
        escape_key::stop();
    }
    match result? {
        Outcome::Pasted(text) => {
            if !text.is_empty() {
                // Right after the paste the target window is still in front
                app.set_last_dictation(Some(LastDictation {
                    text: text.clone(),
                    window: paste::foreground_window(),
                }));
                refresh_tray(app);
            }
            Ok(text)
        }
        Outcome::Asked => Ok("asked".to_string()),
    }
}

/// Toggle mode (and the window's button): a press starts a recording, the
/// next one stops it. Answers "recording" or what was pasted.
pub async fn toggle(app: &AppHandle, purpose: Purpose) -> Result<String, String> {
    match app.recorder().state() {
        RecordingState::Ready => begin_recording(app, purpose).map(|()| "recording".to_string()),
        RecordingState::Recording => finish_recording(app).await,
        RecordingState::Transcribing => {
            log::warn!("Hotkey ignored: still transcribing the previous recording");
            Err("Currently transcribing, please wait".to_string())
        }
    }
}

async fn push_to_talk_pressed(app: &AppHandle, purpose: Purpose) {
    let current = app.recorder().state();
    if current != RecordingState::Ready {
        log::debug!("Push-to-talk press ignored, recorder is {:?}", current);
        return;
    }
    if begin_recording(app, purpose).is_err() {
        return;
    }
    // The key may have been released while the microphone was opening;
    // the release handler then saw no recording, so stop it here.
    if !app.is_ptt_held() {
        log::debug!("Push-to-talk key was released while the microphone was opening");
        if let Err(e) = finish_recording(app).await {
            log::debug!("Push-to-talk stop: {}", e);
        }
    }
}

async fn push_to_talk_released(app: &AppHandle) {
    if app.recorder().state() != RecordingState::Recording {
        return;
    }
    if let Err(e) = finish_recording(app).await {
        log::debug!("Push-to-talk stop: {}", e);
    }
}

/// Whether a fullscreen window should swallow the hotkeys now: the user
/// asked for that (Basics → Fullscreen apps) and some window covers a screen.
fn fullscreen_blocks(app: &AppHandle) -> bool {
    if !app.settings().ignore_fullscreen {
        return false;
    }
    fullscreen::any_window_fullscreen()
}

/// The hotkey (keys or a mouse button) went down (`pressed`) or up. The
/// dictation and Select&Edit hotkeys share the recorder; `purpose` says
/// what the recording is for.
fn on_hotkey(app: &AppHandle, pressed: bool, hotkey_keys: &HotkeyKeys, name: &str, purpose: Purpose) {
    let mode = app.settings().recording_mode;
    let push_to_talk = mode == RecordingMode::PushToTalk;
    let handle = app.clone();

    if pressed {
        log::debug!("Hotkey pressed: {} (mode: {})", name, mode);
        // A dictation starts only when nothing but the hotkey is held,
        // so pressing it by accident along with other keys (e.g. W
        // while gaming) does nothing. Stopping is never blocked.
        if app.recorder().state() == RecordingState::Ready {
            let extra = hotkey_keys.extra_keys_held();
            if !extra.is_empty() {
                log::info!("Hotkey ignored: other keys are held too ({})", extra.join(", "));
                return;
            }
            if fullscreen_blocks(app) {
                log::info!("Hotkey ignored: a window is fullscreen");
                return;
            }
        }
        if push_to_talk {
            app.set_ptt_held(true);
        }
        app::spawn(async move {
            if push_to_talk {
                push_to_talk_pressed(&handle, purpose).await;
            } else {
                match toggle(&handle, purpose).await {
                    Ok(result) => log::debug!("Toggle result: {}", result),
                    Err(e) => log::debug!("Toggle: {}", e),
                }
            }
        });
    } else {
        log::debug!("Hotkey released: {} (mode: {})", name, mode);
        if push_to_talk {
            app.set_ptt_held(false);
            app::spawn(async move {
                push_to_talk_released(&handle).await;
            });
        }
    }
}

/// The quick ask hotkey was pressed: the window opens empty, or the window
/// open closes. `keys` are checked like the dictation hotkey's: nothing else
/// may be held (a hotkey of modifiers alone checks that itself).
fn on_ask_hotkey(app: &AppHandle, keys: Option<&HotkeyKeys>, name: &str) {
    if let Some(keys) = keys {
        let extra = keys.extra_keys_held();
        if !extra.is_empty() {
            log::info!(
                "Quick ask hotkey ignored: other keys are held too ({})",
                extra.join(", ")
            );
            return;
        }
    }
    // A fullscreen app swallows the hotkey that would open the window; one
    // already open still closes
    if !ask::is_open() && fullscreen_blocks(app) {
        log::info!("Quick ask hotkey ignored: a window is fullscreen");
        return;
    }
    let settings = app.settings();
    if !settings.quick_ask.enabled {
        return;
    }
    log::debug!("Quick ask hotkey pressed: {}", name);
    let app = app.clone();
    app::spawn(async move {
        ask::toggle(&app, &settings).await;
    });
}

/// Stops listening to the hotkeys: keys, modifiers and mouse buttons alike.
pub fn unregister_hotkeys() {
    hotkey_combo::unregister_all();
    mouse::stop_all();
    modifier_hotkey::stop_all();
}

/// Throws an unfinished recording away, e.g. the hotkey was turned off or a
/// chord of modifiers was spoiled by another key: nothing is pasted after it.
pub fn cancel_recording(app: &AppHandle) {
    // A recording being cancelled no longer needs Escape (and the hook is
    // not there when it was cancelled for some other reason)
    escape_key::stop();
    if app.recorder().cancel(app) {
        ask::recording_cancelled();
        crate::transcribe_local::dictation_ended(app, &app.settings());
    }
}

/// Listens to the dictation hotkey and, with quick ask on, to its own one.
pub fn register_hotkeys(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    unregister_hotkeys();
    let dictation = register_dictation_hotkey(app, &settings.hotkey, settings.recording_mode);
    let ask = if settings.quick_ask.enabled {
        register_ask_hotkey(app, &settings.ask_hotkey, &settings.hotkey)
    } else {
        Ok(())
    };
    let select_edit = if settings.select_edit.enabled {
        register_select_edit_hotkey(
            app,
            &settings.select_edit_hotkey,
            &settings.hotkey,
            &settings.ask_hotkey,
        )
    } else {
        Ok(())
    };
    // Post-processing has its own hotkey only in the Hotkey mode
    let post_process = if settings.post_process.enabled && settings.post_process.work_on_hotkey {
        register_post_process_hotkey(
            app,
            &settings.post_process_hotkey,
            &settings.hotkey,
            &settings.ask_hotkey,
            &settings.select_edit_hotkey,
            settings.recording_mode,
        )
    } else {
        Ok(())
    };
    dictation.and(ask).and(select_edit).and(post_process)
}

/// Listens to `hotkey_str` for dictation: modifiers alone (e.g. Alt) through
/// the keyboard hook, a single mouse button (MouseMiddle, MouseBack,
/// MouseForward) through the mouse hook, or a key combination through the
/// global shortcut layer.
fn register_dictation_hotkey(
    app: &AppHandle,
    hotkey_str: &str,
    mode: RecordingMode,
) -> Result<(), String> {
    let normalized = keyboard::canonical(hotkey_str);
    let hotkey_keys = HotkeyKeys::parse(&normalized);

    if let Some(modifiers) = modifier_hotkey::Modifiers::parse_alone(&normalized) {
        use modifier_hotkey::{Signal, Trigger};
        // Push to talk needs the press itself; a toggle fires when let go,
        // so Ctrl+C or Alt+Tab never starts a dictation
        let trigger = match mode {
            RecordingMode::PushToTalk => Trigger::Hold,
            RecordingMode::Toggle => Trigger::OnRelease,
        };
        let handle = app.clone();
        let name = normalized.clone();
        modifier_hotkey::start(modifier_hotkey::Slot::Dictation, modifiers, trigger, move |signal| {
            match (trigger, signal) {
                (Trigger::Hold, Signal::Pressed) | (Trigger::OnRelease, Signal::Released) => {
                    on_hotkey(&handle, true, &hotkey_keys, &name, Purpose::Dictation)
                }
                (Trigger::Hold, Signal::Released) => {
                    on_hotkey(&handle, false, &hotkey_keys, &name, Purpose::Dictation)
                }
                (Trigger::Hold, Signal::Cancelled) => {
                    log::debug!("Hotkey cancelled: {}", name);
                    // A recording that is still opening is stopped by its
                    // press handler once it sees the key is not held
                    handle.set_ptt_held(false);
                    cancel_recording(&handle)
                }
                _ => {}
            }
        })
        .map_err(|e| format!("Failed to use {} as the hotkey: {}", normalized, e))?;
        log::info!("Hotkey of modifiers alone registered: {} ({:?})", normalized, mode);
        return Ok(());
    }

    if let Some(button) = mouse::MouseButton::parse(&normalized) {
        let handle = app.clone();
        mouse::start(mouse::Slot::Dictation, button, move |pressed| {
            on_hotkey(&handle, pressed, &hotkey_keys, button.id(), Purpose::Dictation)
        })
        .map_err(|e| format!("Failed to use {} as the hotkey: {}", button.id(), e))?;
        log::info!("Mouse button hotkey registered: {}", button.id());
        return Ok(());
    }

    log::info!("Registering global shortcut: {}", normalized);
    let handle = app.clone();
    let name = normalized.clone();
    hotkey_combo::register(hotkey_combo::Slot::Dictation, &normalized, move |pressed| {
        on_hotkey(&handle, pressed, &hotkey_keys, &name, Purpose::Dictation);
    })
    .map_err(|e| format!("Failed to register shortcut '{}': {}", normalized, e))?;

    log::info!("Global shortcut registered: {}", normalized);
    Ok(())
}

/// Listens to `hotkey_str` for Select&Edit: a key combination through the
/// global shortcut layer, or a single mouse button through the mouse hook.
/// It must differ from both the dictation and the quick ask hotkeys.
fn register_select_edit_hotkey(
    app: &AppHandle,
    hotkey_str: &str,
    dictation: &str,
    ask: &str,
) -> Result<(), String> {
    let normalized = keyboard::canonical(hotkey_str);
    if normalized.is_empty() {
        return Err("The Select&Edit hotkey isn't set".to_string());
    }
    if normalized.eq_ignore_ascii_case(&keyboard::canonical(dictation)) {
        return Err(format!("{} is already the dictation hotkey", normalized));
    }
    if normalized.eq_ignore_ascii_case(&keyboard::canonical(ask)) {
        return Err(format!("{} is already the Quick Ask hotkey", normalized));
    }
    let hotkey_keys = HotkeyKeys::parse(&normalized);

    if let Some(button) = mouse::MouseButton::parse(&normalized) {
        let handle = app.clone();
        mouse::start(mouse::Slot::SelectEdit, button, move |pressed| {
            on_hotkey(&handle, pressed, &hotkey_keys, button.id(), Purpose::SelectEdit)
        })
        .map_err(|e| format!("Failed to use {} as the Select&Edit hotkey: {}", button.id(), e))?;
        log::info!("Mouse button hotkey registered for Select&Edit: {}", button.id());
        return Ok(());
    }

    log::info!("Registering the Select&Edit shortcut: {}", normalized);
    let handle = app.clone();
    let name = normalized.clone();
    hotkey_combo::register(hotkey_combo::Slot::SelectEdit, &normalized, move |pressed| {
        on_hotkey(&handle, pressed, &hotkey_keys, &name, Purpose::SelectEdit);
    })
    .map_err(|e| format!("Failed to register the Select&Edit shortcut '{}': {}", normalized, e))?;

    log::info!("Select&Edit shortcut registered: {}", normalized);
    Ok(())
}

/// Listens to `hotkey_str` for post-processed dictation (Hotkey mode):
/// modifiers alone through the keyboard hook, a mouse button through the
/// mouse hook, or a key combination through the global shortcut layer. It
/// must differ from the other hotkeys.
fn register_post_process_hotkey(
    app: &AppHandle,
    hotkey_str: &str,
    dictation: &str,
    ask: &str,
    select_edit: &str,
    mode: RecordingMode,
) -> Result<(), String> {
    let normalized = keyboard::canonical(hotkey_str);
    if normalized.is_empty() {
        return Err("The post-processing hotkey isn't set".to_string());
    }
    for (other, name) in [
        (dictation, "dictation"),
        (ask, "Quick Ask"),
        (select_edit, "Select&Edit"),
    ] {
        if normalized.eq_ignore_ascii_case(&keyboard::canonical(other)) {
            return Err(format!("{} is already the {} hotkey", normalized, name));
        }
    }
    let hotkey_keys = HotkeyKeys::parse(&normalized);

    if let Some(modifiers) = modifier_hotkey::Modifiers::parse_alone(&normalized) {
        use modifier_hotkey::{Signal, Trigger};
        let trigger = match mode {
            RecordingMode::PushToTalk => Trigger::Hold,
            RecordingMode::Toggle => Trigger::OnRelease,
        };
        let handle = app.clone();
        let name = normalized.clone();
        modifier_hotkey::start(modifier_hotkey::Slot::PostProcess, modifiers, trigger, move |signal| {
            match (trigger, signal) {
                (Trigger::Hold, Signal::Pressed) | (Trigger::OnRelease, Signal::Released) => {
                    on_hotkey(&handle, true, &hotkey_keys, &name, Purpose::PostProcess)
                }
                (Trigger::Hold, Signal::Released) => {
                    on_hotkey(&handle, false, &hotkey_keys, &name, Purpose::PostProcess)
                }
                (Trigger::Hold, Signal::Cancelled) => {
                    log::debug!("Hotkey cancelled: {}", name);
                    handle.set_ptt_held(false);
                    cancel_recording(&handle)
                }
                _ => {}
            }
        })
        .map_err(|e| format!("Failed to use {} as the post-processing hotkey: {}", normalized, e))?;
        log::info!(
            "Post-processing hotkey of modifiers alone registered: {} ({:?})",
            normalized,
            mode
        );
        return Ok(());
    }

    if let Some(button) = mouse::MouseButton::parse(&normalized) {
        let handle = app.clone();
        mouse::start(mouse::Slot::PostProcess, button, move |pressed| {
            on_hotkey(
                &handle,
                pressed,
                &hotkey_keys,
                button.id(),
                Purpose::PostProcess,
            )
        })
        .map_err(|e| format!("Failed to use {} as the post-processing hotkey: {}", button.id(), e))?;
        log::info!("Post-processing mouse hotkey registered: {}", button.id());
        return Ok(());
    }

    log::info!("Registering the post-processing shortcut: {}", normalized);
    let handle = app.clone();
    let name = normalized.clone();
    hotkey_combo::register(hotkey_combo::Slot::PostProcess, &normalized, move |pressed| {
        on_hotkey(&handle, pressed, &hotkey_keys, &name, Purpose::PostProcess);
    })
    .map_err(|e| {
        format!(
            "Failed to register the post-processing shortcut '{}': {}",
            normalized, e
        )
    })?;
    log::info!("Post-processing shortcut registered: {}", normalized);
    Ok(())
}

/// Listens to `hotkey_str` for the quick ask window: modifiers alone (e.g.
/// Ctrl+Alt) through a keyboard hook, a mouse button through the mouse hook,
/// or a key combination through the global shortcut layer. It must differ
/// from the dictation hotkey.
fn register_ask_hotkey(app: &AppHandle, hotkey_str: &str, dictation: &str) -> Result<(), String> {
    let normalized = keyboard::canonical(hotkey_str);
    if normalized.is_empty() {
        return Err("The quick ask hotkey isn't set".to_string());
    }
    if normalized.eq_ignore_ascii_case(&keyboard::canonical(dictation)) {
        return Err(format!("{} is already the dictation hotkey", normalized));
    }
    let keys = HotkeyKeys::parse(&normalized);

    if let Some(modifiers) = modifier_hotkey::Modifiers::parse(&normalized) {
        let handle = app.clone();
        let name = normalized.clone();
        let handler = move |signal| {
            if signal == modifier_hotkey::Signal::Released {
                on_ask_hotkey(&handle, None, &name);
            }
        };
        modifier_hotkey::start(
            modifier_hotkey::Slot::Ask,
            modifiers,
            modifier_hotkey::Trigger::OnRelease,
            handler,
        )
        .map_err(|e| format!("Failed to use {} as the quick ask hotkey: {}", normalized, e))?;
        log::info!("Quick ask hotkey registered: {} (modifiers alone)", normalized);
        return Ok(());
    }

    if let Some(button) = mouse::MouseButton::parse(&normalized) {
        let handle = app.clone();
        mouse::start(mouse::Slot::Ask, button, move |pressed| {
            if pressed {
                on_ask_hotkey(&handle, Some(&keys), button.id());
            }
        })
        .map_err(|e| format!("Failed to use {} as the quick ask hotkey: {}", button.id(), e))?;
        log::info!("Quick ask hotkey registered: {}", button.id());
        return Ok(());
    }

    let handle = app.clone();
    let name = normalized.clone();
    hotkey_combo::register(hotkey_combo::Slot::Ask, &normalized, move |pressed| {
        if pressed {
            on_ask_hotkey(&handle, Some(&keys), &name);
        }
    })
    .map_err(|e| format!("Failed to register the quick ask shortcut '{}': {}", normalized, e))?;
    log::info!("Quick ask hotkey registered: {}", normalized);
    Ok(())
}

// Re-export a few status helpers the UI uses at startup.
pub fn local_status(app: &AppHandle) -> LocalStatus {
    app.local_engine().status()
}

pub fn logs() -> Vec<LogEntry> {
    logger::entries()
}

pub fn clear_logs() {
    logger::clear();
}

pub fn system_language() -> String {
    i18n::system_language().to_string()
}

pub fn autostart_enabled() -> bool {
    autostart::is_enabled()
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    autostart::set_enabled(enabled)
}

pub fn audio_devices() -> Vec<audio::MicDevice> {
    let devices = audio::list_microphones();
    let names: Vec<&str> = devices.iter().map(|device| device.name.as_str()).collect();
    log::debug!("Input devices ({}): {}", names.len(), names.join(", "));
    devices
}

pub fn toggle_recording_result(app: &AppHandle) -> impl std::future::Future<Output = Result<String, String>> {
    // Simple future wrapper for the window's own start/stop control.
    let app = app.clone();
    async move { toggle(&app, Purpose::Dictation).await }
}

pub fn open_link(url: &str) -> Result<(), String> {
    links::open(url)
}

pub fn set_log_enabled(enabled: bool) {
    logger::set_enabled(enabled);
}

pub fn check_for_updates(app: &AppHandle) -> impl std::future::Future<Output = Result<Option<UpdateInfo>, String>> {
    let app = app.clone();
    async move { run_update_check(&app).await }
}
