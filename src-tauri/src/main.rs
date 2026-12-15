#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tauri::{Emitter, Manager, State, WebviewWindowBuilder};

use typr_lib::app::{self, AppEvent, AppHandle as CoreApp, LastDictation};
use typr_lib::keyboard::{self, HotkeyKeys};
use typr_lib::local::{runtime::Paths as LocalPaths, LocalEngine, LocalStatus};
use typr_lib::logger::{self, LogEntry};
use typr_lib::postprocess::{self, ModelInfo};
use typr_lib::recorder::{self, Outcome, Purpose, RecordingState};
use typr_lib::settings::{Engine, NoThinkMode, PostProvider, RecordingMode, Settings};
use typr_lib::updates::{self, UpdateInfo};
use typr_lib::{
    ask, audio, autostart, cleanup, escape_key, fullscreen, history, hotkey_combo, i18n, links,
    modifier_hotkey, mouse, overlay, paste, single_instance, sounds, tray,
};

/// First check a little after startup, then this often
const UPDATE_CHECK_DELAY: Duration = Duration::from_secs(15);
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

/// Holds the backend AppHandle for Tauri's managed state (temporary bridge until
/// the main window moves to Slint).
struct CoreState(CoreApp);

/// Native tray handle kept in Tauri state until exit.
struct TrayState(tray::TrayHandle);

/// Lets the early single-instance hook focus the Tauri window once setup runs.
static TAURI_APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// Set while the main window is being re-created, so two quick tray clicks
/// don't try to build it twice
static OPENING_MAIN_WINDOW: AtomicBool = AtomicBool::new(false);

fn core_app(app: &tauri::AppHandle) -> &CoreApp {
    &app.state::<CoreState>().inner().0
}

fn refresh_tray(app: &tauri::AppHandle) {
    if let Some(tray_state) = app.try_state::<TrayState>() {
        tray_state.0.refresh(core_app(app));
    }
}

/// Where config.json lives: `%APPDATA%\com.typr.app`. Development builds
/// take `TYPR_CONFIG_DIR` instead when it is set, so they can keep their
/// settings apart from the installed Typr.
fn config_dir() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("TYPR_CONFIG_DIR") {
        return dir.into();
    }
    dirs::config_dir().unwrap_or_default().join("com.typr.app")
}

fn log_environment(config_dir: &Path, settings: &Settings) {
    log::info!(
        "Typr v{} on {} ({})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    log::info!("Config folder: {}", config_dir.display());
    log::info!("Settings: {}", settings.summary());
}

/// Builds the main window from tauri.conf.json. It isn't created at startup
/// by Tauri ("create": false): a start with Windows goes straight to the tray.
fn build_main_window(app: &tauri::AppHandle) {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .cloned();
    match config {
        Some(config) => {
            log::info!("Opening the main window");
            let built = WebviewWindowBuilder::from_config(app, &config).and_then(|builder| builder.build());
            match built {
                Ok(window) => {
                    #[cfg(windows)]
                    tint_window_border(&window);
                    let _ = window.set_focus();
                }
                Err(e) => log::error!("Failed to open the main window: {}", e),
            }
        }
        None => log::error!("Main window is missing from tauri.conf.json"),
    }
}

/// The main window has no system frame, yet Windows 11 still draws its 1 px
/// border, in the accent colour when that is on for title bars. Paint it the
/// app's own grey (--surface-raised) instead.
#[cfg(windows)]
fn tint_window_border(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR};

    const BORDER: u32 = 0x003a_3d3d; // #3d3d3a as COLORREF (0x00BBGGRR)
    if let Ok(hwnd) = window.hwnd() {
        // Windows 10 has no border colour: the call fails and nothing changes
        unsafe {
            DwmSetWindowAttribute(hwnd.0, DWMWA_BORDER_COLOR as u32, &BORDER as *const u32 as *const _, 4);
        }
    }
}

/// Focuses the main window, re-creating it if it was closed. Closing destroys
/// the window together with its WebView, so Typr idles in the tray without a
/// browser process.
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }

    if OPENING_MAIN_WINDOW.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    // Building a window inside an event handler deadlocks on Windows, so use a thread
    std::thread::spawn(move || {
        build_main_window(&app);
        OPENING_MAIN_WINDOW.store(false, Ordering::SeqCst);
    });
}

/// Turns global hotkey listening on or off (tray menu).
fn set_hotkey_enabled(app: &tauri::AppHandle, enabled: bool) {
    let core = core_app(app);
    core.set_hotkey_enabled_flag(enabled);

    if enabled {
        if let Err(e) = register_hotkeys(app, &core.settings()) {
            log::error!("Failed to turn the hotkeys back on: {}", e);
        } else {
            log::info!("Hotkeys turned on from the tray");
        }
    } else {
        unregister_hotkeys();
        core.set_ptt_held(false);
        // Never paste into whatever is focused now (e.g. a game)
        cancel_recording(app);
        log::info!("Hotkey turned off from the tray, shortcuts are ignored until it is back on");
    }

    sync_overlay(app);
    refresh_tray(app);
    core.emit(AppEvent::HotkeyEnabled(enabled));
}

/// The recording indicator may appear only while it is switched on in General
/// and the hotkey is on (nothing pops up over games while it's off in the tray).
fn sync_overlay(app: &tauri::AppHandle) {
    let core = core_app(app);
    let allowed = core.is_hotkey_enabled() && core.settings().show_indicator;
    overlay::set_enabled(allowed);
}

/// Applies settings saved from anywhere (the window or the tray): saves
/// them, logs what changed and updates everything that depends on them.
fn apply_settings(app: &tauri::AppHandle, settings: Settings) -> Result<(), String> {
    let core = core_app(app);
    let old = core.settings();
    // While the hotkeys are off (tray), the new ones are registered when they're turned back on
    let hotkeys_changed = settings.hotkey != old.hotkey
        || settings.ask_hotkey != old.ask_hotkey
        // A hotkey of modifiers alone reports presses or releases depending on it
        || settings.recording_mode != old.recording_mode
        || settings.quick_ask.enabled != old.quick_ask.enabled
        || settings.select_edit_hotkey != old.select_edit_hotkey
        || settings.select_edit.enabled != old.select_edit.enabled;
    if hotkeys_changed && core.is_hotkey_enabled() {
        if let Err(e) = register_hotkeys(app, &settings) {
            log::error!("Failed to register the new hotkeys: {}", e);
            let _ = register_hotkeys(app, &old);
            return Err(e);
        }
    }
    if let Err(e) = settings.save(core.config_dir()) {
        log::error!("Failed to save settings: {}", e);
        return Err(e);
    }

    if settings.developer_mode != old.developer_mode {
        logger::set_enabled(settings.developer_mode);
        if settings.developer_mode {
            log::info!("Developer mode enabled, logging started");
            log_environment(core.config_dir(), &settings);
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
    let new_position = (settings.indicator_position != old.indicator_position).then_some(settings.indicator_position);
    let tray_changed = settings.language != old.language || settings.engine != old.engine;
    let updates_turned_on = settings.check_updates && !old.check_updates;
    // History drops what is over the new limit
    if settings.history_limit() != old.history_limit() {
        history::set_limit(core, settings.history_limit());
    }
    core.local_engine().settings_changed(&old, &settings);
    sounds::set_enabled(settings.sounds);
    core.set_settings(settings);
    if indicator_changed {
        sync_overlay(app);
    }
    if let Some(position) = new_position {
        overlay::set_position(position);
    }
    if tray_changed {
        refresh_tray(app);
    }
    if save_chat_changed {
        ask::save_chat_changed(save_chat);
    }
    if close_ask_window {
        ask::close(core);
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
fn set_engine_from_tray(app: &tauri::AppHandle, engine: Engine) {
    let core = core_app(app);
    let mut settings = core.settings();
    if settings.engine != engine {
        log::info!("Engine switched to {} from the tray", engine.label());
        settings.engine = engine;
        if let Err(e) = apply_settings(app, settings) {
            log::error!("Failed to switch the engine: {}", e);
        }
    }
    refresh_tray(app);
    let current = core.settings().engine;
    core.emit(AppEvent::EngineChanged(current));
}

/// Pastes the last dictation again, into the window it went to. If that
/// window is gone, the text is put on the clipboard instead.
fn paste_last_dictation(app: &tauri::AppHandle) {
    let core = core_app(app);
    if core.recorder().state() != RecordingState::Ready {
        log::info!("Paste last dictation ignored: a dictation is running");
        return;
    }
    let Some(last) = core.last_dictation() else {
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
                Ok(()) => log::info!("The window of the last dictation is gone; its text is on the clipboard"),
                Err(e) => log::error!("Failed to copy the last dictation: {}", e),
            }
        }
    });
}

/// Looks for a newer release, remembers it and tells the window and the tray.
async fn run_update_check(app: &tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    let core = core_app(app);
    let result = updates::check().await;
    match &result {
        Ok(update) => {
            core.set_update_info(update.clone());
            core.emit(AppEvent::UpdateAvailable(update.clone()));
            refresh_tray(app);
        }
        Err(e) => log::warn!("{}", e),
    }
    result
}

fn start_update_checks(app: &tauri::AppHandle) {
    let app = app.clone();
    app::spawn(async move {
        tokio::time::sleep(UPDATE_CHECK_DELAY).await;
        loop {
            let enabled = core_app(&app).settings().check_updates;
            if enabled {
                let _ = run_update_check(&app).await;
            }
            tokio::time::sleep(UPDATE_CHECK_INTERVAL).await;
        }
    });
}

// ── Commands of the main window ─────────────────────

#[tauri::command]
fn get_settings(state: State<CoreState>) -> Settings {
    state.0.settings()
}

/// Every control in the window saves the whole settings object.
#[tauri::command]
fn save_settings(app: tauri::AppHandle, settings: Settings) -> Result<(), String> {
    apply_settings(&app, settings)
}

#[tauri::command]
fn list_microphones() -> Vec<audio::MicDevice> {
    let devices = audio::list_microphones();
    let names: Vec<&str> = devices.iter().map(|device| device.name.as_str()).collect();
    log::debug!("Input devices ({}): {}", names.len(), names.join(", "));
    devices
}

#[tauri::command]
fn get_recording_state(state: State<CoreState>) -> RecordingState {
    state.0.recorder().state()
}

/// The window's own start/stop, the same as a press of the toggle hotkey.
#[tauri::command]
async fn toggle_recording(app: tauri::AppHandle, state: State<'_, CoreState>) -> Result<String, String> {
    toggle(&app, &state.0, Purpose::Dictation).await
}

#[tauri::command]
fn get_hotkey_enabled(state: State<CoreState>) -> bool {
    state.0.is_hotkey_enabled()
}

/// While the window records a new hotkey, Typr's own hotkeys let the keys
/// and buttons through: a registered combination would never reach the page,
/// which would then see only its modifiers.
#[tauri::command]
fn pause_hotkeys(app: tauri::AppHandle, state: State<CoreState>, paused: bool) {
    if state.0.swap_hotkeys_paused(paused) == paused {
        return;
    }
    if paused {
        unregister_hotkeys();
        log::debug!("Hotkeys paused while a new one is recorded");
    } else {
        resume_hotkeys(&app);
    }
}

/// Listens to the hotkeys again after a pause, unless they are off in the tray.
fn resume_hotkeys(app: &tauri::AppHandle) {
    let core = core_app(app);
    if !core.is_hotkey_enabled() {
        return;
    }
    if let Err(e) = register_hotkeys(app, &core.settings()) {
        log::error!("Failed to listen to the hotkeys again: {}", e);
    }
}

/// Interface language that suits the system ("en" or "ru"), used while
/// no language is chosen in General
#[tauri::command]
fn get_system_language() -> String {
    i18n::system_language().to_string()
}

/// Models of a language model provider, for Post-processing or Quick ask.
/// `api_key` is the key in the window, which may not be saved yet; without
/// it the saved one is used.
#[tauri::command]
async fn list_postprocess_models(
    state: State<'_, CoreState>,
    provider: String,
    api_key: Option<String>,
) -> Result<Vec<ModelInfo>, String> {
    let provider = PostProvider::parse(&provider)
        .ok_or_else(|| format!("Unknown post-processing provider: {}", provider))?;
    let api_key = api_key
        .filter(|key| !key.trim().is_empty())
        .unwrap_or_else(|| state.0.settings().api_keys.model(provider).to_string());
    postprocess::list_models(provider, &api_key)
        .await
        .map_err(|e| {
            log::warn!("Could not load post-processing models: {}", e);
            e
        })
}

/// Checks the NoThink parameter with the provider, model and Polza
/// sub-provider passed from the Quick Ask or Post-processing section.
#[tauri::command]
async fn test_no_think(
    state: State<'_, CoreState>,
    provider: String,
    model: String,
    sub_provider: Option<String>,
    mode: String,
    api_key: Option<String>,
) -> Result<bool, String> {
    let provider = PostProvider::parse(&provider)
        .ok_or_else(|| format!("Unknown quick ask provider: {}", provider))?;
    let mode = NoThinkMode::parse(&mode)
        .ok_or_else(|| format!("Unknown NoThink parameter: {}", mode))?;
    let api_key = api_key
        .filter(|key| !key.trim().is_empty())
        .unwrap_or_else(|| state.0.settings().api_keys.model(provider).to_string());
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
        api_key: &api_key,
        model: &model,
        sub_provider: sub_provider.as_deref().unwrap_or(""),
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

#[tauri::command]
fn get_autostart() -> bool {
    autostart::is_enabled()
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    autostart::set_enabled(enabled)
}

/// The newer release found by the last check, if any
#[tauri::command]
fn get_update(state: State<CoreState>) -> Option<UpdateInfo> {
    state.0.update_info()
}

#[tauri::command]
async fn check_for_updates(app: tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    run_update_check(&app).await
}

/// Opens a page in the browser (release page, where to get API keys)
#[tauri::command]
fn open_link(url: String) -> Result<(), String> {
    links::open(&url)
}

// ── History ─────────────────────────────────────────

#[tauri::command]
fn get_history() -> Vec<history::Entry> {
    history::entries()
}

#[tauri::command]
fn delete_history_entry(state: State<CoreState>, id: u64) -> Vec<history::Entry> {
    let entries = history::delete(&state.0, id);
    log::info!("History entry {} deleted, {} left", id, entries.len());
    entries
}

/// The recording of an entry, base64, for playback in the window.
#[tauri::command]
fn get_history_audio(id: u64) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let Some(bytes) = history::audio(id)? else {
        return Ok(None);
    };
    Ok(Some(base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// Runs the post-processed text of an entry through the model again, with
/// the style and provider chosen in Post-processing.
#[tauri::command]
async fn postprocess_history_entry(
    state: State<'_, CoreState>,
    id: u64,
) -> Result<Vec<history::Entry>, String> {
    let settings = state.0.settings();
    let Some(entry) = history::entries().into_iter().find(|entry| entry.id == id) else {
        return Err("This History entry is gone".to_string());
    };
    log::info!("Post-processing a History entry ({} characters)", entry.text.chars().count());
    let processed = postprocess::process(&settings, &entry.text, None).await.map_err(|e| {
        log::warn!("Post-processing a History entry failed: {}", e);
        e
    })?;
    history::set_processed(&state.0, id, processed).ok_or_else(|| "This History entry is gone".to_string())
}

/// Opens the folder of the History recordings in Explorer, creating it if it
/// isn't there yet.
#[tauri::command]
async fn open_history_folder() -> Result<(), String> {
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

/// Transcribes an uploaded audio file with the engine chosen in Engine
/// settings and puts it at the top of History. `data` is the file, base64.
/// The window converts MP3/Opus to WAV for engines that need it and marks
/// that with `converted_to_wav`; the entry keeps the original file name.
#[tauri::command]
async fn transcribe_history_file(
    state: State<'_, CoreState>,
    name: String,
    data: String,
    converted_to_wav: Option<bool>,
) -> Result<Vec<history::Entry>, String> {
    use base64::Engine as _;
    let settings = state.0.settings();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|e| format!("The file couldn't be read: {}", e))?;
    log::info!("Uploaded file '{}' ({} KB) for transcription", name, bytes.len() / 1024);
    let upload_name = if converted_to_wav == Some(true) { "audio.wav" } else { name.as_str() };
    let format = audio::format_for_file(upload_name);
    let (text, duration) = recorder::transcribe_file(&state.0, &settings, upload_name, &bytes)
        .await
        .map_err(|e| {
            log::warn!("Uploaded file '{}' couldn't be transcribed: {}", name, e);
            e
        })?;
    let text = cleanup::cleanup_text(&text);
    if text.is_empty() {
        return Err(format!("Nothing was recognized in '{}'", name));
    }
    let audio = history::Audio {
        bytes,
        extension: format.map_or_else(|| "wav".to_string(), |format| format.extension().to_string()),
    };
    let entry = history::Entry::uploaded(name, duration, text, history::model_label(&settings));
    Ok(history::add(&state.0, entry, Some(audio), settings.history_limit()))
}

// ── Local recognition ───────────────────────────────

#[tauri::command]
async fn local_status(state: State<'_, CoreState>) -> Result<LocalStatus, String> {
    Ok(state.0.local_engine().status())
}

#[tauri::command]
async fn local_download_model(state: State<'_, CoreState>, id: String) -> Result<(), String> {
    state.0.local_engine().download_model(&id)
}

#[tauri::command]
async fn local_download_runtime(state: State<'_, CoreState>) -> Result<(), String> {
    state.0.local_engine().download_runtime()
}

/// `key` is "model:<id>" or "runtime"
#[tauri::command]
async fn local_cancel_download(state: State<'_, CoreState>, key: String) -> Result<(), String> {
    state.0.local_engine().cancel_download(&key);
    Ok(())
}

#[tauri::command]
async fn local_delete_model(state: State<'_, CoreState>, id: String) -> Result<(), String> {
    // Waits for a running dictation to release the model
    let engine = state.0.local_engine().clone();
    app::spawn_blocking(move || engine.delete_model(&id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn get_logs() -> Vec<LogEntry> {
    logger::entries()
}

#[tauri::command]
fn clear_logs() {
    logger::clear();
}

#[tauri::command]
fn frontend_log(level: String, message: String) {
    logger::record(logger::parse_level(&level), "ui", message);
}

fn begin_recording(app: &tauri::AppHandle, core: &CoreApp, purpose: Purpose) -> Result<(), String> {
    let settings = core.settings();
    if let Err(e) = core.recorder().start(core, &settings.microphone, purpose) {
        log::error!("Failed to start recording: {}", e);
        recorder::notify_error(core, &e);
        return Err(e);
    }
    // While the user speaks: the local model loads, or the connections to
    // the cloud open
    if settings.engine == Engine::Local {
        core.local_engine()
            .preload(&settings.local_model, &settings.local_backend);
    }
    recorder::warm_up_connections(&settings);
    // Quick ask: the selection is read meanwhile, it decides what this is.
    // Select&Edit: the recorder reads it, it is what the speech is about.
    if purpose == Purpose::Dictation {
        ask::recording_started(&settings);
    }
    // Escape in the middle of it throws the recording away: the cancel sound
    // plays and nothing is transcribed, pasted or kept in History
    let handle = app.clone();
    if let Err(e) = escape_key::start(move || cancel_recording(&handle)) {
        log::warn!("Escape won't cancel the recording: {}", e);
    } else if core.recorder().state() != RecordingState::Recording {
        // The recording ended while the hook was installing
        escape_key::stop();
    }
    Ok(())
}

async fn finish_recording(app: &tauri::AppHandle, core: &CoreApp) -> Result<String, String> {
    // The recording is over: Escape is its usual self again, and it must not
    // swallow keys while the text is transcribed
    escape_key::stop();
    let settings = core.settings();
    match core.recorder().stop_and_transcribe(core, &settings).await? {
        Outcome::Pasted(text) => {
            if !text.is_empty() {
                // Right after the paste the target window is still in front
                core.set_last_dictation(Some(LastDictation {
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
async fn toggle(app: &tauri::AppHandle, core: &CoreApp, purpose: Purpose) -> Result<String, String> {
    match core.recorder().state() {
        RecordingState::Ready => begin_recording(app, core, purpose).map(|()| "recording".to_string()),
        RecordingState::Recording => finish_recording(app, core).await,
        RecordingState::Transcribing => {
            log::warn!("Hotkey ignored: still transcribing the previous recording");
            Err("Currently transcribing, please wait".to_string())
        }
    }
}

async fn push_to_talk_pressed(app: &tauri::AppHandle, core: &CoreApp, purpose: Purpose) {
    let current = core.recorder().state();
    if current != RecordingState::Ready {
        log::debug!("Push-to-talk press ignored, recorder is {:?}", current);
        return;
    }
    if begin_recording(app, core, purpose).is_err() {
        return;
    }
    // The key may have been released while the microphone was opening;
    // the release handler then saw no recording, so stop it here.
    if !core.is_ptt_held() {
        log::debug!("Push-to-talk key was released while the microphone was opening");
        if let Err(e) = finish_recording(app, core).await {
            log::debug!("Push-to-talk stop: {}", e);
        }
    }
}

async fn push_to_talk_released(app: &tauri::AppHandle, core: &CoreApp) {
    if core.recorder().state() != RecordingState::Recording {
        return;
    }
    if let Err(e) = finish_recording(app, core).await {
        log::debug!("Push-to-talk stop: {}", e);
    }
}

/// Whether a fullscreen window should swallow the hotkeys now: the user
/// asked for that (Basics → Fullscreen apps) and some window covers a screen.
fn fullscreen_blocks(core: &CoreApp) -> bool {
    if !core.settings().ignore_fullscreen {
        return false;
    }
    fullscreen::any_window_fullscreen()
}

/// The hotkey (keys or a mouse button) went down (`pressed`) or up. The
/// dictation and Select&Edit hotkeys share the recorder; `purpose` says
/// what the recording is for.
fn on_hotkey(app: &tauri::AppHandle, pressed: bool, hotkey_keys: &HotkeyKeys, name: &str, purpose: Purpose) {
    let core = core_app(app);
    let mode = core.settings().recording_mode;
    let push_to_talk = mode == RecordingMode::PushToTalk;
    let handle = app.clone();

    if pressed {
        log::debug!("Hotkey pressed: {} (mode: {})", name, mode);
        // A dictation starts only when nothing but the hotkey is held,
        // so pressing it by accident along with other keys (e.g. W
        // while gaming) does nothing. Stopping is never blocked.
        if core.recorder().state() == RecordingState::Ready {
            let extra = hotkey_keys.extra_keys_held();
            if !extra.is_empty() {
                log::info!("Hotkey ignored: other keys are held too ({})", extra.join(", "));
                return;
            }
            if fullscreen_blocks(core) {
                log::info!("Hotkey ignored: a window is fullscreen");
                return;
            }
        }
        if push_to_talk {
            core.set_ptt_held(true);
        }
        app::spawn(async move {
            let core = core_app(&handle);
            if push_to_talk {
                push_to_talk_pressed(&handle, core, purpose).await;
            } else {
                match toggle(&handle, core, purpose).await {
                    Ok(result) => log::debug!("Toggle result: {}", result),
                    Err(e) => log::debug!("Toggle: {}", e),
                }
            }
        });
    } else {
        log::debug!("Hotkey released: {} (mode: {})", name, mode);
        if push_to_talk {
            core.set_ptt_held(false);
            app::spawn(async move {
                push_to_talk_released(&handle, core_app(&handle)).await;
            });
        }
    }
}

/// The quick ask hotkey was pressed: the window opens empty, or the window
/// open closes. `keys` are checked like the dictation hotkey's: nothing else
/// may be held (a hotkey of modifiers alone checks that itself).
fn on_ask_hotkey(app: &tauri::AppHandle, keys: Option<&HotkeyKeys>, name: &str) {
    if let Some(keys) = keys {
        let extra = keys.extra_keys_held();
        if !extra.is_empty() {
            log::info!("Quick ask hotkey ignored: other keys are held too ({})", extra.join(", "));
            return;
        }
    }
    let core = core_app(app);
    // A fullscreen app swallows the hotkey that would open the window; one
    // already open still closes
    if !ask::is_open() && fullscreen_blocks(core) {
        log::info!("Quick ask hotkey ignored: a window is fullscreen");
        return;
    }
    let settings = core.settings();
    if !settings.quick_ask.enabled {
        return;
    }
    log::debug!("Quick ask hotkey pressed: {}", name);
    let core = core.clone();
    app::spawn(async move {
        ask::toggle(&core, &settings).await;
    });
}

/// Stops listening to the hotkeys: keys, modifiers and mouse buttons alike.
fn unregister_hotkeys() {
    hotkey_combo::unregister_all();
    mouse::stop_all();
    modifier_hotkey::stop_all();
}

/// Throws an unfinished recording away, e.g. the hotkey was turned off or a
/// chord of modifiers was spoiled by another key: nothing is pasted after it.
fn cancel_recording(app: &tauri::AppHandle) {
    // A recording being cancelled no longer needs Escape (and the hook is
    // not there when it was cancelled for some other reason)
    escape_key::stop();
    let core = core_app(app);
    if core.recorder().cancel(core) {
        ask::recording_cancelled();
        typr_lib::transcribe_local::dictation_ended(core, &core.settings());
    }
}

/// Listens to the dictation hotkey and, with quick ask on, to its own one.
fn register_hotkeys(app: &tauri::AppHandle, settings: &Settings) -> Result<(), String> {
    unregister_hotkeys();
    let dictation = register_dictation_hotkey(app, &settings.hotkey, settings.recording_mode);
    let ask = if settings.quick_ask.enabled {
        register_ask_hotkey(app, &settings.ask_hotkey, &settings.hotkey)
    } else {
        Ok(())
    };
    let select_edit = if settings.select_edit.enabled {
        register_select_edit_hotkey(app, &settings.select_edit_hotkey, &settings.hotkey, &settings.ask_hotkey)
    } else {
        Ok(())
    };
    dictation.and(ask).and(select_edit)
}

/// Listens to `hotkey_str` for dictation: modifiers alone (e.g. Alt) through
/// the keyboard hook, a single mouse button (MouseMiddle, MouseBack,
/// MouseForward) through the mouse hook, or a key combination through the
/// global shortcut plugin.
fn register_dictation_hotkey(
    app: &tauri::AppHandle,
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
                    handle.state::<CoreState>().0.set_ptt_held(false);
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
/// global shortcut plugin, or a single mouse button through the mouse hook.
/// It must differ from both the dictation and the quick ask hotkeys.
fn register_select_edit_hotkey(app: &tauri::AppHandle, hotkey_str: &str, dictation: &str, ask: &str) -> Result<(), String> {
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

/// Listens to `hotkey_str` for the quick ask window: modifiers alone (e.g.
/// Ctrl+Alt) through a keyboard hook, a mouse button through the mouse hook,
/// or a key combination through the global shortcut plugin. It must differ
/// from the dictation hotkey.
fn register_ask_hotkey(app: &tauri::AppHandle, hotkey_str: &str, dictation: &str) -> Result<(), String> {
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
        modifier_hotkey::start(modifier_hotkey::Slot::Ask, modifiers, modifier_hotkey::Trigger::OnRelease, handler)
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

/// Starts the native tray icon and its context menu.
fn build_tray(app: &tauri::App, core: &CoreApp) -> Result<(), String> {
    let tray_app = app.handle().clone();
    let handle = tray::start(core, move |action| match action {
        tray::TrayAction::Open => {
            log::debug!("Tray open triggered, showing the main window");
            show_main_window(&tray_app);
        }
        tray::TrayAction::PasteLast => paste_last_dictation(&tray_app),
        tray::TrayAction::SwitchEngine(engine) => set_engine_from_tray(&tray_app, engine),
        tray::TrayAction::ToggleHotkey => {
            let enabled = !core_app(&tray_app).is_hotkey_enabled();
            set_hotkey_enabled(&tray_app, enabled);
        }
        tray::TrayAction::OpenUpdate => {
            if let Some(update) = core_app(&tray_app).update_info() {
                if let Err(e) = links::open(&update.url) {
                    log::error!("{}", e);
                }
            }
        }
        tray::TrayAction::Exit => {
            log::info!("Tray Exit clicked, terminating application");
            if let Some(tray_state) = tray_app.try_state::<TrayState>() {
                tray_state.0.shutdown();
            }
            tray_app.exit(0);
        }
    })?;
    app.manage(TrayState(handle));
    Ok(())
}

fn main() {
    // Started by Typr itself to run a local model (local/worker.rs)
    if std::env::args().nth(1).as_deref() == Some(typr_lib::local::worker::ARG) {
        std::process::exit(typr_lib::local::worker::run());
    }
    // The quick ask window on its own: a demo and its measurements
    #[cfg(target_os = "windows")]
    {
        use typr_lib::ask::native::demo;
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some(demo::DEMO_ARG) => return demo::run_demo(&args[1..]),
            Some(demo::BENCH_ARG) => return demo::run_bench(),
            Some(demo::CHILD_ARG) => return demo::run_child(),
            _ => {}
        }
    }

    logger::init();

    let _instance_guard = match single_instance::acquire(|| {
        log::info!("Second instance launched, focusing the existing window");
        if let Some(app) = TAURI_APP.get() {
            show_main_window(app);
        }
    }) {
        single_instance::Acquire::Primary(guard) => guard,
        single_instance::Acquire::Secondary => return,
    };

    let config_dir = config_dir();
    let settings = Settings::load(&config_dir);
    logger::set_enabled(settings.developer_mode);
    let startup_settings = settings.clone();
    let startup_dir = config_dir.clone();
    let autostarted = std::env::args().any(|arg| arg == autostart::ARG);
    let core = CoreApp::new(
        settings,
        config_dir,
        LocalEngine::new(LocalPaths::new(LocalPaths::default_root())),
    );
    let setup_core = core.clone();

    let app = tauri::Builder::default()
        .manage(CoreState(core))
        .invoke_handler(tauri::generate_handler![
            // Settings and the dictation
            get_settings, save_settings, get_system_language, list_microphones,
            get_recording_state, toggle_recording, get_hotkey_enabled, pause_hotkeys,
            list_postprocess_models, test_no_think,
            // General, updates and links
            get_autostart, set_autostart, get_update, check_for_updates, open_link,
            // History
            get_history, get_history_audio, delete_history_entry, postprocess_history_entry, transcribe_history_file,
            open_history_folder,
            // Local recognition
            local_status, local_download_model, local_download_runtime, local_cancel_download,
            local_delete_model,
            // Developer
            get_logs, clear_logs, frontend_log,
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                if window.label() == "main" {
                    log::info!("Main window closed and its WebView released, Typr keeps running in the tray");
                    // Closed while recording a new hotkey
                    let app = window.app_handle();
                    if core_app(app).swap_hotkeys_paused(false) {
                        resume_hotkeys(app);
                    }
                }
            }
        })
        .setup(move |app| {
            let core = setup_core;
            let _ = TAURI_APP.set(app.handle().clone());
            let tauri_bridge = app.handle().clone();
            let sub = core.subscribe(move |event| match event {
                AppEvent::RecordingState(s) => {
                    let _ = tauri_bridge.emit("recording-state", s);
                }
                AppEvent::RecordingError(msg) => {
                    let _ = tauri_bridge.emit("recording-error", msg);
                }
                AppEvent::TranscriptionFallback(n) => {
                    let _ = tauri_bridge.emit("transcription-fallback", n);
                }
                AppEvent::HotkeyEnabled(on) => {
                    let _ = tauri_bridge.emit("hotkey-enabled", on);
                    refresh_tray(&tauri_bridge);
                }
                AppEvent::EngineChanged(e) => {
                    let _ = tauri_bridge.emit("engine-changed", e);
                    refresh_tray(&tauri_bridge);
                }
                AppEvent::UpdateAvailable(u) => {
                    let _ = tauri_bridge.emit("update-available", u);
                    refresh_tray(&tauri_bridge);
                }
                AppEvent::HistoryChanged(entries) => {
                    let _ = tauri_bridge.emit(history::CHANGED_EVENT, entries);
                }
                AppEvent::LocalDownload(progress) => {
                    let _ = tauri_bridge.emit(typr_lib::local::DOWNLOAD_EVENT, progress);
                }
                AppEvent::LocalChanged => {
                    let _ = tauri_bridge.emit(typr_lib::local::CHANGED_EVENT, ());
                }
                AppEvent::LogEntry(entry) => {
                    let _ = tauri_bridge.emit_to("main", "log-entry", entry);
                }
                AppEvent::TrayChanged => refresh_tray(&tauri_bridge),
            });
            app.manage(sub);

            logger::attach_app(core.clone());
            core.local_engine().attach(core.clone());
            // The latest dictations, kept between runs
            history::init(startup_dir.clone(), startup_settings.history_limit());
            history::watch_files(core.clone());
            // Parakeet TDT 0.6B v3 became Parakeet Ultra: an old download is
            // removed silently and the new model downloads in its place
            if core.local_engine().remove_retired_model() {
                if let Err(e) = core.local_engine().download_model(typr_lib::local::catalog::DEFAULT_MODEL) {
                    log::warn!("Parakeet Ultra didn't start downloading: {}", e);
                }
            }
            core.local_engine().restore_runtime();
            log_environment(&startup_dir, &startup_settings);
            autostart::refresh();
            sounds::set_enabled(startup_settings.sounds);
            // A question typed into the quick ask window's field reads them when sent
            ask::read_settings_with(|core| core.settings());

            build_tray(app, &core).map_err(std::io::Error::other)?;

            // Recording indicator (small mic, always on top, top right or bottom
            // centre). It waits behind the edge of the screen or the taskbar and
            // slides in only while dictating
            overlay::create(startup_settings.indicator_position);
            sync_overlay(app.handle());

            if let Err(e) = register_hotkeys(app.handle(), &startup_settings) {
                log::error!("Failed to register the hotkeys at startup: {}", e);
            }

            // Started with Windows: straight to the tray, unless the first-run
            // setup still has to be done
            if autostarted && startup_settings.setup_done {
                log::info!("Started with Windows, waiting in the tray");
            } else {
                build_main_window(app.handle());
            }

            start_update_checks(app.handle());

            // Debug builds: TYPR_ASK_PREVIEW="question" asks it about the
            // selection in front a few seconds after start (ask::preview)
            #[cfg(debug_assertions)]
            if let Some(question) = std::env::var("TYPR_ASK_PREVIEW").ok().filter(|q| !q.trim().is_empty()) {
                let core = core.clone();
                app::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let settings = core.settings();
                    ask::preview(&core, &settings, &question).await;
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|_app, event| {
        // Closing the main window leaves no windows open; Typr keeps running
        // in the tray. Only an explicit exit (tray → Exit) carries a code.
        if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}
