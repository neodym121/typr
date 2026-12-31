//! Controller of the native Slint main window: mirrors the former TypeScript
//! frontend (`main.ts`, `history.ts`, `local.ts`, …) on top of the core
//! modules and `app_ops`, reacting to `AppEvent`s and invoking the backend.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use slint::{Image, Model, ModelRc, VecModel};

use crate::app::{AppEvent, AppHandle, EventSubscription, UpdateDownload};
use crate::app_ops::{self, UploadError};
use crate::audio;
use crate::history;
use crate::local::catalog::Backend;
use crate::local::tiny_catalog;
use crate::local::{DownloadProgress, LocalStatus};
use crate::logger::{self, LogEntry};
use crate::main_window::audio_player::{AudioPlayer, PlaybackState};
use crate::main_window::platform::{CaptureInput, CaptureMouseButton, NativeMainWindow};
use crate::main_window::strings;
use crate::main_window::ui;
use crate::main_window::file_dialog;
use crate::postprocess::ModelInfo;
use crate::recorder::MAX_FILE_BYTES;
use crate::settings::{
    Engine, NoThinkMode, PostProvider, ProviderModel, ReasoningMode, RecordingMode, Settings,
    TranslationLanguage,
};
use crate::ui_text::{t, tf};
use crate::updates::UpdateInfo;

// ── Small state enums ───────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum PickerSection {
    Post,
    Ask,
    Select,
}

#[derive(Clone, Debug)]
enum PickerView {
    NeedKey,
    Loading,
    Error(String),
    Ready,
}

#[derive(Default)]
struct PickerState {
    /// Models loaded per provider, with the API key they were loaded for
    loaded: HashMap<PostProvider, (String, Vec<ModelInfo>)>,
    views: HashMap<PostProvider, PickerView>,
    request_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum NoThinkSection {
    Post,
    Select,
}

#[derive(Clone, Debug, Default)]
enum TestResult {
    #[default]
    None,
    Reasoning,
    NoReasoning,
    Error(String),
}

#[derive(Default)]
struct NoThinkState {
    testing: bool,
    revision: u64,
    result: TestResult,
}

#[derive(Clone, Debug, Default)]
enum UpdateCheck {
    #[default]
    Idle,
    Checking,
    Latest,
    Error(String),
}

fn update_percent(downloaded: u64, total: Option<u64>) -> Option<u64> {
    let total = total?;
    if total == 0 {
        return None;
    }
    Some((downloaded.saturating_mul(100) / total).min(100))
}

#[derive(Clone, Debug)]
enum StatusView {
    Ready,
    Recording,
    Transcribing,
    Error(String),
    Paused,
    Notice { engine: String, error: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HotkeySlot {
    Dictation,
    Ask,
    SelectEdit,
    PostProcess,
    SetupDictation,
}

impl HotkeySlot {
    fn modifiers_alone(self) -> bool {
        !matches!(self, HotkeySlot::SelectEdit)
    }

    fn single_modifier(self) -> bool {
        matches!(
            self,
            HotkeySlot::Dictation | HotkeySlot::PostProcess | HotkeySlot::SetupDictation
        )
    }

    fn prompt_key(self) -> &'static str {
        match self {
            HotkeySlot::Dictation | HotkeySlot::SetupDictation => "hotkeys.dictationPressKeys",
            HotkeySlot::Ask => "hotkeys.askPressKeys",
            HotkeySlot::SelectEdit => "recording.pressKeys",
            HotkeySlot::PostProcess => "hotkeys.postPressKeys",
        }
    }

    fn prompt_hint_key(self) -> &'static str {
        match self {
            HotkeySlot::Dictation | HotkeySlot::SetupDictation => "hotkeys.dictationPressKeysHint",
            HotkeySlot::Ask => "hotkeys.askPressKeysHint",
            HotkeySlot::SelectEdit => "recording.pressKeysHint",
            HotkeySlot::PostProcess => "hotkeys.postPressKeysHint",
        }
    }

    fn current(self, settings: &Settings) -> String {
        match self {
            HotkeySlot::Dictation | HotkeySlot::SetupDictation => settings.hotkey.clone(),
            HotkeySlot::Ask => {
                if settings.ask_hotkey.is_empty() {
                    "Ctrl+Alt".to_string()
                } else {
                    settings.ask_hotkey.clone()
                }
            }
            HotkeySlot::SelectEdit => {
                if settings.select_edit_hotkey.is_empty() {
                    "Ctrl+Shift+E".to_string()
                } else {
                    settings.select_edit_hotkey.clone()
                }
            }
            HotkeySlot::PostProcess => {
                if settings.post_process_hotkey.is_empty() {
                    "Ctrl+Alt+P".to_string()
                } else {
                    settings.post_process_hotkey.clone()
                }
            }
        }
    }

    fn set(self, settings: &mut Settings, hotkey: String) {
        match self {
            HotkeySlot::Dictation | HotkeySlot::SetupDictation => settings.hotkey = hotkey,
            HotkeySlot::Ask => settings.ask_hotkey = hotkey,
            HotkeySlot::SelectEdit => settings.select_edit_hotkey = hotkey,
            HotkeySlot::PostProcess => settings.post_process_hotkey = hotkey,
        }
    }

    /// The other hotkeys this one must differ from, with the message naming
    /// the one it clashes with.
    fn others(self, settings: &Settings) -> Vec<(HotkeySlot, String)> {
        let dictation = (HotkeySlot::Dictation, settings.hotkey.clone());
        let ask = (HotkeySlot::Ask, HotkeySlot::Ask.current(settings));
        let select = (HotkeySlot::SelectEdit, HotkeySlot::SelectEdit.current(settings));
        let post = (HotkeySlot::PostProcess, HotkeySlot::PostProcess.current(settings));
        match self {
            HotkeySlot::Dictation | HotkeySlot::SetupDictation => vec![ask, select, post],
            HotkeySlot::Ask => vec![dictation, select, post],
            HotkeySlot::SelectEdit => vec![dictation, ask, post],
            HotkeySlot::PostProcess => vec![dictation, ask, select],
        }
    }
}

fn taken_hotkey_key(slot: HotkeySlot) -> &'static str {
    match slot {
        HotkeySlot::Dictation | HotkeySlot::SetupDictation => "hotkeys.takenDictation",
        HotkeySlot::Ask => "hotkeys.takenAsk",
        HotkeySlot::SelectEdit => "hotkeys.takenSelect",
        HotkeySlot::PostProcess => "hotkeys.takenPost",
    }
}

struct HotkeyRecording {
    slot: HotkeySlot,
    pressed_keys: Vec<String>,
    stroke_keys: Vec<String>,
    pressed_mouse: Option<CaptureMouseButton>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum UploadStage {
    Idle,
    Converting,
    Transcribing,
}

const POST_LANGS: &[(&str, &str)] = &[
    ("en", "1f1ec-1f1e7"),
    ("ru", "1f1f7-1f1fa"),
    ("uk", "1f1fa-1f1e6"),
    ("es", "1f1ea-1f1f8"),
    ("fr", "1f1eb-1f1f7"),
    ("de", "1f1e9-1f1ea"),
    ("zh", "1f1e8-1f1f3"),
    ("ja", "1f1ef-1f1f5"),
    ("hi", "1f1ee-1f1f3"),
    ("he", "1f1ee-1f1f1"),
    ("fa", "1f1ee-1f1f7"),
    ("ar", "1f1f8-1f1e6"),
    ("pt", "1f1f5-1f1f9"),
    ("ko", "1f1f0-1f1f7"),
    ("tr", "1f1f9-1f1f7"),
    ("it", "1f1ee-1f1f9"),
];

const NOTHINK_MODES: &[&str] = &["none", "low", "disabled"];
const REASONING_MODES: &[&str] = &["none", "low", "medium", "high", "custom"];
const UNLOAD_CHOICES: &[&str] = &["immediate", "30s", "5m", "10m", "never"];
const GROQ_MODELS: &[&str] = &["whisper-large-v3-turbo", "whisper-large-v3"];
const ASSEMBLYAI_MODELS: &[&str] = &["universal-3-5-pro", "universal-2"];

fn groq_model_label(id: &str) -> String {
    match id {
        "whisper-large-v3-turbo" => "Whisper Large v3 Turbo".to_string(),
        "whisper-large-v3" => "Whisper Large v3".to_string(),
        other => other.to_string(),
    }
}

fn assembly_model_label(id: &str) -> String {
    match id {
        "universal-3-5-pro" => "Universal-3.5 Pro".to_string(),
        "universal-2" => "Universal-2".to_string(),
        other => other.to_string(),
    }
}

fn normalized_groq_model(id: &str) -> &str {
    if GROQ_MODELS.contains(&id) {
        id
    } else {
        GROQ_MODELS[0]
    }
}

fn normalized_assembly_model(id: &str) -> &str {
    if ASSEMBLYAI_MODELS.contains(&id) {
        id
    } else {
        ASSEMBLYAI_MODELS[0]
    }
}

fn normalized_recognition_language(code: &str) -> &str {
    if code.is_empty() || crate::settings::RECOGNITION_LANGUAGES.contains(&code) {
        code
    } else {
        ""
    }
}

fn provider_label(provider: PostProvider) -> &'static str {
    match provider {
        PostProvider::Gemini => "Gemini",
        PostProvider::Mistral => "Mistral",
        PostProvider::Groq => "Groq",
        PostProvider::Polza => "Polza",
    }
}

fn normalize_nothink_mode_str(mode: NoThinkMode) -> &'static str {
    if NOTHINK_MODES.contains(&mode.id()) {
        mode.id()
    } else {
        "none"
    }
}

fn language_name(lang: &str, code: &str) -> String {
    if code.is_empty() {
        return t(lang, "lang.auto");
    }
    let ru = lang == "ru";
    let name = match code {
        "ru" => if ru { "русский" } else { "Russian" },
        "en" => if ru { "английский" } else { "English" },
        "uk" => if ru { "украинский" } else { "Ukrainian" },
        "de" => if ru { "немецкий" } else { "German" },
        "fr" => if ru { "французский" } else { "French" },
        "es" => if ru { "испанский" } else { "Spanish" },
        "it" => if ru { "итальянский" } else { "Italian" },
        "pt" => if ru { "португальский" } else { "Portuguese" },
        "pl" => if ru { "польский" } else { "Polish" },
        other => return other.to_string(),
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn format_tiny_size(lang: &str, bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 1.0 {
        let n = format!("{:.2}", gib);
        tf(lang, "local.gb", &[("n", &n)])
    } else {
        let n = format!("{:.1}", mib);
        tf(lang, "local.mb", &[("n", &n)])
    }
}

fn format_tiny_progress(lang: &str, progress: &DownloadProgress, pack_size: u64) -> String {
    if progress.state == "installing" {
        return t(lang, "tiny.verifying");
    }
    let total = progress.total.filter(|&t| t > 0).unwrap_or(pack_size);
    tf(
        lang,
        "local.progressSize",
        &[
            ("done", &format_tiny_size(lang, progress.downloaded)),
            ("total", &format_tiny_size(lang, total)),
        ],
    )
}

fn format_size(lang: &str, bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 {
        let gb = format_decimal(lang, mb / 1000.0, 2);
        tf(lang, "local.gb", &[("n", &gb)])
    } else {
        let n = mb.round().max(1.0) as u64;
        tf(lang, "local.mb", &[("n", &n.to_string())])
    }
}

fn format_decimal(lang: &str, value: f64, decimals: usize) -> String {
    let mut text = format!("{:.*}", decimals, value);
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    if lang == "ru" {
        text = text.replace('.', ",");
    }
    text
}

fn downloaded_part(lang: &str, done: u64, total: u64) -> String {
    if total as f64 / 1e6 >= 1000.0 {
        format_decimal(lang, done as f64 / 1e9, 2)
    } else {
        ((done as f64 / 1e6).round() as u64).to_string()
    }
}

fn progress_text(lang: &str, progress: &DownloadProgress) -> String {
    if progress.state == "installing" {
        return t(lang, "local.installing");
    }
    let Some(total) = progress.total.filter(|&t| t > 0) else {
        return if progress.downloaded > 0 {
            format_size(lang, progress.downloaded)
        } else {
            t(lang, "local.starting")
        };
    };
    tf(
        lang,
        "local.progressSize",
        &[
            ("done", &downloaded_part(lang, progress.downloaded, total)),
            ("total", &format_size(lang, total)),
        ],
    )
}

fn meta_size(lang: &str, progress: &DownloadProgress, model_size: u64) -> String {
    let total = progress.total.filter(|&t| t > 0).unwrap_or(model_size);
    tf(
        lang,
        "local.progressSize",
        &[
            ("done", &downloaded_part(lang, progress.downloaded, total)),
            ("total", &format_size(lang, total)),
        ],
    )
}

fn badge_key(model_id: &str) -> Option<&'static str> {
    match model_id {
        "parakeet-ultra" => Some("local.recommended"),
        "whisper-large-v3" => Some("local.accurate"),
        _ => None,
    }
}

fn unload_policy(settings: &Settings) -> &str {
    if UNLOAD_CHOICES.contains(&settings.local_unload.as_str()) {
        &settings.local_unload
    } else {
        "5m"
    }
}

fn unload_label(lang: &str, policy: &str) -> String {
    let key = match policy {
        "immediate" => "local.unloadImmediate",
        "30s" => "local.unload30s",
        "10m" => "local.unload10m",
        "never" => "local.unloadNever",
        _ => "local.unload5m",
    };
    t(lang, key)
}

fn format_duration(seconds: f32) -> String {
    let total = if seconds.is_finite() {
        seconds.max(0.0).round() as u64
    } else {
        0
    };
    format!("{}:{:02}", total / 60, total % 60)
}

fn local_time_parts(ts_ms: u64) -> (u16, u16, u16, u16, u16, u16, u16) {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::System::Time::{
            FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime,
        };
        let ticks = ts_ms.saturating_add(11_644_473_600_000).saturating_mul(10_000);
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0 {
            return (1970, 1, 1, 0, 0, 0, 0);
        }
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            return (
                utc.wYear,
                utc.wMonth,
                utc.wDay,
                utc.wHour,
                utc.wMinute,
                utc.wSecond,
                utc.wMilliseconds,
            );
        }
        (
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
            local.wSecond,
            local.wMilliseconds,
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let secs = (ts_ms / 1000) as i64;
        let days = secs.div_euclid(86_400);
        let sod = secs.rem_euclid(86_400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        (
            y as u16,
            m as u16,
            d as u16,
            (sod / 3600) as u16,
            ((sod % 3600) / 60) as u16,
            (sod % 60) as u16,
            (ts_ms % 1000) as u16,
        )
    }
}

fn format_date(ts_ms: u64) -> String {
    let (y, m, d, ..) = local_time_parts(ts_ms);
    format!("{:02}.{:02}.{:04}", d, m, y)
}

fn format_time_hms(ts_ms: u64) -> String {
    let (_, _, _, h, mi, s, _) = local_time_parts(ts_ms);
    format!("{:02}:{:02}:{:02}", h, mi, s)
}

fn format_time_ms(ts_ms: u64) -> String {
    let (_, _, _, h, mi, s, ms) = local_time_parts(ts_ms);
    format!("{:02}:{:02}:{:02}.{:03}", h, mi, s, ms)
}

fn format_log_line(entry: &LogEntry) -> String {
    let (y, m, d, ..) = local_time_parts(entry.ts);
    format!(
        "{:04}-{:02}-{:02} {} [{}] {}: {}",
        y,
        m,
        d,
        format_time_ms(entry.ts),
        entry.level.to_uppercase(),
        entry.source,
        entry.message
    )
}

fn format_key(lang: &str, key: &str) -> String {
    match key {
        "MouseMiddle" => t(lang, "recording.mouseMiddle"),
        "MouseBack" => t(lang, "recording.mouseBack"),
        "MouseForward" => t(lang, "recording.mouseForward"),
        "Control" | "Ctrl" | "CmdOrCtrl" => "Ctrl".to_string(),
        "Shift" => "Shift".to_string(),
        "Alt" => "Alt".to_string(),
        "Meta" | "Super" => "Win".to_string(),
        "Space" => "Space".to_string(),
        _ if key.starts_with("Key") && key.len() == 4 => key[3..].to_ascii_uppercase(),
        _ if key.starts_with("Digit") => key[5..].to_string(),
        other => other.to_string(),
    }
}

fn format_hotkey(lang: &str, hotkey: &str) -> String {
    hotkey
        .split('+')
        .map(|part| format_key(lang, part.trim()))
        .collect::<Vec<_>>()
        .join("+")
}

fn sort_hotkey_keys(keys: &[String]) -> String {
    const MODIFIERS: &[&str] = &["Ctrl", "Alt", "Shift", "Super"];
    let mut sorted = keys.to_vec();
    sorted.sort_by(|a, b| {
        let am = MODIFIERS.iter().position(|m| m == a);
        let bm = MODIFIERS.iter().position(|m| m == b);
        match (am, bm) {
            (Some(ai), Some(bi)) => ai.cmp(&bi),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.cmp(b),
        }
    });
    sorted.join("+")
}

fn capture_key_name(vk: u16, extended: bool) -> Option<String> {
    Some(match vk {
        0x11 | 0xA2 | 0xA3 => "Ctrl".to_string(),
        0x10 | 0xA0 | 0xA1 => "Shift".to_string(),
        0x12 | 0xA4 | 0xA5 => "Alt".to_string(),
        0x5B | 0x5C => "Super".to_string(),
        0x20 => "Space".to_string(),
        0x41..=0x5A => format!("Key{}", (vk as u8 as char)),
        0x30..=0x39 => format!("Digit{}", (vk as u8 - 0x30)),
        0x60..=0x69 => format!("Numpad{}", (vk as u8 - 0x60)),
        0x70..=0x87 => format!("F{}", (vk as u8 - 0x6F)),
        0x08 => "Backspace".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => if extended { "NumpadEnter" } else { "Enter" }.to_string(),
        0x1B => "Escape".to_string(),
        0x14 => "CapsLock".to_string(),
        0x13 => "Pause".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "ArrowLeft".to_string(),
        0x26 => "ArrowUp".to_string(),
        0x27 => "ArrowRight".to_string(),
        0x28 => "ArrowDown".to_string(),
        0x2C => "PrintScreen".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x5D => "ContextMenu".to_string(),
        0x6A => "NumpadMultiply".to_string(),
        0x6B => "NumpadAdd".to_string(),
        0x6D => "NumpadSubtract".to_string(),
        0x6E => "NumpadDecimal".to_string(),
        0x6F => "NumpadDivide".to_string(),
        0x90 => "NumLock".to_string(),
        0x91 => "ScrollLock".to_string(),
        0xBA => "Semicolon".to_string(),
        0xBB => "Equal".to_string(),
        0xBC => "Comma".to_string(),
        0xBD => "Minus".to_string(),
        0xBE => "Period".to_string(),
        0xBF => "Slash".to_string(),
        0xC0 => "Backquote".to_string(),
        0xDB => "BracketLeft".to_string(),
        0xDC => "Backslash".to_string(),
        0xDD => "BracketRight".to_string(),
        0xDE => "Quote".to_string(),
        0xAD => "AudioVolumeMute".to_string(),
        0xAE => "AudioVolumeDown".to_string(),
        0xAF => "AudioVolumeUp".to_string(),
        0xB0 => "MediaTrackNext".to_string(),
        0xB1 => "MediaTrackPrevious".to_string(),
        0xB2 => "MediaStop".to_string(),
        0xB3 => "MediaPlayPause".to_string(),
        _ => return None,
    })
}

fn model_rc<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

// ── Controller ──────────────────────────────────────────────

pub struct Controller {
    app: AppHandle,
    ui: ui::MainWindow,
    win: Rc<NativeMainWindow>,
    subscription: Option<EventSubscription>,
    lang: String,
    system_language: String,
    settings: Settings,
    microphones: Vec<audio::MicDevice>,
    microphones_loaded: bool,
    autostart: bool,
    setup_autostart: bool,
    update: Option<UpdateInfo>,
    update_check: UpdateCheck,
    update_download: Option<UpdateDownload>,
    status: StatusView,
    status_reset_gen: u64,
    hotkey_enabled: bool,
    dev_mode: bool,
    unseen_errors: usize,
    log_entries: Vec<LogEntry>,
    seen_log_ids: HashSet<u64>,
    level_counts: [usize; 4],
    log_level_filter: usize,
    log_search: String,
    log_copy_label: String,
    log_copy_flash_gen: u64,

    // Local recognition
    local_subtab: i32,
    local_status: Option<LocalStatus>,
    downloads: HashMap<String, DownloadProgress>,
    local_errors: HashMap<String, String>,
    confirming_delete: HashSet<String>,
    tiny_search: String,
    tiny_filter: i32,
    tiny_selected: HashSet<String>,
    tiny_confirm_batch_delete: bool,
    tiny_confirm_batch_gen: u64,
    tiny_model: Option<Rc<VecModel<ui::TinyPackItem>>>,

    // Language model pickers
    pickers: HashMap<PickerSection, PickerState>,
    nothink: HashMap<NoThinkSection, NoThinkState>,
    editing_custom: Rc<Cell<bool>>,
    reasoning_draft: String,

    // History
    entries: Vec<history::Entry>,
    history_items: Vec<ui::HistoryItem>,
    history_model: Option<Rc<VecModel<ui::HistoryItem>>>,
    processing: HashSet<u64>,
    failures: HashMap<u64, String>,
    copied_flash: HashMap<(u64, bool), u64>,
    copied_seq: u64,
    history_status_gen: u64,
    uploading: bool,
    upload_stage: UploadStage,
    audio_player: AudioPlayer,
    playing_id: Option<u64>,
    audio_loading_id: Option<u64>,
    playback_gen: Arc<AtomicU64>,

    // Setup
    setup_open: bool,
    setup_step: i32,
    setup_engine_choice: String,

    // Hotkey recording
    recording: Option<HotkeyRecording>,
    hotkey_message_gen: u64,
    hotkey_recording_seq: u64,

    // Debounced settings saves
    save_gen: u64,
    pending_save: bool,
}

impl Controller {
    pub fn new(app: AppHandle, ui: ui::MainWindow, win: Rc<NativeMainWindow>) -> Self {
        let settings = app.settings();
        let local_subtab = if tiny_catalog::is_tiny_id(&settings.local_model) { 1 } else { 0 };
        let audio_player = AudioPlayer::new(|| {
            super::post(|ctrl| ctrl.on_playback_ended());
        });
        let mut controller = Self {
            app,
            ui,
            win,
            subscription: None,
            lang: String::from("en"),
            system_language: String::from("en"),
            settings,
            microphones: Vec::new(),
            microphones_loaded: false,
            autostart: true,
            setup_autostart: true,
            update: None,
            update_check: UpdateCheck::Idle,
            update_download: None,
            status: StatusView::Ready,
            status_reset_gen: 0,
            hotkey_enabled: true,
            dev_mode: false,
            unseen_errors: 0,
            log_entries: Vec::new(),
            seen_log_ids: HashSet::new(),
            level_counts: [0; 4],
            log_level_filter: 0,
            log_search: String::new(),
            log_copy_label: String::new(),
            log_copy_flash_gen: 0,
            local_subtab,
            local_status: None,
            downloads: HashMap::new(),
            local_errors: HashMap::new(),
            confirming_delete: HashSet::new(),
            tiny_search: String::new(),
            tiny_filter: 0,
            tiny_selected: HashSet::new(),
            tiny_confirm_batch_delete: false,
            tiny_confirm_batch_gen: 0,
            tiny_model: None,
            pickers: HashMap::from([
                (PickerSection::Post, PickerState::default()),
                (PickerSection::Ask, PickerState::default()),
                (PickerSection::Select, PickerState::default()),
            ]),
            nothink: HashMap::from([
                (NoThinkSection::Post, NoThinkState::default()),
                (NoThinkSection::Select, NoThinkState::default()),
            ]),
            editing_custom: Rc::new(Cell::new(false)),
            reasoning_draft: String::new(),
            entries: Vec::new(),
            history_items: Vec::new(),
            history_model: None,
            processing: HashSet::new(),
            failures: HashMap::new(),
            copied_flash: HashMap::new(),
            copied_seq: 0,
            history_status_gen: 0,
            uploading: false,
            upload_stage: UploadStage::Idle,
            audio_player,
            playing_id: None,
            audio_loading_id: None,
            playback_gen: Arc::new(AtomicU64::new(0)),
            setup_open: false,
            setup_step: 0,
            setup_engine_choice: String::from("groq"),
            recording: None,
            hotkey_message_gen: 0,
            hotkey_recording_seq: 0,
            save_gen: 0,
            pending_save: false,
        };
        controller.init();
        controller
    }

    fn init(&mut self) {
        bind_callbacks(&self.ui);

        let subscription = self.app.subscribe(move |event| {
            let event = event.clone();
            super::post(move |ctrl| ctrl.on_app_event(event.clone()));
        });
        self.subscription = Some(subscription);

        self.ui
            .set_app_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
        self.system_language = app_ops::system_language();
        self.settings = self.app.settings();
        self.lang = if self.settings.language == "en" || self.settings.language == "ru" {
            self.settings.language.clone()
        } else {
            self.system_language.clone()
        };
        self.hotkey_enabled = self.app.is_hotkey_enabled();
        self.autostart = app_ops::autostart_enabled();
        self.setup_autostart = self.autostart;
        self.update = self.app.update_info();
        self.update_download = self.app.update_download();
        self.dev_mode = self.settings.developer_mode;
        self.microphones = app_ops::audio_devices();
        self.microphones_loaded = true;
        let saved_mic = self.settings.microphone.clone();
        if !saved_mic.is_empty()
            && saved_mic != "default"
            && !self.microphones.iter().any(|mic| mic.name == saved_mic)
        {
            log::warn!(
                "Saved microphone \"{}\" is not connected, the system default will be used",
                saved_mic
            );
        }
        self.entries = history::entries();
        self.refresh_local_status_only();
        self.apply_static_strings();
        self.fill_form();
        self.apply_initial_status();
        if self.dev_mode {
            self.load_logs();
        } else {
            self.render_logs(false);
        }
        self.render_update();

        let win_drop = self.win.clone();
        win_drop.set_drop_hook(Some(Box::new(move |path| {
            super::post(move |ctrl| ctrl.start_upload_path(path));
        })));

        let editing = self.editing_custom.clone();
        self.win.set_key_hook(Some(Box::new(move |vk| {
            if vk == 0x1B {
                if editing.get() {
                    return false;
                }
                super::post(|ctrl| ctrl.on_escape_key());
                true
            } else {
                false
            }
        })));

        if !self.settings.setup_done {
            self.open_setup();
        }
    }

    /// Called when the native window closes to the tray.
    pub fn shutdown(&mut self) {
        if self.recording.is_some() {
            self.cancel_hotkey_recording();
        }
        self.stop_audio();
        self.win.set_key_hook(None);
        self.win.set_capture_hook(None);
        self.win.set_drop_hook(None);
        self.subscription = None;
        if self.app.swap_hotkeys_paused(false) {
            app_ops::resume_hotkeys(&self.app);
        }
        if self.pending_save {
            self.flush_save();
        }
        log::info!("Main window closed, Typr keeps running in the tray");
    }

    fn apply_initial_status(&mut self) {
        let state = self.app.recorder().state();
        match state {
            crate::recorder::RecordingState::Recording => {
                self.status = StatusView::Recording;
            }
            crate::recorder::RecordingState::Transcribing => {
                self.status = StatusView::Transcribing;
            }
            crate::recorder::RecordingState::Ready => {
                self.status = if self.hotkey_enabled {
                    StatusView::Ready
                } else {
                    StatusView::Paused
                };
            }
        }
        self.render_status();
    }

    // ── Text / language ────────────────────────────────────

    fn apply_static_strings(&mut self) {
        strings::apply(&self.ui, &self.lang);
        self.ui
            .set_language_index(if self.lang == "ru" { 1 } else { 0 });
        self.log_copy_label = t(&self.lang, "developer.copy");
        self.log_copy_flash_gen += 1;
        self.ui
            .set_log_copy_label(self.log_copy_label.clone().into());
    }

    fn apply_language(&mut self, lang: String) {
        self.lang = lang;
        self.apply_static_strings();
        self.render_status();
        self.render_mic_label();
        self.render_update();
        self.sync_api_keys_ui();
        self.render_hotkeys_idle();
        self.update_enabled_hints();
        self.render_labels();
        self.update_translate_languages_ui();
        self.render_post_preset();
        self.render_picker(PickerSection::Post, false);
        self.render_picker(PickerSection::Ask, false);
        self.render_picker(PickerSection::Select, false);
        self.render_nothink(NoThinkSection::Post);
        self.render_nothink(NoThinkSection::Select);
        self.render_reasoning();
        self.render_local();
        self.render_history();
        self.render_history_limit();
        if self.setup_open {
            self.render_setup();
        }
    }

    fn choose_language(&mut self, lang: &str) {
        if self.settings.language == lang && self.lang == lang {
            return;
        }
        self.settings.language = lang.to_string();
        self.apply_language(lang.to_string());
        self.save_quietly();
    }

    fn split_hotkey_hint(template: &str) -> (String, String) {
        match template.split_once("{hotkey}") {
            Some((before, after)) => (
                before.trim_end().to_string(),
                after.trim_start().to_string(),
            ),
            None => (template.to_string(), String::new()),
        }
    }

    fn update_enabled_hints(&mut self) {
        let (ask_before, ask_after) =
            Self::split_hotkey_hint(&t(&self.lang, "ask.enabledHint"));
        self.ui.set_ask_enabled_hint(ask_before.into());
        self.ui.set_ask_enabled_hint_after(ask_after.into());
        let (select_before, select_after) =
            Self::split_hotkey_hint(&t(&self.lang, "select.enabledHint"));
        self.ui.set_select_enabled_hint(select_before.into());
        self.ui.set_select_enabled_hint_after(select_after.into());
    }

    // ── General form rendering ─────────────────────────────

    fn fill_form(&mut self) {
        self.apply_static_strings();
        self.render_basics();
        self.render_labels();
        self.ui.set_language_index(if self.lang == "ru" { 1 } else { 0 });
        self.ui.set_settings_autostart(self.autostart);
        self.ui
            .set_settings_post_process_assistants(self.settings.post_process_assistants);
        self.ui
            .set_settings_developer_mode(self.dev_mode);
        self.sync_api_keys_ui();
        self.render_hotkeys_idle();
        self.update_enabled_hints();
        self.render_post_page();
        self.render_ask_page();
        self.render_select_page();
        self.render_history_limit();
        self.render_history();
        self.render_local();
        self.render_status();
        self.render_update();
    }

    fn render_basics(&mut self) {
        self.render_mic_label();
        let s = &self.settings;
        self.ui.set_basics_show_indicator(s.show_indicator);
        self.ui.set_basics_sounds(s.sounds);
        self.ui.set_basics_save_chat(s.quick_ask.save_chat);
        self.ui.set_basics_ignore_fullscreen(s.ignore_fullscreen);
        self.ui.set_basics_check_updates(s.check_updates);
    }

    fn render_mic_label(&mut self) {
        let selected = if self.settings.microphone.is_empty() {
            "default"
        } else {
            &self.settings.microphone
        };
        let label = if selected == "default" {
            if let Some(default) = self.microphones.iter().find(|mic| mic.is_default) {
                tf(&self.lang, "general.systemDefaultNamed", &[("name", &default.name)])
            } else {
                t(&self.lang, "general.systemDefault")
            }
        } else if self.microphones.iter().any(|mic| mic.name == selected) {
            selected.to_string()
        } else if !self.microphones_loaded {
            t(&self.lang, "general.systemDefault")
        } else {
            tf(&self.lang, "general.notConnected", &[("name", selected)])
        };
        self.ui.set_mic_label(label.into());
    }

    fn render_labels(&mut self) {
        let s = self.settings.clone();
        let recognition_code = normalized_recognition_language(&s.recognition_language).to_string();
        self.ui.set_recognition_lang_label(
            language_name(&self.lang, &recognition_code).into(),
        );
        self.ui.set_groq_model_label(
            groq_model_label(normalized_groq_model(&s.groq_model)).into(),
        );
        self.ui.set_assemblyai_model_label(
            assembly_model_label(normalized_assembly_model(&s.assemblyai_model)).into(),
        );
        self.ui.set_recording_mode_index(match s.recording_mode {
            RecordingMode::Toggle => 0,
            RecordingMode::PushToTalk => 1,
        });
        self.ui.set_local_supported(crate::local::is_supported());
        self.ui.set_engine_index(engine_index(s.engine));
        self.ui
            .set_engine_polza_model(if s.polza_model.is_empty() { "openai/whisper-large-v3" } else { &s.polza_model }.into());
        self.ui.set_engine_polza_provider(s.polza_provider.clone().into());
        self.ui.set_engine_fallback_local(s.fallback_local);
    }

    fn sync_api_keys_ui(&mut self) {
        struct Service {
            id: &'static str,
            name: &'static str,
            use_key: &'static str,
            placeholder: &'static str,
            search: bool,
        }
        const SERVICES: &[Service] = &[
            Service { id: "groq", name: "Groq", use_key: "keys.useSpeechModels", placeholder: "gsk_…", search: false },
            Service { id: "gemini", name: "Gemini", use_key: "keys.useModels", placeholder: "AIza…", search: false },
            Service { id: "mistral", name: "Mistral", use_key: "keys.useModels", placeholder: "", search: false },
            Service { id: "polza", name: "Polza", use_key: "keys.useSpeechModels", placeholder: "", search: false },
            Service { id: "assemblyai", name: "AssemblyAI", use_key: "keys.useSpeech", placeholder: "", search: false },
            Service { id: "exa", name: "Exa", use_key: "keys.useSearch", placeholder: "", search: true },
        ];
        let keys = self.settings.api_keys.clone();
        let mut provider = Vec::new();
        let mut search = Vec::new();
        for service in SERVICES {
            let value = match service.id {
                "groq" => keys.groq.clone(),
                "gemini" => keys.gemini.clone(),
                "mistral" => keys.mistral.clone(),
                "polza" => keys.polza.clone(),
                "assemblyai" => keys.assemblyai.clone(),
                "exa" => keys.exa.clone(),
                _ => String::new(),
            };
            let item = ui::ApiKeyItem {
                id: service.id.into(),
                name: service.name.into(),
                hint: t(&self.lang, service.use_key).into(),
                placeholder: if service.placeholder.is_empty() {
                    t(&self.lang, "engine.apiKey").into()
                } else {
                    service.placeholder.into()
                },
                value: value.into(),
                is_search: service.search,
            };
            if service.search {
                search.push(item);
            } else {
                provider.push(item);
            }
        }
        self.ui.set_provider_keys(model_rc(provider));
        self.ui.set_search_keys(model_rc(search));
    }

    fn render_post_page(&mut self) {
        let s = self.settings.post_process.clone();
        let mode = if !s.enabled {
            0
        } else if s.work_on_hotkey {
            2
        } else {
            1
        };
        self.ui.set_post_mode_index(mode);
        self.ui.set_post_translate(s.translate);
        self.update_translate_languages_ui();
        self.ui
            .set_post_preset_index(if s.preset == crate::settings::Preset::Base { 0 } else { 1 });
        self.render_post_preset();
        self.ui.set_post_custom_prompt(s.custom_prompt.clone().into());
        self.ui
            .set_post_polza_provider(s.polza.provider_id.clone().into());
        self.ui.set_post_nothink_enabled(s.no_think);
        self.ui.set_post_append_space(self.settings.append_space);
        self.render_picker(PickerSection::Post, true);
        self.render_nothink(NoThinkSection::Post);
    }

    fn update_translate_languages_ui(&mut self) {
        let chosen = self.settings.post_process.translate_to.id();
        let items: Vec<ui::TranslateLanguageItem> = POST_LANGS
            .iter()
            .map(|(code, _)| ui::TranslateLanguageItem {
                code: (*code).into(),
                name: t(&self.lang, &format!("post.lang.{}", code)).into(),
                flag: Image::default(),
                selected: *code == chosen,
            })
            .collect();
        self.ui.set_post_translate_languages(model_rc(items));
    }

    fn render_post_preset(&mut self) {
        let key = match self.settings.post_process.preset {
            crate::settings::Preset::Base => "post.baseHint",
            crate::settings::Preset::Custom => "post.customHint",
        };
        self.ui.set_post_preset_hint(t(&self.lang, key).into());
    }

    fn render_ask_page(&mut self) {
        let q = self.settings.quick_ask.clone();
        self.ui.set_ask_enabled(q.enabled);
        self.ui.set_ask_web_search(q.web_search);
        self.ui.set_ask_reasoning_enabled(q.reasoning);
        self.ui.set_ask_polza_provider(q.polza.provider_id.clone().into());
        self.render_reasoning();
        self.render_picker(PickerSection::Ask, true);
    }

    fn render_select_page(&mut self) {
        let s = self.settings.select_edit.clone();
        self.ui.set_select_enabled(s.enabled);
        self.ui
            .set_select_polza_provider(s.polza.provider_id.clone().into());
        self.ui.set_select_nothink_enabled(s.no_think);
        self.render_picker(PickerSection::Select, true);
        self.render_nothink(NoThinkSection::Select);
    }

    fn render_reasoning(&mut self) {
        let q = self.settings.quick_ask.clone();
        let mode = if REASONING_MODES.contains(&q.reasoning_mode.id()) {
            q.reasoning_mode.id()
        } else {
            "none"
        };
        let custom_value = q.reasoning_custom.trim().to_string();
        let label = if mode == "custom" {
            if custom_value.is_empty() {
                "custom".to_string()
            } else {
                custom_value.clone()
            }
        } else {
            mode.to_string()
        };
        self.ui.set_ask_reasoning_mode(mode.into());
        self.ui.set_ask_reasoning_mode_label(label.into());
        let editing = mode == "custom" && self.editing_custom.get();
        self.editing_custom.set(editing);
        self.ui.set_ask_editing_reasoning_custom(editing);
        if editing {
            self.ui
                .set_ask_reasoning_custom_draft(self.reasoning_draft.clone().into());
        }
    }

    fn start_custom_reasoning_edit(&mut self) {
        if self.editing_custom.get() {
            return;
        }
        self.editing_custom.set(true);
        self.reasoning_draft = self.settings.quick_ask.reasoning_custom.clone();
        self.ui
            .set_ask_reasoning_custom_draft(self.reasoning_draft.clone().into());
        self.render_reasoning();
    }

    fn commit_custom_reasoning_edit(&mut self, value: &str) {
        if !self.editing_custom.get() {
            return;
        }
        self.editing_custom.set(false);
        self.settings.quick_ask.reasoning_custom = value.trim().to_string();
        self.save_quietly();
        self.render_reasoning();
    }

    // ── Hotkey display and recording ───────────────────────

    fn idle_hint(&self, slot: HotkeySlot) -> String {
        match slot {
            HotkeySlot::Dictation => t(&self.lang, "recording.hotkeyHint"),
            HotkeySlot::Ask => t(
                &self.lang,
                if self.settings.quick_ask.enabled {
                    "hotkeys.askHint"
                } else {
                    "hotkeys.askOffHint"
                },
            ),
            HotkeySlot::SelectEdit => t(
                &self.lang,
                if self.settings.select_edit.enabled {
                    "hotkeys.selectHint"
                } else {
                    "hotkeys.selectOffHint"
                },
            ),
            HotkeySlot::PostProcess => t(
                &self.lang,
                if self.settings.post_process.enabled && self.settings.post_process.work_on_hotkey {
                    "hotkeys.postHint"
                } else {
                    "hotkeys.postOffHint"
                },
            ),
            HotkeySlot::SetupDictation => t(&self.lang, "setup.hotkeyHint"),
        }
    }

    fn render_hotkeys_idle(&mut self) {
        if self.recording.is_some() {
            return;
        }
        let hotkey = format_hotkey(&self.lang, &HotkeySlot::Dictation.current(&self.settings));
        let ask = format_hotkey(&self.lang, &HotkeySlot::Ask.current(&self.settings));
        let select = format_hotkey(&self.lang, &HotkeySlot::SelectEdit.current(&self.settings));
        let post = format_hotkey(&self.lang, &HotkeySlot::PostProcess.current(&self.settings));
        self.ui.set_hotkey_display(hotkey.into());
        self.ui.set_ask_hotkey_display(ask.into());
        self.ui.set_select_edit_hotkey_display(select.into());
        self.ui.set_post_process_hotkey_display(post.into());
        self.ui.set_recording_hotkey_slot("".into());
        self.ui.set_dictation_hotkey_hint(self.idle_hint(HotkeySlot::Dictation).into());
        self.ui.set_dictation_hotkey_hint_error(false);
        self.ui.set_ask_hotkey_hint(self.idle_hint(HotkeySlot::Ask).into());
        self.ui.set_ask_hotkey_hint_error(false);
        self.ui
            .set_select_edit_hotkey_hint(self.idle_hint(HotkeySlot::SelectEdit).into());
        self.ui.set_select_edit_hotkey_hint_error(false);
        self.ui
            .set_post_process_hotkey_hint(self.idle_hint(HotkeySlot::PostProcess).into());
        self.ui.set_post_process_hotkey_hint_error(false);
        self.ui.set_setup_recording_hotkey(false);
        self.ui
            .set_setup_hotkey_hint(self.idle_hint(HotkeySlot::SetupDictation).into());
        self.ui.set_setup_hotkey_hint_error(false);
    }

    fn set_hotkey_display(&self, slot: HotkeySlot, text: &str) {
        match slot {
            HotkeySlot::Dictation => self.ui.set_hotkey_display(text.into()),
            HotkeySlot::Ask => self.ui.set_ask_hotkey_display(text.into()),
            HotkeySlot::SelectEdit => self.ui.set_select_edit_hotkey_display(text.into()),
            HotkeySlot::PostProcess => self.ui.set_post_process_hotkey_display(text.into()),
            HotkeySlot::SetupDictation => self.ui.set_hotkey_display(text.into()),
        }
    }

    fn set_hotkey_hint(&self, slot: HotkeySlot, text: &str) {
        match slot {
            HotkeySlot::Dictation => self.ui.set_dictation_hotkey_hint(text.into()),
            HotkeySlot::Ask => self.ui.set_ask_hotkey_hint(text.into()),
            HotkeySlot::SelectEdit => self.ui.set_select_edit_hotkey_hint(text.into()),
            HotkeySlot::PostProcess => self.ui.set_post_process_hotkey_hint(text.into()),
            HotkeySlot::SetupDictation => self.ui.set_setup_hotkey_hint(text.into()),
        }
    }

    fn start_hotkey_recording(&mut self, slot: HotkeySlot) {
        if self.recording.is_some() {
            return;
        }
        app_ops::pause_hotkeys(&self.app, true);
        self.hotkey_recording_seq += 1;
        self.hotkey_message_gen += 1;
        self.recording = Some(HotkeyRecording {
            slot,
            pressed_keys: Vec::new(),
            stroke_keys: Vec::new(),
            pressed_mouse: None,
        });
        match slot {
            HotkeySlot::Dictation => self.ui.set_recording_hotkey_slot("dictation".into()),
            HotkeySlot::Ask => self.ui.set_recording_hotkey_slot("ask".into()),
            HotkeySlot::SelectEdit => self.ui.set_recording_hotkey_slot("selectedit".into()),
            HotkeySlot::PostProcess => self.ui.set_recording_hotkey_slot("postprocess".into()),
            HotkeySlot::SetupDictation => self.ui.set_setup_recording_hotkey(true),
        }
        let prompt = t(&self.lang, slot.prompt_key());
        let hint = t(&self.lang, slot.prompt_hint_key());
        self.set_hotkey_display(slot, &prompt);
        self.set_hotkey_hint(slot, &hint);
        match slot {
            HotkeySlot::Dictation => self.ui.set_dictation_hotkey_hint_error(false),
            HotkeySlot::Ask => self.ui.set_ask_hotkey_hint_error(false),
            HotkeySlot::SelectEdit => self.ui.set_select_edit_hotkey_hint_error(false),
            HotkeySlot::PostProcess => self.ui.set_post_process_hotkey_hint_error(false),
            HotkeySlot::SetupDictation => self.ui.set_setup_hotkey_hint_error(false),
        }
        self.install_capture_hook();
    }

    fn install_capture_hook(&self) {
        self.win.set_capture_hook(Some(Box::new(|input| {
            super::post(move |ctrl| ctrl.on_capture_input(input));
            true
        })));
    }

    fn cancel_hotkey_recording(&mut self) {
        if self.recording.take().is_none() {
            return;
        }
        self.hotkey_recording_seq += 1;
        self.hotkey_message_gen += 1;
        self.win.set_capture_hook(None);
        app_ops::pause_hotkeys(&self.app, false);
        self.render_hotkeys_idle();
        self.update_enabled_hints();
    }

    fn finish_hotkey_recording_success(&mut self) {
        self.recording = None;
        self.hotkey_recording_seq += 1;
        self.hotkey_message_gen += 1;
        self.win.set_capture_hook(None);
        app_ops::pause_hotkeys(&self.app, false);
        self.render_hotkeys_idle();
        self.update_enabled_hints();
    }

    fn hotkey_problem(&self, slot: HotkeySlot, hotkey: &str) -> Option<String> {
        if slot.single_modifier() && hotkey.trim().eq_ignore_ascii_case("Super") {
            return Some(t(&self.lang, "recording.winAlone"));
        }
        if !slot.modifiers_alone()
            && hotkey
                .split('+')
                .all(|key| matches!(key, "Ctrl" | "Alt" | "Shift" | "Super"))
        {
            return Some(t(&self.lang, "hotkeys.needKey"));
        }
        if let Some((other, _)) = slot
            .others(&self.settings)
            .into_iter()
            .find(|(_, other)| hotkey.eq_ignore_ascii_case(other))
        {
            return Some(t(&self.lang, taken_hotkey_key(other)));
        }
        None
    }

    fn complain_hotkey(&mut self, slot: HotkeySlot, message: String) {
        self.hotkey_message_gen += 1;
        let gen = self.hotkey_message_gen;
        self.set_hotkey_display(slot, &message);
        let prompt = t(&self.lang, slot.prompt_key());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            super::post(move |ctrl| {
                if ctrl.hotkey_message_gen != gen {
                    return;
                }
                let Some(recording) = ctrl.recording.as_ref() else {
                    return;
                };
                if recording.slot == slot && recording.stroke_keys.is_empty() {
                    ctrl.set_hotkey_display(slot, &prompt);
                }
            });
        });
    }

    fn save_recorded_hotkey(&mut self, slot: HotkeySlot, hotkey: String) {
        let Some(recording) = self.recording.as_ref() else {
            return;
        };
        if recording.slot != slot {
            return;
        }
        // Listeners are removed before the save; the hook must not see the
        // release of the hotkey that was just recorded.
        self.win.set_capture_hook(None);
        let previous = slot.current(&self.settings);
        slot.set(&mut self.settings, hotkey.clone());
        self.set_hotkey_display(slot, &format_hotkey(&self.lang, &hotkey));
        match self.save_settings() {
            Ok(()) => {
                self.finish_hotkey_recording_success();
            }
            Err(_) => {
                slot.set(&mut self.settings, previous.clone());
                self.hotkey_message_gen += 1;
                let seq = self.hotkey_recording_seq;
                let error_text = t(&self.lang, "recording.saveError");
                self.set_hotkey_display(slot, &error_text);
                // Hotkeys stay paused while the error shows, then cleanup restores them
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1200));
                    super::post(move |ctrl| {
                        if ctrl.hotkey_recording_seq == seq && ctrl.recording.is_some() {
                            ctrl.finish_hotkey_recording_success();
                        }
                    });
                });
            }
        }
    }

    fn on_capture_input(&mut self, input: CaptureInput) {
        let Some(recording) = self.recording.as_ref() else {
            return;
        };
        let slot = recording.slot;
        match input {
            CaptureInput::Key {
                vk,
                extended,
                pressed,
                ..
            } => {
                if pressed {
                    if vk == 0x1B && recording.pressed_keys.is_empty() {
                        self.cancel_hotkey_recording();
                        return;
                    }
                    let Some(name) = capture_key_name(vk, extended) else {
                        return;
                    };
                    let (display_text, should_cancel) = {
                        let recording = self.recording.as_mut().expect("recording");
                        if recording.pressed_keys.len() >= 3
                            && !recording.pressed_keys.iter().any(|k| k == &name)
                        {
                            return;
                        }
                        if !recording.pressed_keys.iter().any(|k| k == &name) {
                            recording.pressed_keys.push(name.clone());
                        }
                        if !recording.stroke_keys.iter().any(|k| k == &name) {
                            recording.stroke_keys.push(name);
                        }
                        let shown: Vec<String> = recording
                            .stroke_keys
                            .iter()
                            .map(|key| format_key(&self.lang, key))
                            .collect();
                        let text = format!(
                            "{}{}",
                            shown.join("+"),
                            if recording.stroke_keys.len() < 2 {
                                " + ..."
                            } else {
                                ""
                            }
                        );
                        (text, false)
                    };
                    if should_cancel {
                        self.cancel_hotkey_recording();
                        return;
                    }
                    self.hotkey_message_gen += 1;
                    self.set_hotkey_display(slot, &display_text);
                } else {
                    let Some(name) = capture_key_name(vk, extended) else {
                        return;
                    };
                    let keys = self
                        .recording
                        .as_ref()
                        .map(|r| r.stroke_keys.clone())
                        .unwrap_or_default();
                    let alone = keys.len() == 1
                        && slot.single_modifier()
                        && matches!(keys[0].as_str(), "Ctrl" | "Alt" | "Shift");
                    if (2..=3).contains(&keys.len()) || alone {
                        let hotkey = sort_hotkey_keys(&keys);
                        if let Some(why) = self.hotkey_problem(slot, &hotkey) {
                            if let Some(recording) = self.recording.as_mut() {
                                recording.stroke_keys.clear();
                                recording.pressed_keys.retain(|k| k != &name);
                            }
                            self.complain_hotkey(slot, why);
                        } else {
                            self.save_recorded_hotkey(slot, hotkey);
                        }
                        return;
                    }
                    let (complain, stroke_empty) = {
                        let recording = self.recording.as_mut().expect("recording");
                        recording.pressed_keys.retain(|k| k != &name);
                        if recording.pressed_keys.is_empty() && !recording.stroke_keys.is_empty() {
                            recording.stroke_keys.clear();
                            (true, true)
                        } else {
                            (false, false)
                        }
                    };
                    if complain && stroke_empty {
                        let lone_modifier = keys.len() == 1
                            && matches!(keys[0].as_str(), "Ctrl" | "Alt" | "Shift" | "Super");
                        let why = if !slot.single_modifier() {
                            "recording.needKeys"
                        } else if lone_modifier && keys[0] == "Super" {
                            "recording.winAlone"
                        } else {
                            "recording.needModifier"
                        };
                        let message = t(&self.lang, why);
                        self.complain_hotkey(slot, message);
                    }
                }
            }
            CaptureInput::Mouse { button, pressed } => match button {
                CaptureMouseButton::Left | CaptureMouseButton::Right => {
                    if pressed {
                        self.cancel_hotkey_recording();
                    }
                }
                CaptureMouseButton::Middle
                | CaptureMouseButton::Back
                | CaptureMouseButton::Forward => {
                    if pressed {
                        let (empty, cancel) = {
                            let recording = self.recording.as_mut().expect("recording");
                            if recording.pressed_keys.is_empty() {
                                recording.pressed_mouse = Some(button);
                                (true, false)
                            } else {
                                (false, true)
                            }
                        };
                        if cancel && !empty {
                            self.cancel_hotkey_recording();
                        }
                    } else {
                        let was_pressed = self
                            .recording
                            .as_ref()
                            .is_some_and(|r| r.pressed_mouse == Some(button));
                        if was_pressed {
                            if let Some(recording) = self.recording.as_mut() {
                                recording.pressed_mouse = None;
                            }
                            let hotkey = match button {
                                CaptureMouseButton::Middle => "MouseMiddle",
                                CaptureMouseButton::Back => "MouseBack",
                                CaptureMouseButton::Forward => "MouseForward",
                                _ => "",
                            };
                            if let Some(why) = self.hotkey_problem(slot, hotkey) {
                                self.complain_hotkey(slot, why);
                            } else {
                                self.save_recorded_hotkey(slot, hotkey.to_string());
                            }
                        }
                    }
                }
            },
        }
    }

    fn on_escape_key(&mut self) {
        if self.recording.is_some() {
            self.cancel_hotkey_recording();
            return;
        }
        if self.editing_custom.get() {
            return;
        }
        if !self.active_dropdown_id().is_empty() {
            self.ui.set_active_dropdown_id("".into());
            return;
        }
        if self.ui.get_settings_open() {
            self.close_settings();
        }
    }

    // ── Pickers / providers ────────────────────────────────

    fn picker_provider(&self, sec: PickerSection) -> PostProvider {
        match sec {
            PickerSection::Post => self.settings.post_process.provider,
            PickerSection::Ask => self.settings.quick_ask.provider,
            PickerSection::Select => self.settings.select_edit.provider,
        }
    }

    fn set_picker_provider(&mut self, sec: PickerSection, provider: PostProvider) {
        match sec {
            PickerSection::Post => self.settings.post_process.provider = provider,
            PickerSection::Ask => self.settings.quick_ask.provider = provider,
            PickerSection::Select => self.settings.select_edit.provider = provider,
        }
    }

    fn picker_polza_provider(&self, sec: PickerSection) -> String {
        match sec {
            PickerSection::Post => self.settings.post_process.polza.provider_id.clone(),
            PickerSection::Ask => self.settings.quick_ask.polza.provider_id.clone(),
            PickerSection::Select => self.settings.select_edit.polza.provider_id.clone(),
        }
    }

    fn picker_model(&self, sec: PickerSection, provider: PostProvider) -> String {
        fn get<'a>(models: (&'a ProviderModel, &'a ProviderModel, &'a ProviderModel, &'a ProviderModel), p: PostProvider) -> &'a ProviderModel {
            match p {
                PostProvider::Gemini => models.0,
                PostProvider::Mistral => models.1,
                PostProvider::Groq => models.2,
                PostProvider::Polza => models.3,
            }
        }
        match sec {
            PickerSection::Post => {
                let c = &self.settings.post_process;
                get((&c.gemini, &c.mistral, &c.groq, &c.polza), provider).model.clone()
            }
            PickerSection::Ask => {
                let c = &self.settings.quick_ask;
                get((&c.gemini, &c.mistral, &c.groq, &c.polza), provider).model.clone()
            }
            PickerSection::Select => {
                let c = &self.settings.select_edit;
                get((&c.gemini, &c.mistral, &c.groq, &c.polza), provider).model.clone()
            }
        }
    }

    fn set_picker_model(&mut self, sec: PickerSection, provider: PostProvider, model: String) {
        fn set(models: (&mut ProviderModel, &mut ProviderModel, &mut ProviderModel, &mut ProviderModel), p: PostProvider, model: String) {
            match p {
                PostProvider::Gemini => models.0.model = model,
                PostProvider::Mistral => models.1.model = model,
                PostProvider::Groq => models.2.model = model,
                PostProvider::Polza => models.3.model = model,
            }
        }
        match sec {
            PickerSection::Post => {
                let c = &mut self.settings.post_process;
                set((&mut c.gemini, &mut c.mistral, &mut c.groq, &mut c.polza), provider, model);
            }
            PickerSection::Ask => {
                let c = &mut self.settings.quick_ask;
                set((&mut c.gemini, &mut c.mistral, &mut c.groq, &mut c.polza), provider, model);
            }
            PickerSection::Select => {
                let c = &mut self.settings.select_edit;
                set((&mut c.gemini, &mut c.mistral, &mut c.groq, &mut c.polza), provider, model);
            }
        }
    }

    fn render_picker(&mut self, sec: PickerSection, reset_search: bool) {
        let provider = self.picker_provider(sec);
        let label = provider_label(provider).to_string();
        let selected_model = self.picker_model(sec, provider);
        let polza_provider = self.picker_polza_provider(sec);
        let state = self.pickers.get(&sec).expect("picker state exists");
        let view = state
            .views
            .get(&provider)
            .cloned()
            .unwrap_or(PickerView::NeedKey);
        let all_models: Vec<ModelInfo> = state
            .loaded
            .get(&provider)
            .map(|(_, models)| models.clone())
            .unwrap_or_default();
        let models: Vec<ModelInfo> = if matches!(view, PickerView::Ready) {
            all_models.clone()
        } else {
            Vec::new()
        };
        let search = if reset_search {
            String::new()
        } else {
            match sec {
                PickerSection::Post => self.ui.get_post_model_search().to_string(),
                PickerSection::Ask => self.ui.get_ask_model_search().to_string(),
                PickerSection::Select => self.ui.get_select_model_search().to_string(),
            }
        };
        let query = search.trim().to_lowercase();
        let shown: Vec<ModelInfo> = if query.is_empty() {
            models.clone()
        } else {
            models
                .iter()
                .filter(|m| {
                    m.id.to_lowercase().contains(&query) || m.name.to_lowercase().contains(&query)
                })
                .cloned()
                .collect()
        };
        let options: Vec<ui::ModelOption> = shown
            .iter()
            .map(|m| ui::ModelOption {
                id: m.id.clone().into(),
                name: m.name.clone().into(),
                has_distinct_id: m.name != m.id,
            })
            .collect();
        let (status, status_error, loading) = match &view {
            PickerView::NeedKey => (t(&self.lang, "post.needKey"), false, false),
            PickerView::Loading => (t(&self.lang, "post.loading"), false, true),
            PickerView::Error(error) => (
                tf(&self.lang, "post.loadError", &[("error", error)]),
                true,
                false,
            ),
            PickerView::Ready if shown.is_empty() => {
                (t(&self.lang, "post.nothingFound"), false, false)
            }
            PickerView::Ready => (String::new(), false, false),
        };
        let current_label = if selected_model.is_empty() {
            t(&self.lang, "post.modelNone")
        } else {
            let name = all_models
                .iter()
                .find(|m| m.id == selected_model)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| selected_model.clone());
            tf(&self.lang, "post.modelChosen", &[("name", &name)])
        };
        match sec {
            PickerSection::Post => {
                self.ui.set_post_provider(provider.id().into());
                self.ui.set_post_provider_label(label.into());
                if self.ui.get_post_polza_provider().as_str() != polza_provider {
                    self.ui.set_post_polza_provider(polza_provider.into());
                }
                if reset_search {
                    self.ui.set_post_model_search("".into());
                }
                self.ui.set_post_model_id(selected_model.into());
                self.ui.set_post_model_current_label(current_label.into());
                self.ui.set_post_model_options(model_rc(options));
                self.ui.set_post_model_status(status.into());
                self.ui.set_post_model_status_error(status_error);
                self.ui.set_post_model_loading(loading);
            }
            PickerSection::Ask => {
                self.ui.set_ask_provider(provider.id().into());
                self.ui.set_ask_provider_label(label.into());
                if self.ui.get_ask_polza_provider().as_str() != polza_provider {
                    self.ui.set_ask_polza_provider(polza_provider.into());
                }
                if reset_search {
                    self.ui.set_ask_model_search("".into());
                }
                self.ui.set_ask_model_id(selected_model.into());
                self.ui.set_ask_model_current_label(current_label.into());
                self.ui.set_ask_model_options(model_rc(options));
                self.ui.set_ask_model_status(status.into());
                self.ui.set_ask_model_status_error(status_error);
                self.ui.set_ask_model_loading(loading);
            }
            PickerSection::Select => {
                self.ui.set_select_provider(provider.id().into());
                self.ui.set_select_provider_label(label.into());
                if self.ui.get_select_polza_provider().as_str() != polza_provider {
                    self.ui.set_select_polza_provider(polza_provider.into());
                }
                if reset_search {
                    self.ui.set_select_model_search("".into());
                }
                self.ui.set_select_model_id(selected_model.into());
                self.ui.set_select_model_current_label(current_label.into());
                self.ui.set_select_model_options(model_rc(options));
                self.ui.set_select_model_status(status.into());
                self.ui.set_select_model_status_error(status_error);
                self.ui.set_select_model_loading(loading);
            }
        }
    }

    fn load_models(&mut self, sec: PickerSection, force: bool) {
        let provider = self.picker_provider(sec);
        let key = self.settings.api_keys.model(provider).trim().to_string();
        if key.is_empty() {
            if let Some(state) = self.pickers.get_mut(&sec) {
                state.views.insert(provider, PickerView::NeedKey);
            }
            self.render_picker(sec, false);
            return;
        }
        let ready_with_key = {
            let state = &self.pickers[&sec];
            matches!(state.views.get(&provider), Some(PickerView::Ready))
                && state
                    .loaded
                    .get(&provider)
                    .is_some_and(|(loaded_key, _)| loaded_key == &key)
        };
        if !force && ready_with_key {
            self.render_picker(sec, false);
            return;
        }
        let request_id = {
            let state = self.pickers.get_mut(&sec).expect("picker state");
            state.request_id += 1;
            let id = state.request_id;
            state.views.insert(provider, PickerView::Loading);
            id
        };
        self.render_picker(sec, false);
        let app = self.app.clone();
        crate::app::spawn(async move {
            let result = app_ops::list_models_for(&app, provider, Some(key.clone())).await;
            super::post(move |ctrl| ctrl.on_models_loaded(sec, request_id, provider, key, result));
        });
    }

    fn on_models_loaded(
        &mut self,
        sec: PickerSection,
        request_id: u64,
        provider: PostProvider,
        key: String,
        result: Result<Vec<ModelInfo>, String>,
    ) {
        let current_request = self.pickers.get(&sec).map_or(0, |s| s.request_id);
        if request_id != current_request {
            return;
        }
        {
            let state = self.pickers.get_mut(&sec).expect("picker state");
            match result {
                Ok(models) => {
                    state.loaded.insert(provider, (key, models));
                    state.views.insert(provider, PickerView::Ready);
                }
                Err(error) => {
                    state.views.insert(provider, PickerView::Error(error));
                }
            }
        }
        if self.picker_provider(sec) == provider {
            self.render_picker(sec, false);
        }
    }

    fn on_provider_picked(&mut self, sec: PickerSection, provider: PostProvider) {
        self.set_picker_provider(sec, provider);
        self.save_quietly();
        match sec {
            PickerSection::Post => self.reset_nothink(NoThinkSection::Post),
            PickerSection::Select => self.reset_nothink(NoThinkSection::Select),
            PickerSection::Ask => {}
        }
        self.render_picker(sec, true);
        self.load_models(sec, false);
    }

    fn on_model_selected(&mut self, sec: PickerSection, id: &str) {
        let provider = self.picker_provider(sec);
        self.set_picker_model(sec, provider, id.to_string());
        self.save_quietly();
        self.render_picker(sec, false);
        match sec {
            PickerSection::Post => self.reset_nothink(NoThinkSection::Post),
            PickerSection::Select => self.reset_nothink(NoThinkSection::Select),
            PickerSection::Ask => {}
        }
    }

    // ── NoThink tester ─────────────────────────────────────

    fn nothink_target(&self, sec: NoThinkSection) -> (PostProvider, String, String, String, String) {
        let (provider, model, polza_provider) = match sec {
            NoThinkSection::Post => {
                let c = &self.settings.post_process;
                let p = c.provider;
                let model = match p {
                    PostProvider::Gemini => c.gemini.model.clone(),
                    PostProvider::Mistral => c.mistral.model.clone(),
                    PostProvider::Groq => c.groq.model.clone(),
                    PostProvider::Polza => c.polza.model.clone(),
                };
                (p, model, c.polza.provider_id.clone())
            }
            NoThinkSection::Select => {
                let c = &self.settings.select_edit;
                let p = c.provider;
                let model = match p {
                    PostProvider::Gemini => c.gemini.model.clone(),
                    PostProvider::Mistral => c.mistral.model.clone(),
                    PostProvider::Groq => c.groq.model.clone(),
                    PostProvider::Polza => c.polza.model.clone(),
                };
                (p, model, c.polza.provider_id.clone())
            }
        };
        let model_trim = model.trim().to_string();
        let model_shown = if model_trim.is_empty() {
            t(&self.lang, "post.modelNone")
        } else {
            model_trim.clone()
        };
        let sub = if provider == PostProvider::Polza {
            let v = polza_provider.trim();
            if v.is_empty() {
                t(&self.lang, "ask.noThinkAutoProvider")
            } else {
                v.to_string()
            }
        } else {
            String::new()
        };
        let target = [provider_label(provider).to_string(), model_shown, sub]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        (provider, model_trim, polza_provider, target, String::new())
    }

    fn render_nothink(&mut self, sec: NoThinkSection) {
        let (provider, _model, _polza, target, _) = self.nothink_target(sec);
        let mode = match sec {
            NoThinkSection::Post => normalize_nothink_mode_str(self.settings.post_process.no_think_mode),
            NoThinkSection::Select => normalize_nothink_mode_str(self.settings.select_edit.no_think_mode),
        };
        let state = &self.nothink[&sec];
        let testing = state.testing;
        let (text, outcome) = match &state.result {
            TestResult::None => (String::new(), "idle"),
            TestResult::Reasoning => (t(&self.lang, "ask.noThinkReasoning"), "reasoning"),
            TestResult::NoReasoning => {
                (t(&self.lang, "ask.noThinkNoReasoning"), "no-reasoning")
            }
            TestResult::Error(error) => (
                tf(&self.lang, "ask.noThinkTestFailed", &[("error", error)]),
                "reasoning",
            ),
        };
        let _ = provider;
        match sec {
            NoThinkSection::Post => {
                self.ui.set_post_nothink_mode_label(mode.into());
                self.ui
                    .set_post_nothink_test_target(target.into());
                self.ui.set_post_nothink_testing(testing);
                self.ui
                    .set_post_nothink_test_result(text.into());
                self.ui.set_post_nothink_test_outcome(outcome.into());
            }
            NoThinkSection::Select => {
                self.ui.set_select_nothink_mode_label(mode.into());
                self.ui
                    .set_select_nothink_test_target(target.into());
                self.ui.set_select_nothink_testing(testing);
                self.ui
                    .set_select_nothink_test_result(text.into());
                self.ui
                    .set_select_nothink_test_outcome(outcome.into());
            }
        }
    }

    fn reset_nothink(&mut self, sec: NoThinkSection) {
        if let Some(state) = self.nothink.get_mut(&sec) {
            state.revision += 1;
            state.result = TestResult::None;
        }
        self.render_nothink(sec);
    }

    fn run_nothink_test(&mut self, sec: NoThinkSection) {
        if self.nothink[&sec].testing {
            return;
        }
        let (provider, model, polza_provider, _, _) = self.nothink_target(sec);
        let mode = match sec {
            NoThinkSection::Post => self.settings.post_process.no_think_mode,
            NoThinkSection::Select => self.settings.select_edit.no_think_mode,
        };
        let sub_provider = if provider == PostProvider::Polza {
            polza_provider
        } else {
            String::new()
        };
        let api_key = self.settings.api_keys.model(provider).to_string();
        let revision = {
            let state = self.nothink.get_mut(&sec).expect("nothink state");
            state.revision += 1;
            let r = state.revision;
            state.testing = true;
            state.result = TestResult::None;
            r
        };
        self.render_nothink(sec);
        crate::app::spawn(async move {
            let result =
                app_ops::test_no_think(provider, &api_key, &model, &sub_provider, mode).await;
            super::post(move |ctrl| ctrl.on_nothink_result(sec, revision, result));
        });
    }

    fn on_nothink_result(
        &mut self,
        sec: NoThinkSection,
        revision: u64,
        result: Result<bool, String>,
    ) {
        if let Some(state) = self.nothink.get_mut(&sec) {
            if state.revision == revision {
                state.result = match result {
                    Ok(true) => TestResult::Reasoning,
                    Ok(false) => TestResult::NoReasoning,
                    Err(error) => TestResult::Error(error),
                };
            }
            state.testing = false;
        }
        self.render_nothink(sec);
    }

    // ── Status, updates, logs ──────────────────────────────

    /// The sidebar status as (state, short pill label, optional detail).
    /// The pill stays one line high; long texts only go into the detail.
    fn status_parts(lang: &str, status: &StatusView) -> (&'static str, String, String) {
        match status {
            StatusView::Ready => ("ready", t(lang, "status.ready"), String::new()),
            StatusView::Recording => (
                "recording",
                t(lang, "status.recording"),
                String::new(),
            ),
            StatusView::Transcribing => (
                "transcribing",
                t(lang, "status.transcribing"),
                String::new(),
            ),
            StatusView::Error(error) => ("error", t(lang, "status.error"), error.clone()),
            StatusView::Paused => (
                "paused",
                t(lang, "status.hotkeyOff"),
                t(lang, "status.hotkeyOffHint"),
            ),
            StatusView::Notice { engine, error } => (
                "notice",
                t(lang, "status.fallback"),
                tf(lang, "status.fallbackDetail", &[("engine", engine), ("error", error)]),
            ),
        }
    }

    fn render_status(&self) {
        let (state, label, detail) = Self::status_parts(&self.lang, &self.status);
        self.ui.set_status_state(state.into());
        self.ui.set_status_label(label.into());
        self.ui.set_status_detail(detail.into());
    }

    fn idle_status(&self) -> StatusView {
        if self.hotkey_enabled {
            StatusView::Ready
        } else {
            StatusView::Paused
        }
    }

    fn set_status(&mut self, view: StatusView) {
        self.status = view;
        self.render_status();
    }

    fn schedule_status_reset(&mut self) {
        self.status_reset_gen += 1;
        let gen = self.status_reset_gen;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(12));
            super::post(move |ctrl| {
                if ctrl.status_reset_gen == gen {
                    let idle = ctrl.idle_status();
                    ctrl.set_status(idle);
                }
            });
        });
    }

    fn render_update(&mut self) {
        let update_badge = if let Some(update) = &self.update {
            match &self.update_download {
                Some(UpdateDownload::Downloading { downloaded, total }) => {
                    match update_percent(*downloaded, *total) {
                        Some(percent) => tf(
                            &self.lang,
                            "sidebar.updateDownloading",
                            &[("percent", &percent.to_string())],
                        ),
                        None => t(&self.lang, "sidebar.updateDownloadingNoPercent"),
                    }
                }
                Some(UpdateDownload::Installing) => t(&self.lang, "sidebar.updateInstalling"),
                _ => tf(&self.lang, "sidebar.update", &[("version", &update.version)]),
            }
        } else {
            String::new()
        };
        self.ui.set_update_badge_text(update_badge.into());
        let (hint, accent, action, checking) = if let Some(update) = &self.update {
            let action = t(&self.lang, "general.updatesOpen");
            match &self.update_download {
                Some(UpdateDownload::Downloading { downloaded, total }) => {
                    let text = match update_percent(*downloaded, *total) {
                        Some(percent) => tf(
                            &self.lang,
                            "general.updatesDownloadingPercent",
                            &[("percent", &percent.to_string())],
                        ),
                        None => t(&self.lang, "general.updatesDownloading"),
                    };
                    (text, true, action, true)
                }
                Some(UpdateDownload::Installing) => (
                    t(&self.lang, "general.updatesInstalling"),
                    true,
                    action,
                    true,
                ),
                Some(UpdateDownload::Failed(error)) => (
                    tf(&self.lang, "general.updatesFailed", &[("error", error)]),
                    true,
                    action,
                    false,
                ),
                None => (
                    tf(
                        &self.lang,
                        "general.updatesAvailable",
                        &[("version", &update.version)],
                    ),
                    true,
                    action,
                    false,
                ),
            }
        } else {
            match &self.update_check {
                UpdateCheck::Checking => (
                    t(&self.lang, "general.updatesChecking"),
                    false,
                    t(&self.lang, "general.updatesCheck"),
                    true,
                ),
                UpdateCheck::Latest => (
                    t(&self.lang, "general.updatesLatest"),
                    false,
                    t(&self.lang, "general.updatesCheck"),
                    false,
                ),
                UpdateCheck::Error(error) => (
                    tf(&self.lang, "general.updatesError", &[("error", error)]),
                    true,
                    t(&self.lang, "general.updatesCheck"),
                    false,
                ),
                UpdateCheck::Idle => (
                    t(&self.lang, "general.updatesHint"),
                    false,
                    t(&self.lang, "general.updatesCheck"),
                    false,
                ),
            }
        };
        self.ui.set_basics_updates_hint(hint.into());
        self.ui.set_basics_updates_note_accent(accent);
        self.ui
            .set_basics_updates_action_text(action.into());
        self.ui.set_basics_updates_checking(checking);
        self.ui
            .set_basics_update_ready_to_download(self.update.is_some());
    }

    fn open_update(&self) {
        app_ops::start_update_install(&self.app);
    }

    fn check_updates_now(&mut self) {
        if self.update.is_some() {
            self.open_update();
            return;
        }
        self.update_check = UpdateCheck::Checking;
        self.render_update();
        let app = self.app.clone();
        crate::app::spawn(async move {
            let result = app_ops::run_update_check(&app).await;
            super::post(move |ctrl| ctrl.on_update_checked(result));
        });
    }

    fn on_update_checked(&mut self, result: Result<Option<UpdateInfo>, String>) {
        match result {
            Ok(update) => {
                self.update = update;
                self.update_download = self.app.update_download();
                self.update_check = if self.update.is_some() {
                    UpdateCheck::Idle
                } else {
                    UpdateCheck::Latest
                };
            }
            Err(error) => {
                self.update_check = UpdateCheck::Error(error);
            }
        }
        self.render_update();
    }

    fn is_developer_tab_shown(&self) -> bool {
        self.ui.get_settings_open() && self.ui.get_settings_active_tab() == 3
    }

    fn reset_log_view(&mut self) {
        self.log_entries.clear();
        self.seen_log_ids.clear();
        self.level_counts = [0; 4];
        self.unseen_errors = 0;
        self.ui.set_unseen_errors(0);
        self.render_logs(false);
    }

    fn load_logs(&mut self) {
        let fetched = logger::entries();
        let last_id = fetched.iter().map(|e| e.id).max().unwrap_or(0);
        let newer: Vec<LogEntry> = self
            .log_entries
            .iter()
            .filter(|entry| entry.id > last_id)
            .cloned()
            .collect();
        self.log_entries.clear();
        self.seen_log_ids.clear();
        self.level_counts = [0; 4];
        self.unseen_errors = 0;
        self.ui.set_unseen_errors(0);
        self.log_entries.extend(fetched);
        self.log_entries.extend(newer);
        let entries = self.log_entries.clone();
        for entry in &entries {
            self.track_log_entry(entry);
        }
        self.trim_log_entries();
        self.render_logs(true);
    }

    fn level_index(level: &str) -> usize {
        match level {
            "error" => 0,
            "warn" => 1,
            "info" => 2,
            "debug" => 3,
            _ => 2,
        }
    }

    fn track_log_entry(&mut self, entry: &LogEntry) {
        self.seen_log_ids.insert(entry.id);
        let idx = Self::level_index(&entry.level);
        self.level_counts[idx] += 1;
    }

    fn trim_log_entries(&mut self) {
        const MAX_LOG_ENTRIES: usize = 5000;
        while self.log_entries.len() > MAX_LOG_ENTRIES {
            let removed = self.log_entries.remove(0);
            self.seen_log_ids.remove(&removed.id);
            let idx = Self::level_index(&removed.level);
            self.level_counts[idx] = self.level_counts[idx].saturating_sub(1);
        }
    }

    fn log_matches(&self, entry: &LogEntry) -> bool {
        let level_ok = match self.log_level_filter {
            1 => entry.level == "error",
            2 => entry.level == "warn",
            3 => entry.level == "info",
            4 => entry.level == "debug",
            _ => true,
        };
        if !level_ok {
            return false;
        }
        if self.log_search.is_empty() {
            return true;
        }
        format!("{} {}", entry.source, entry.message)
            .to_lowercase()
            .contains(&self.log_search)
    }

    fn render_logs(&mut self, scroll_bottom: bool) {
        let total = self.log_entries.len();
        let counts = self.level_counts;
        let items: Vec<ui::LogItem> = self
            .log_entries
            .iter()
            .filter(|entry| self.log_matches(entry))
            .map(|entry| ui::LogItem {
                time: format_time_ms(entry.ts).into(),
                level: entry.level.to_uppercase().into(),
                level_short: match entry.level.as_str() {
                    "error" => "ERR",
                    "warn" => "WRN",
                    "info" => "INF",
                    "debug" => "DBG",
                    _ => "INF",
                }
                .into(),
                source: entry.source.clone().into(),
                message: entry.message.clone().into(),
            })
            .collect();
        self.ui.set_log_items(model_rc(items));
        self.ui.set_log_count_all(total.to_string().into());
        self.ui.set_log_count_error(counts[0].to_string().into());
        self.ui.set_log_count_warn(counts[1].to_string().into());
        self.ui.set_log_count_info(counts[2].to_string().into());
        self.ui.set_log_count_debug(counts[3].to_string().into());
        self.ui.set_log_error_count(counts[0] as i32);
        self.ui.set_total_log_count(total as i32);
        if scroll_bottom {
            self.ui.invoke_scroll_logs_to_bottom();
        }
    }

    fn add_log_entry(&mut self, entry: LogEntry) {
        if !self.dev_mode || self.seen_log_ids.contains(&entry.id) {
            return;
        }
        let was_at_bottom = self.ui.get_log_at_bottom();
        let is_error = entry.level == "error";
        self.log_entries.push(entry.clone());
        self.track_log_entry(&entry);
        self.trim_log_entries();
        if is_error && !self.is_developer_tab_shown() {
            self.unseen_errors += 1;
            self.ui.set_unseen_errors(self.unseen_errors as i32);
        }
        self.render_logs(false);
        if was_at_bottom {
            self.ui.invoke_scroll_logs_to_bottom();
        } else {
            self.ui.set_log_at_bottom(false);
        }
    }

    fn copy_to_clipboard(&self, text: &str) -> bool {
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("Clipboard copy failed: {}", e);
                false
            }
        }
    }

    fn flash_log_copy(&mut self, text: String) {
        self.log_copy_label = text;
        self.ui
            .set_log_copy_label(self.log_copy_label.clone().into());
        self.log_copy_flash_gen += 1;
        let gen = self.log_copy_flash_gen;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            super::post(move |ctrl| {
                if ctrl.log_copy_flash_gen == gen {
                    let label = t(&ctrl.lang, "developer.copy");
                    ctrl.log_copy_label = label.clone();
                    ctrl.ui.set_log_copy_label(label.into());
                }
            });
        });
    }

    // ── Local recognition ──────────────────────────────────

    fn refresh_local_status_only(&mut self) {
        let status = self.app.local_engine().status();
        let keys: Vec<String> = self.downloads.keys().cloned().collect();
        for key in keys {
            if !status.downloads.iter().any(|d| d.key == key) {
                self.downloads.remove(&key);
            }
        }
        for progress in status.downloads.clone() {
            if !self.downloads.contains_key(&progress.key) {
                self.downloads.insert(progress.key.clone(), progress);
            }
        }
        self.local_status = Some(status);
    }

    fn refresh_local(&mut self) {
        self.refresh_local_status_only();
        self.render_local();
    }

    fn current_backend(&self, status: &LocalStatus) -> Backend {
        if let Some(backend) = Backend::parse(&self.settings.local_backend) {
            if status
                .backends
                .iter()
                .find(|b| b.id == backend)
                .is_some_and(|b| b.available)
            {
                return backend;
            }
        }
        status.recommended
    }

    fn is_local_model_installed(&self, id: &str) -> bool {
        let Some(status) = self.local_status.as_ref() else {
            return false;
        };
        if let Some(pack_id) = tiny_catalog::strip_prefix(id) {
            return status
                .tiny_packs
                .iter()
                .find(|p| p.id == pack_id)
                .is_some_and(|p| p.installed);
        }
        status
            .models
            .iter()
            .find(|m| m.id == id)
            .is_some_and(|m| m.installed)
    }

    fn first_installed_local_model(&self) -> Option<String> {
        let status = self.local_status.as_ref()?;
        if let Some(model) = status.models.iter().find(|m| m.installed) {
            return Some(model.id.clone());
        }
        status
            .tiny_packs
            .iter()
            .find(|p| p.installed)
            .map(|p| tiny_catalog::model_key(&p.id))
    }

    fn render_local(&mut self) {
        let Some(status) = self.local_status.clone() else {
            return;
        };
        let lang = self.lang.clone();
        self.ui.set_local_supported(status.supported);
        let chosen = self.settings.local_model.clone();
        let mut models = Vec::new();
        let mut setup_models = Vec::new();
        for model in &status.models {
            let key = format!("model:{}", model.id);
            let progress = self.downloads.get(&key).cloned();
            let error_text = self
                .local_errors
                .get(&key)
                .map(|e| tf(&lang, "local.downloadError", &[("error", e)]))
                .unwrap_or_default();
            let (downloading, installing, indeterminate, progress_value, progress_text) =
                match &progress {
                    Some(p) => {
                        let installing = p.state == "installing";
                        let downloading = p.state == "downloading";
                        let share = p
                            .total
                            .filter(|&t| t > 0)
                            .map(|t| (p.downloaded as f64 / t as f64).min(1.0) as f32)
                            .unwrap_or(0.0);
                        (
                            downloading,
                            installing,
                            installing || p.total.is_none(),
                            if installing { 1.0 } else { share },
                            progress_text(&lang, p),
                        )
                    }
                    None => (false, false, false, 0.0, String::new()),
                };
            let languages = t(&lang, &format!("local.languages.{}", model.id));
            let meta_size_text = match &progress {
                Some(p) => meta_size(&lang, p, model.size),
                None => format_size(&lang, model.size),
            };
            let meta = format!("{} · {}", languages, meta_size_text);
            let about = t(&lang, &format!("local.about.{}", model.id));
            let badge = badge_key(&model.id).map(|k| t(&lang, k)).unwrap_or_default();
            let is_default = model.installed && model.id == chosen;
            let confirming = self.confirming_delete.contains(&key);
            models.push(ui::LocalModelItem {
                id: model.id.clone().into(),
                name: model.name.clone().into(),
                badge: badge.clone().into(),
                is_default,
                about: about.clone().into(),
                meta: meta.clone().into(),
                installed: model.installed,
                downloading,
                installing,
                indeterminate,
                progress: progress_value,
                progress_text: progress_text.clone().into(),
                confirming_delete: confirming,
                error: error_text.clone().into(),
            });
            setup_models.push(ui::SetupModelItem {
                id: model.id.clone().into(),
                name: model.name.clone().into(),
                badge: badge.into(),
                about: about.into(),
                meta: meta.into(),
                selected: model.id == chosen,
                installed: model.installed,
                downloading,
                installing,
                indeterminate,
                progress: progress_value,
                progress_text: progress_text.into(),
                error: error_text.into(),
            });
        }
        self.ui.set_local_models(model_rc(models));
        self.ui.set_setup_local_models(model_rc(setup_models));

        let current = self.current_backend(&status);
        self.ui.set_local_backend_index(if current == Backend::Vulkan { 0 } else { 1 });
        let vulkan_available = status
            .backends
            .iter()
            .find(|b| b.id == Backend::Vulkan)
            .is_some_and(|b| b.available);
        self.ui.set_vulkan_available(vulkan_available);
        let fallback = status
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.fallback.clone())
            .map(|reason| tf(&lang, "local.fallback", &[("reason", &reason)]))
            .unwrap_or_default();
        self.ui.set_local_fallback_reason(fallback.into());
        let unload = unload_label(&lang, unload_policy(&self.settings));
        self.ui.set_local_unload_label(unload.into());

        let runtime_error = self.local_errors.get("runtime");
        let needed = runtime_error.is_some() || status.models.iter().any(|m| m.installed);
        let show_runtime = status.supported
            && !status.runtime.installed
            && !self.downloads.contains_key("runtime")
            && needed;
        let (message, action) = if show_runtime {
            let message = if let Some(error) = runtime_error {
                tf(&lang, "local.runtimeFailed", &[("error", error)])
            } else {
                let size = format_size(&lang, status.runtime.size);
                tf(&lang, "local.runtimeMissing", &[("size", &size)])
            };
            let action = if runtime_error.is_some() {
                t(&lang, "local.retry")
            } else {
                t(&lang, "local.download")
            };
            (message, action)
        } else {
            (String::new(), String::new())
        };
        self.ui
            .set_local_runtime_message(message.into());
        self.ui
            .set_local_runtime_action(action.into());

        let recommended = if status.supported && status.recommended == Backend::Vulkan {
            "local"
        } else {
            "groq"
        };
        self.ui
            .set_setup_recommended_engine(recommended.into());
        self.ui
            .set_setup_local_cpu_only(status.recommended == Backend::Cpu);
        if self.setup_open {
            self.render_setup();
        }
        self.render_tiny();
    }

    fn render_tiny(&mut self) {
        let Some(status) = self.local_status.clone() else {
            return;
        };
        let lang = self.lang.clone();
        self.ui.set_local_subtab_index(self.local_subtab);
        self.ui
            .set_universal_count_text(status.models.len().to_string().into());
        self.ui
            .set_tiny_total_count_text(tiny_catalog::PACKS.len().to_string().into());
        self.ui.set_tiny_auto_detect(self.settings.tiny_auto_detect);
        self.ui.set_tiny_realtime(self.settings.tiny_realtime);

        let installed_ids: HashSet<&str> = status
            .tiny_packs
            .iter()
            .filter(|p| p.installed)
            .map(|p| p.id.as_str())
            .collect();
        let installed_bytes: u64 = tiny_catalog::PACKS
            .iter()
            .filter(|p| installed_ids.contains(p.id))
            .map(|p| p.size)
            .sum();
        let installed_count = installed_ids.len();
        let total_count = tiny_catalog::PACKS.len();
        let available_count = total_count.saturating_sub(installed_count);
        self.ui.set_tiny_installed_summary(
            tf(
                &lang,
                "tiny.installedSummary",
                &[
                    ("n", &installed_count.to_string()),
                    ("total", &total_count.to_string()),
                    ("size", &format_tiny_size(&lang, installed_bytes)),
                ],
            )
            .into(),
        );
        self.ui.set_tiny_filter_index(self.tiny_filter);
        self.ui.set_tiny_count_all(total_count.to_string().into());
        self.ui
            .set_tiny_count_installed(installed_count.to_string().into());
        self.ui
            .set_tiny_count_available(available_count.to_string().into());

        let has_tiny_error = self
            .local_errors
            .keys()
            .any(|k| k.starts_with(tiny_catalog::TINY_PREFIX) || k.starts_with("tiny-helper:"));
        self.ui.set_tiny_error_banner(
            if has_tiny_error {
                t(&lang, "tiny.errorBanner")
            } else {
                String::new()
            }
            .into(),
        );

        let query = self.tiny_search.trim().to_string();
        let chosen = self.settings.local_model.clone();
        let mut items = Vec::new();
        let mut visible_selectable = false;

        for spec in tiny_catalog::PACKS {
            let installed = installed_ids.contains(spec.id);
            if self.tiny_filter == 1 && !installed {
                continue;
            }
            if self.tiny_filter == 2 && installed {
                continue;
            }
            if !spec.matches_query(&query) {
                continue;
            }
            let key = tiny_catalog::model_key(spec.id);
            let progress = self.downloads.get(&key).cloned();
            let (downloading, installing, indeterminate, progress_val, progress_str) =
                match &progress {
                    Some(p) => {
                        let installing = p.state == "installing";
                        let downloading = p.state == "downloading";
                        let share = p
                            .total
                            .filter(|&t| t > 0)
                            .map(|t| (p.downloaded as f64 / t as f64).min(1.0) as f32)
                            .unwrap_or(0.0);
                        (
                            downloading,
                            installing,
                            installing || p.total.is_none(),
                            if installing { 1.0 } else { share },
                            format_tiny_progress(&lang, p, spec.size),
                        )
                    }
                    None => (false, false, false, 0.0, String::new()),
                };
            if !downloading && !installing {
                visible_selectable = true;
            }
            let error = self
                .local_errors
                .get(&key)
                .map(|e| tf(&lang, "local.downloadError", &[("error", e)]))
                .unwrap_or_default();
            items.push(ui::TinyPackItem {
                id: spec.id.into(),
                name: spec.display_name(&lang).into(),
                size_text: format_tiny_size(&lang, spec.size).into(),
                selected: self.tiny_selected.contains(spec.id),
                installed,
                is_default: installed && chosen == key,
                downloading,
                installing,
                indeterminate,
                progress: progress_val,
                progress_text: progress_str.into(),
                confirming_delete: self.confirming_delete.contains(&key),
                error: error.into(),
            });
        }

        if let Some(model) = self.tiny_model.as_ref() {
            if model.row_count() == items.len() {
                for (idx, item) in items.into_iter().enumerate() {
                    model.set_row_data(idx, item);
                }
            } else {
                model.set_vec(items);
            }
        } else {
            let model = Rc::new(VecModel::from(items));
            self.tiny_model = Some(model.clone());
            self.ui.set_tiny_packs(ModelRc::from(model));
        }

        self.ui.set_tiny_can_select_visible(visible_selectable);
        self.ui
            .set_tiny_can_clear_selection(!self.tiny_selected.is_empty());

        let empty_text = if self.tiny_filter == 1 && query.is_empty() {
            t(&lang, "tiny.emptyInstalled")
        } else if self.tiny_filter == 2 && query.is_empty() {
            t(&lang, "tiny.emptyAllInstalled")
        } else {
            t(&lang, "tiny.emptySearch")
        };
        self.ui.set_tiny_empty_text(empty_text.into());

        let mut sel_dl_count = 0usize;
        let mut sel_dl_bytes = 0u64;
        let mut sel_del_count = 0usize;
        for id in &self.tiny_selected {
            if let Some(spec) = tiny_catalog::pack(id) {
                let key = tiny_catalog::model_key(id);
                if installed_ids.contains(spec.id) {
                    sel_del_count += 1;
                } else if !self.downloads.contains_key(&key) {
                    sel_dl_count += 1;
                    sel_dl_bytes += spec.size;
                }
            }
        }
        let active_tiny_downloads = self
            .downloads
            .keys()
            .filter(|k| k.starts_with(tiny_catalog::TINY_PREFIX))
            .count();
        let remaining_bytes: u64 = tiny_catalog::PACKS
            .iter()
            .filter(|p| {
                !installed_ids.contains(p.id)
                    && !self.downloads.contains_key(&tiny_catalog::model_key(p.id))
            })
            .map(|p| p.size)
            .sum();

        let (batch_info, dl_btn, del_btn, all_btn, show_cancel) =
            if sel_dl_count > 0 || sel_del_count > 0 {
                let info = if sel_dl_count > 0 && sel_del_count > 0 {
                    tf(
                        &lang,
                        "tiny.batchInfoBoth",
                        &[
                            ("dl", &sel_dl_count.to_string()),
                            ("size", &format_tiny_size(&lang, sel_dl_bytes)),
                            ("del", &sel_del_count.to_string()),
                        ],
                    )
                } else if sel_dl_count > 0 {
                    tf(
                        &lang,
                        "tiny.batchInfoDownload",
                        &[
                            ("dl", &sel_dl_count.to_string()),
                            ("size", &format_tiny_size(&lang, sel_dl_bytes)),
                        ],
                    )
                } else {
                    tf(
                        &lang,
                        "tiny.batchInfoDelete",
                        &[("del", &sel_del_count.to_string())],
                    )
                };
                let dl_txt = if sel_dl_count > 0 {
                    t(&lang, "tiny.batchDownloadSelected")
                } else {
                    String::new()
                };
                let del_txt = if sel_del_count > 0 {
                    if self.tiny_confirm_batch_delete {
                        t(&lang, "local.confirmDelete")
                    } else {
                        tf(
                            &lang,
                            "tiny.batchDeleteSelected",
                            &[("n", &sel_del_count.to_string())],
                        )
                    }
                } else {
                    String::new()
                };
                (info, dl_txt, del_txt, String::new(), false)
            } else if active_tiny_downloads > 0 {
                (
                    tf(
                        &lang,
                        "tiny.downloadingCount",
                        &[("n", &active_tiny_downloads.to_string())],
                    ),
                    String::new(),
                    String::new(),
                    String::new(),
                    true,
                )
            } else if remaining_bytes > 0 {
                (
                    t(&lang, "tiny.batchNone"),
                    String::new(),
                    String::new(),
                    tf(
                        &lang,
                        "tiny.batchDownloadAll",
                        &[("size", &format_tiny_size(&lang, remaining_bytes))],
                    ),
                    false,
                )
            } else {
                (
                    t(&lang, "tiny.emptyAllInstalled"),
                    String::new(),
                    String::new(),
                    String::new(),
                    false,
                )
            };

        self.ui.set_tiny_batch_info(batch_info.into());
        self.ui.set_tiny_batch_download_text(dl_btn.into());
        self.ui.set_tiny_batch_delete_text(del_btn.into());
        self.ui.set_tiny_batch_all_text(all_btn.into());
        self.ui.set_tiny_show_cancel_all(show_cancel);
    }

    fn tiny_toggle_pack(&mut self, id: &str) {
        self.tiny_confirm_batch_delete = false;
        if !self.tiny_selected.insert(id.to_string()) {
            self.tiny_selected.remove(id);
        }
        self.render_tiny();
    }

    fn tiny_select_visible(&mut self) {
        let Some(status) = self.local_status.as_ref() else {
            return;
        };
        let installed_ids: HashSet<&str> = status
            .tiny_packs
            .iter()
            .filter(|p| p.installed)
            .map(|p| p.id.as_str())
            .collect();
        let query = self.tiny_search.trim().to_string();
        self.tiny_confirm_batch_delete = false;
        for spec in tiny_catalog::PACKS {
            let installed = installed_ids.contains(spec.id);
            if self.tiny_filter == 1 && !installed {
                continue;
            }
            if self.tiny_filter == 2 && installed {
                continue;
            }
            if !spec.matches_query(&query) {
                continue;
            }
            if !self.downloads.contains_key(&tiny_catalog::model_key(spec.id)) {
                self.tiny_selected.insert(spec.id.to_string());
            }
        }
        self.render_tiny();
    }

    fn tiny_batch_download(&mut self) {
        let Some(status) = self.local_status.as_ref() else {
            return;
        };
        let installed_ids: HashSet<&str> = status
            .tiny_packs
            .iter()
            .filter(|p| p.installed)
            .map(|p| p.id.as_str())
            .collect();
        let ids: Vec<String> = self
            .tiny_selected
            .iter()
            .filter(|id| !installed_ids.contains(id.as_str()))
            .cloned()
            .collect();
        for id in &ids {
            self.local_errors.remove(&tiny_catalog::model_key(id));
        }
        let include_lid = self.settings.tiny_auto_detect;
        self.app.local_engine().download_tiny_packs(&ids, include_lid);
        self.refresh_local();
    }

    fn tiny_download_all(&mut self) {
        let Some(status) = self.local_status.as_ref() else {
            return;
        };
        let ids: Vec<String> = status
            .tiny_packs
            .iter()
            .filter(|p| !p.installed)
            .map(|p| p.id.clone())
            .collect();
        for id in &ids {
            self.local_errors.remove(&tiny_catalog::model_key(id));
        }
        let include_lid = self.settings.tiny_auto_detect;
        self.app.local_engine().download_tiny_packs(&ids, include_lid);
        self.refresh_local();
    }

    fn tiny_retry_failed(&mut self) {
        let failed: Vec<String> = self
            .local_errors
            .keys()
            .filter_map(|k| tiny_catalog::strip_prefix(k).map(str::to_string))
            .collect();
        let include_lid = self.settings.tiny_auto_detect;
        for id in &failed {
            self.local_errors.remove(&tiny_catalog::model_key(id));
        }
        self.local_errors.retain(|k, _| !k.starts_with("tiny-helper:"));
        if !failed.is_empty() {
            self.app.local_engine().download_tiny_packs(&failed, include_lid);
        } else {
            self.app.local_engine().fetch_missing_tiny_helpers(include_lid);
        }
        self.refresh_local();
    }

    fn tiny_delete_pack_clicked(&mut self, id: &str) {
        let key = tiny_catalog::model_key(id);
        if self.confirming_delete.remove(&key) {
            let app = self.app.clone();
            let id_owned = id.to_string();
            let key_owned = key.clone();
            crate::app::spawn(async move {
                let result = crate::app::spawn_blocking(move || app.local_engine().delete_tiny_pack(&id_owned))
                    .await
                    .map_err(|e| format!("Task stopped: {}", e))
                    .and_then(|r| r);
                super::post(move |ctrl| ctrl.finish_local_delete(key_owned, result));
            });
        } else {
            self.confirming_delete.insert(key.clone());
            self.render_tiny();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(3000));
                super::post(move |ctrl| {
                    if ctrl.confirming_delete.remove(&key) {
                        ctrl.render_tiny();
                    }
                });
            });
        }
    }

    fn tiny_batch_delete_clicked(&mut self) {
        let Some(status) = self.local_status.as_ref() else {
            return;
        };
        let installed_ids: HashSet<&str> = status
            .tiny_packs
            .iter()
            .filter(|p| p.installed)
            .map(|p| p.id.as_str())
            .collect();
        let ids: Vec<String> = self
            .tiny_selected
            .iter()
            .filter(|id| installed_ids.contains(id.as_str()))
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        if !self.tiny_confirm_batch_delete {
            self.tiny_confirm_batch_delete = true;
            self.tiny_confirm_batch_gen += 1;
            let gen = self.tiny_confirm_batch_gen;
            self.render_tiny();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(3000));
                super::post(move |ctrl| {
                    if ctrl.tiny_confirm_batch_gen == gen && ctrl.tiny_confirm_batch_delete {
                        ctrl.tiny_confirm_batch_delete = false;
                        ctrl.render_tiny();
                    }
                });
            });
            return;
        }
        self.tiny_confirm_batch_delete = false;
        let app = self.app.clone();
        let ids_owned = ids.clone();
        crate::app::spawn(async move {
            let result = crate::app::spawn_blocking(move || app.local_engine().delete_tiny_packs(&ids_owned))
                .await
                .map_err(|e| format!("Task stopped: {}", e))
                .and_then(|r| r);
            super::post(move |ctrl| {
                if let Err(err) = result {
                    if let Some(first) = ids.first() {
                        ctrl.local_errors.insert(tiny_catalog::model_key(first), err);
                    }
                } else {
                    for id in &ids {
                        ctrl.tiny_selected.remove(id);
                    }
                }
                ctrl.refresh_local();
                if !ctrl.is_local_model_installed(&ctrl.settings.local_model) {
                    if let Some(next) = ctrl.first_installed_local_model() {
                        ctrl.settings.local_model = next;
                        ctrl.save_quietly();
                        ctrl.render_local();
                    }
                }
            });
        });
    }

    fn local_start(
        &mut self,
        key: &str,
        download: impl FnOnce(&crate::local::LocalEngine) -> Result<(), String>,
    ) {
        self.local_errors.remove(key);
        self.downloads.insert(
            key.to_string(),
            DownloadProgress {
                key: key.to_string(),
                state: "downloading".to_string(),
                downloaded: 0,
                total: None,
                error: None,
            },
        );
        self.render_local();
        if let Err(error) = download(self.app.local_engine()) {
            self.downloads.remove(key);
            self.local_errors.insert(key.to_string(), error);
            self.render_local();
        }
    }

    fn on_download_progress(&mut self, progress: DownloadProgress) {
        let finished = matches!(progress.state.as_str(), "done" | "error" | "cancelled");
        if !finished {
            self.downloads.insert(progress.key.clone(), progress);
            self.render_local();
            return;
        }
        self.downloads.remove(&progress.key);
        if progress.state == "error" {
            if let Some(error) = progress.error.clone() {
                self.local_errors.insert(progress.key.clone(), error);
            }
        }
        if progress.state == "done" {
            if let Some(id) = progress.key.strip_prefix("model:") {
                if let Some(status) = self.local_status.as_mut() {
                    if let Some(model) = status.models.iter_mut().find(|m| m.id == id) {
                        model.installed = true;
                    }
                }
                if !self.is_local_model_installed(&self.settings.local_model) {
                    self.settings.local_model = id.to_string();
                    self.save_quietly();
                }
            } else if let Some(pack_id) = tiny_catalog::strip_prefix(&progress.key) {
                self.tiny_selected.remove(pack_id);
                if let Some(status) = self.local_status.as_mut() {
                    if let Some(pack) = status.tiny_packs.iter_mut().find(|p| p.id == pack_id) {
                        pack.installed = true;
                    }
                }
                if !self.is_local_model_installed(&self.settings.local_model) {
                    self.settings.local_model = progress.key.clone();
                    self.save_quietly();
                }
            }
        }
        self.refresh_local();
        if self.setup_open && self.setup_step == 2 {
            self.render_setup();
        }
    }

    fn local_delete_model_clicked(&mut self, id: &str) {
        let key = format!("model:{}", id);
        if self.confirming_delete.remove(&key) {
            let app = self.app.clone();
            let id_owned = id.to_string();
            let key_owned = key.clone();
            crate::app::spawn(async move {
                let result = crate::app::spawn_blocking(move || app.local_engine().delete_model(&id_owned))
                    .await
                    .map_err(|e| format!("Task stopped: {}", e))
                    .and_then(|result| result);
                super::post(move |ctrl| ctrl.finish_local_delete(key_owned, result));
            });
        } else {
            self.confirming_delete.insert(key.clone());
            self.render_local();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(3000));
                super::post(move |ctrl| {
                    if ctrl.confirming_delete.remove(&key) {
                        ctrl.render_local();
                    }
                });
            });
        }
    }

    fn finish_local_delete(&mut self, key: String, result: Result<(), String>) {
        if let Err(error) = result {
            self.local_errors.insert(key.clone(), error);
        }
        let deleted_model = key
            .strip_prefix("model:")
            .map(str::to_string)
            .or_else(|| tiny_catalog::is_tiny_id(&key).then(|| key.clone()));
        if let Some(pack_id) = tiny_catalog::strip_prefix(&key) {
            self.tiny_selected.remove(pack_id);
        }
        self.refresh_local();
        if let Some(id) = deleted_model {
            if self.settings.local_model == id {
                if let Some(other) = self.first_installed_local_model() {
                    self.settings.local_model = other;
                    self.save_quietly();
                }
            }
        }
        self.render_local();
    }

    // ── History ────────────────────────────────────────────

    fn render_history_limit(&mut self) {
        let limit = history::normalize_limit(self.settings.history_limit);
        let label = if limit == 0 {
            t(&self.lang, "history.off")
        } else {
            limit.to_string()
        };
        self.ui.set_history_limit_label(label.into());
    }

    fn update_history_upload_state(&mut self) {
        let label = match self.upload_stage {
            UploadStage::Idle => t(&self.lang, "history.upload"),
            UploadStage::Converting => t(&self.lang, "history.converting"),
            UploadStage::Transcribing => t(&self.lang, "history.uploading"),
        };
        self.ui
            .set_history_upload_label(label.into());
        self.ui.set_history_uploading(self.uploading);
    }

    fn render_history(&mut self) {
        self.update_history_upload_state();
        self.render_history_limit();
        let mut sorted: Vec<history::Entry> = self.entries.clone();
        sorted.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let mut items: Vec<ui::HistoryItem> = Vec::new();
        let mut last_day = String::new();
        let snapshot = self.audio_player.snapshot();
        for entry in &sorted {
            let day = format_date(entry.created_at);
            let show_day_header = day != last_day;
            if show_day_header {
                last_day = day.clone();
            }
            let id = entry.id;
            let processing = self.processing.contains(&id);
            let error = self
                .failures
                .get(&id)
                .map(|e| tf(&self.lang, "history.postprocessFailed", &[("error", e)]))
                .unwrap_or_default();
            let is_current = self.playing_id == Some(id);
            let loading = self.audio_loading_id == Some(id);
            let known_duration = is_current
                && snapshot.entry_id == Some(id)
                && snapshot.duration_secs > 0.0;
            let duration = if known_duration {
                snapshot.duration_secs
            } else {
                entry.duration
            };
            let current_time = if is_current && snapshot.entry_id == Some(id) {
                if snapshot.state == PlaybackState::Stopped && known_duration {
                    snapshot.duration_secs
                } else {
                    snapshot.current_secs
                }
            } else {
                0.0
            };
            let playing = is_current
                && snapshot.entry_id == Some(id)
                && snapshot.state == PlaybackState::Playing;
            let fraction = if duration > 0.0 {
                (current_time / duration).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let audio_ready = known_duration && !loading;
            let audio_time = format!(
                "{} / {}",
                format_duration(current_time),
                format_duration(duration)
            );
            items.push(ui::HistoryItem {
                id: id.to_string().into(),
                time_text: format_time_hms(entry.created_at).into(),
                day_label: day.into(),
                show_day_header,
                model: entry.model.clone().into(),
                file_name: entry.file.clone().unwrap_or_default().into(),
                has_file: entry.file.is_some(),
                text: entry.text.clone().into(),
                has_processed: entry.processed.is_some(),
                processed: entry.processed.clone().unwrap_or_default().into(),
                processing,
                error: error.into(),
                copied_orig: self.copied_flash.contains_key(&(id, false)),
                copied_proc: self.copied_flash.contains_key(&(id, true)),
                has_audio: entry.audio.is_some(),
                playing,
                audio_loading: loading,
                audio_ready,
                audio_progress: fraction,
                audio_time: audio_time.into(),
            });
        }
        self.history_items = items.clone();
        let model = Rc::new(VecModel::from(items));
        self.history_model = Some(model.clone());
        self.ui.set_history_entries(ModelRc::from(model));
    }

    fn update_audio_entries(&mut self) {
        let Some(model) = self.history_model.clone() else {
            return;
        };
        let snapshot = self.audio_player.snapshot();
        let durations: HashMap<u64, f32> = self
            .entries
            .iter()
            .map(|e| (e.id, e.duration))
            .collect();
        for index in 0..self.history_items.len() {
            let id: u64 = self.history_items[index]
                .id
                .parse()
                .unwrap_or(0);
            let duration_entry = durations.get(&id).copied().unwrap_or(0.0);
            let is_current = self.playing_id == Some(id);
            let loading = self.audio_loading_id == Some(id);
            let known_duration = is_current
                && snapshot.entry_id == Some(id)
                && snapshot.duration_secs > 0.0;
            let duration = if known_duration {
                snapshot.duration_secs
            } else {
                duration_entry
            };
            let current_time = if is_current && snapshot.entry_id == Some(id) {
                if snapshot.state == PlaybackState::Stopped && known_duration {
                    snapshot.duration_secs
                } else {
                    snapshot.current_secs
                }
            } else {
                0.0
            };
            let playing = is_current
                && snapshot.entry_id == Some(id)
                && snapshot.state == PlaybackState::Playing;
            let fraction = if duration > 0.0 {
                (current_time / duration).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ready = known_duration && !loading;
            let time = format!(
                "{} / {}",
                format_duration(current_time),
                format_duration(duration)
            );
            let item = &mut self.history_items[index];
            item.playing = playing;
            item.audio_loading = loading;
            item.audio_ready = ready;
            item.audio_progress = fraction;
            item.audio_time = time.into();
            model.set_row_data(index, item.clone());
        }
    }

    fn set_entries(&mut self, entries: Vec<history::Entry>) {
        self.entries = entries;
        let ids: HashSet<u64> = self.entries.iter().map(|e| e.id).collect();
        let stop = self
            .playing_id
            .is_some_and(|id| !ids.contains(&id))
            || self
                .audio_loading_id
                .is_some_and(|id| !ids.contains(&id));
        if stop {
            self.stop_audio();
        }
        self.failures.retain(|id, _| ids.contains(id));
        self.processing.retain(|id| ids.contains(id));
        self.copied_flash.retain(|(id, _), _| ids.contains(id));
        self.render_history();
    }

    fn show_history_status(&mut self, text: String, is_error: bool) {
        self.ui.set_history_status_text(text.into());
        self.ui.set_history_status_error(is_error);
        self.history_status_gen += 1;
        let gen = self.history_status_gen;
        let delay = if is_error { 10 } else { 4 };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(delay));
            super::post(move |ctrl| {
                if ctrl.history_status_gen == gen {
                    ctrl.ui.set_history_status_text("".into());
                }
            });
        });
    }

    fn stop_audio(&mut self) {
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        self.audio_player.stop();
        self.playing_id = None;
        self.audio_loading_id = None;
    }

    fn start_playback_ticker(&mut self) {
        let gen = self.playback_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let gen_arc = self.playback_gen.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(50));
            if gen_arc.load(Ordering::SeqCst) != gen {
                return;
            }
            if !super::post(move |ctrl| ctrl.on_playback_tick(gen)) {
                return;
            }
        });
    }

    fn on_playback_tick(&mut self, gen: u64) {
        if self.playback_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        let snapshot = self.audio_player.snapshot();
        if snapshot.state != PlaybackState::Playing {
            self.playback_gen.fetch_add(1, Ordering::SeqCst);
        }
        self.update_audio_entries();
    }

    fn on_playback_ended(&mut self) {
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        self.update_audio_entries();
    }

    fn toggle_history_audio(&mut self, id: u64) {
        if self.audio_loading_id == Some(id) {
            return;
        }
        if self.playing_id == Some(id) {
            let snapshot = self.audio_player.snapshot();
            if snapshot.entry_id == Some(id) {
                if snapshot.state == PlaybackState::Playing {
                    self.audio_player.pause();
                    self.playback_gen.fetch_add(1, Ordering::SeqCst);
                    self.update_audio_entries();
                    return;
                }
                if snapshot.state == PlaybackState::Paused {
                    self.audio_player.toggle_pause();
                    let after = self.audio_player.snapshot();
                    if after.state == PlaybackState::Playing {
                        self.start_playback_ticker();
                    }
                    self.update_audio_entries();
                    return;
                }
                // Finished: toggle_pause restarts from the beginning
                self.audio_player.toggle_pause();
                let after = self.audio_player.snapshot();
                if after.state == PlaybackState::Playing {
                    self.start_playback_ticker();
                }
                self.update_audio_entries();
                return;
            }
        }
        self.stop_audio();
        let Some(entry) = self.entries.iter().find(|e| e.id == id).cloned() else {
            return;
        };
        let Some(audio_name) = entry.audio.clone() else {
            return;
        };
        self.playing_id = Some(id);
        self.audio_loading_id = Some(id);
        self.playback_gen.fetch_add(1, Ordering::SeqCst);
        let gen = self.playback_gen.load(Ordering::SeqCst);
        self.render_history();
        crate::app::spawn(async move {
            let result = crate::app::spawn_blocking(move || history::audio(id))
                .await
                .map_err(|e| format!("Task stopped: {}", e))
                .and_then(|result| result);
            super::post(move |ctrl| ctrl.finish_audio_load(id, audio_name, gen, result));
        });
    }

    fn finish_audio_load(
        &mut self,
        id: u64,
        audio_name: String,
        gen: u64,
        result: Result<Option<Vec<u8>>, String>,
    ) {
        if self.playback_gen.load(Ordering::SeqCst) != gen || self.playing_id != Some(id) {
            return;
        }
        self.audio_loading_id = None;
        match result {
            Ok(Some(bytes)) => {
                let ext = audio_name
                    .rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_lowercase());
                match self.audio_player.play(id, ext.as_deref(), &bytes) {
                    Ok(snapshot) => {
                        if snapshot.state == PlaybackState::Playing {
                            self.start_playback_ticker();
                        }
                        self.render_history();
                    }
                    Err(error) => {
                        self.stop_audio();
                        let text = tf(&self.lang, "history.playFailed", &[("error", &error)]);
                        self.show_history_status(text, true);
                        self.render_history();
                    }
                }
            }
            Ok(None) => {
                self.stop_audio();
                let text = t(&self.lang, "history.audioMissing");
                self.show_history_status(text, true);
                self.render_history();
            }
            Err(error) => {
                self.stop_audio();
                let text = tf(&self.lang, "history.playFailed", &[("error", &error)]);
                self.show_history_status(text, true);
                self.render_history();
            }
        }
    }

    fn seek_history_audio(&mut self, id: u64, ratio: f32) {
        if self.playing_id != Some(id) {
            return;
        }
        let snapshot = self.audio_player.snapshot();
        if snapshot.entry_id != Some(id) || snapshot.duration_secs <= 0.0 {
            return;
        }
        let was_playing = snapshot.state == PlaybackState::Playing;
        let secs = ratio.clamp(0.0, 1.0) * snapshot.duration_secs;
        self.audio_player.seek(secs);
        let after = self.audio_player.snapshot();
        if after.state == PlaybackState::Playing && !was_playing {
            // A finished track restarts on seek unless it was playing; keep it paused
            self.audio_player.pause();
            self.playback_gen.fetch_add(1, Ordering::SeqCst);
        } else if after.state == PlaybackState::Playing {
            self.start_playback_ticker();
        } else {
            self.playback_gen.fetch_add(1, Ordering::SeqCst);
        }
        self.update_audio_entries();
    }

    fn copy_history_text(&mut self, id: u64, processed: bool) {
        let Some(entry) = self.entries.iter().find(|e| e.id == id) else {
            return;
        };
        let text = if processed {
            entry.processed.clone().unwrap_or_default()
        } else {
            entry.text.clone()
        };
        if self.copy_to_clipboard(&text) {
            self.copied_seq += 1;
            let seq = self.copied_seq;
            self.copied_flash.insert((id, processed), seq);
            self.render_history();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(900));
                super::post(move |ctrl| {
                    if ctrl.copied_flash.get(&(id, processed)) == Some(&seq) {
                        ctrl.copied_flash.remove(&(id, processed));
                        ctrl.render_history();
                    }
                });
            });
        } else {
            let text = t(&self.lang, "history.copyFailed");
            self.show_history_status(text, true);
        }
    }

    fn postprocess_history_entry(&mut self, id: u64) {
        if self.processing.contains(&id) {
            return;
        }
        self.processing.insert(id);
        self.failures.remove(&id);
        self.render_history();
        let app = self.app.clone();
        crate::app::spawn(async move {
            let result = app_ops::postprocess_history_entry(&app, id).await;
            super::post(move |ctrl| ctrl.on_history_postprocessed(id, result));
        });
    }

    fn on_history_postprocessed(
        &mut self,
        id: u64,
        result: Result<Vec<history::Entry>, String>,
    ) {
        match result {
            Ok(entries) => {
                self.processing.remove(&id);
                self.set_entries(entries);
            }
            Err(error) => {
                self.failures.insert(id, error);
                self.processing.remove(&id);
                self.render_history();
            }
        }
    }

    fn delete_history_entry(&mut self, id: u64) {
        let entries = app_ops::delete_history_entry(&self.app, id);
        self.set_entries(entries);
    }

    fn start_upload_path(&mut self, path: PathBuf) {
        if self.uploading {
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "audio".to_string());
        if let Ok(metadata) = std::fs::metadata(&path) {
            if metadata.len() > MAX_FILE_BYTES as u64 {
                let size_mb = (metadata.len() + 1024 * 1024 - 1) / (1024 * 1024);
                let text = tf(
                    &self.lang,
                    "history.fileTooBig",
                    &[
                        ("size", &size_mb.to_string()),
                        ("limit", &(MAX_FILE_BYTES / (1024 * 1024)).to_string()),
                    ],
                );
                self.show_history_status(text, true);
                return;
            }
        }
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        let converting = matches!(self.settings.engine, Engine::Local | Engine::Polza)
            && matches!(ext.as_str(), "mp3" | "mpeg" | "mpga" | "opus");
        self.uploading = true;
        self.upload_stage = if converting {
            UploadStage::Converting
        } else {
            UploadStage::Transcribing
        };
        self.update_history_upload_state();
        let app = self.app.clone();
        crate::app::spawn(async move {
            let result = app_ops::upload_history_file(&app, &path).await;
            super::post(move |ctrl| ctrl.on_upload_finished(result));
        });
    }

    fn on_upload_finished(&mut self, result: Result<Vec<history::Entry>, UploadError>) {
        self.uploading = false;
        self.upload_stage = UploadStage::Idle;
        self.update_history_upload_state();
        match result {
            Ok(entries) => {
                self.set_entries(entries);
            }
            Err(UploadError::TooBig { size_mb }) => {
                let text = tf(
                    &self.lang,
                    "history.fileTooBig",
                    &[
                        ("size", &size_mb.to_string()),
                        ("limit", &(MAX_FILE_BYTES / (1024 * 1024)).to_string()),
                    ],
                );
                self.show_history_status(text, true);
                self.render_history();
            }
            Err(UploadError::Convert(error)) => {
                let text = tf(&self.lang, "history.convertFailed", &[("error", &error)]);
                self.show_history_status(text, true);
                self.render_history();
            }
            Err(UploadError::Upload(error)) => {
                let text = tf(&self.lang, "history.uploadFailed", &[("error", &error)]);
                self.show_history_status(text, true);
                self.render_history();
            }
        }
    }

    // ── Settings modal ─────────────────────────────────────

    fn active_dropdown_id(&self) -> String {
        self.ui.get_active_dropdown_id().to_string()
    }

    fn open_settings(&mut self, tab: i32) {
        self.ui.set_settings_open(true);
        self.ui.set_settings_active_tab(tab);
        self.render_hotkeys_idle();
        self.sync_api_keys_ui();
        if tab == 3 {
            self.show_developer_tab();
        }
    }

    fn close_settings(&mut self) {
        if self.recording.is_some() {
            self.cancel_hotkey_recording();
        }
        if self.pending_save {
            self.flush_save();
        }
        self.ui.set_settings_open(false);
        self.ui.set_active_dropdown_id("".into());
    }

    fn show_developer_tab(&mut self) {
        self.ui.set_settings_active_tab(3);
        self.unseen_errors = 0;
        self.ui.set_unseen_errors(0);
        self.render_logs(true);
        self.ui.invoke_scroll_logs_to_bottom();
    }

    fn on_settings_tab_changed(&mut self, index: i32) {
        self.ui.set_settings_active_tab(index);
        if index == 3 {
            self.show_developer_tab();
        }
    }

    fn on_developer_mode_toggled(&mut self, enabled: bool) {
        self.apply_developer_mode(enabled);
        self.settings.developer_mode = enabled;
        if self.save_settings().is_err() {
            self.apply_developer_mode(!enabled);
            self.settings.developer_mode = !enabled;
            self.ui.set_settings_developer_mode(!enabled);
            return;
        }
        if enabled {
            self.load_logs();
        }
    }

    fn apply_developer_mode(&mut self, enabled: bool) {
        self.dev_mode = enabled;
        self.ui.set_settings_developer_mode(enabled);
        if !enabled {
            if self.ui.get_settings_active_tab() == 3 {
                self.ui.set_settings_active_tab(0);
            }
            self.reset_log_view();
        }
    }

    fn on_autostart_toggled(&mut self, enabled: bool) {
        match app_ops::set_autostart(enabled) {
            Ok(()) => {
                self.autostart = enabled;
                self.ui.set_settings_autostart(enabled);
            }
            Err(error) => {
                log::error!("Failed to change starting with Windows: {}", error);
                self.ui.set_settings_autostart(!enabled);
            }
        }
    }

    fn on_recording_mode_changed(&mut self, index: i32) {
        let mode = if index == 0 {
            RecordingMode::Toggle
        } else {
            RecordingMode::PushToTalk
        };
        self.settings.recording_mode = mode;
        self.ui.set_recording_mode_index(index);
        self.save_quietly();
        if self.setup_open {
            self.render_setup();
        }
    }

    fn on_api_key_edited(&mut self, id: &str, value: &str) {
        let trimmed = value.trim().to_string();
        set_api_key(&mut self.settings, id, trimmed);
        self.schedule_save_ms(500);
    }

    fn on_api_key_committed(&mut self, id: &str, value: &str) {
        let trimmed = value.trim().to_string();
        set_api_key(&mut self.settings, id, trimmed);
        self.flush_save();
        self.sync_api_keys_ui();
    }

    // ── Dropdowns ──────────────────────────────────────────

    fn open_dropdown(&mut self, which: &str, x: f32, y: f32, w: f32, h: f32) {
        let lang = self.lang.clone();
        let mut items: Vec<ui::DropdownItem> = Vec::new();
        let selected: String;
        let mut add = |id: &str, label: String, hint: &str| {
            items.push(ui::DropdownItem {
                id: id.to_string().into(),
                label: label.into(),
                hint: hint.to_string().into(),
            });
        };
        match which {
            "mic" => {
                let selected_mic = if self.settings.microphone.is_empty() {
                    "default".to_string()
                } else {
                    self.settings.microphone.clone()
                };
                let default_label = if let Some(default) =
                    self.microphones.iter().find(|mic| mic.is_default)
                {
                    tf(&lang, "general.systemDefaultNamed", &[("name", &default.name)])
                } else {
                    t(&lang, "general.systemDefault")
                };
                add("default", default_label, "");
                for mic in &self.microphones {
                    add(&mic.name, mic.name.clone(), "");
                }
                if selected_mic != "default"
                    && !self.microphones.iter().any(|mic| mic.name == selected_mic)
                {
                    let label = tf(&lang, "general.notConnected", &[("name", &selected_mic)]);
                    add(&selected_mic, label, "");
                }
                selected = if selected_mic.is_empty() {
                    "default".to_string()
                } else {
                    selected_mic
                };
            }
            "engine-unload" => {
                for choice in UNLOAD_CHOICES {
                    let label = unload_label(&lang, choice);
                    add(choice, label, "");
                }
                selected = unload_policy(&self.settings).to_string();
            }
            "engine-groq" | "setup-groq" => {
                for id in GROQ_MODELS {
                    add(id, groq_model_label(id), "");
                }
                selected = normalized_groq_model(&self.settings.groq_model).to_string();
            }
            "engine-assemblyai" | "setup-assemblyai" => {
                for id in ASSEMBLYAI_MODELS {
                    add(id, assembly_model_label(id), "");
                }
                selected = normalized_assembly_model(&self.settings.assemblyai_model).to_string();
            }
            "engine-rec-lang" | "setup-rec-lang" => {
                add("", language_name(&lang, ""), "");
                for code in crate::settings::RECOGNITION_LANGUAGES {
                    add(code, language_name(&lang, code), "");
                }
                selected = normalized_recognition_language(&self.settings.recognition_language)
                    .to_string();
            }
            "post-provider" | "ask-provider" | "select-provider" => {
                let sec = match which {
                    "post-provider" => PickerSection::Post,
                    "ask-provider" => PickerSection::Ask,
                    _ => PickerSection::Select,
                };
                let current = self.picker_provider(sec);
                for provider in PostProvider::ALL {
                    add(provider.id(), provider_label(*provider).to_string(), "");
                }
                selected = current.id().to_string();
            }
            "post-nothink" | "select-nothink" => {
                for mode in NOTHINK_MODES {
                    add(mode, (*mode).to_string(), "");
                }
                let mode = if which == "post-nothink" {
                    self.settings.post_process.no_think_mode
                } else {
                    self.settings.select_edit.no_think_mode
                };
                selected = normalize_nothink_mode_str(mode).to_string();
            }
            "ask-reasoning" => {
                let q = &self.settings.quick_ask;
                let mode = if REASONING_MODES.contains(&q.reasoning_mode.id()) {
                    q.reasoning_mode.id()
                } else {
                    "none"
                };
                add("none", "none".to_string(), "");
                add("low", "low".to_string(), "");
                add("medium", "medium".to_string(), "");
                add("high", "high".to_string(), "");
                let custom = q.reasoning_custom.trim();
                let custom_label = if custom.is_empty() {
                    "custom".to_string()
                } else {
                    custom.to_string()
                };
                let hint = if !custom.is_empty() && mode != "custom" {
                    "custom"
                } else {
                    ""
                };
                add("custom", custom_label, hint);
                selected = mode.to_string();
            }
            "history-limit" => {
                for limit in history::LIMITS {
                    let label = if *limit == 0 {
                        t(&lang, "history.off")
                    } else {
                        limit.to_string()
                    };
                    add(&limit.to_string(), label, "");
                }
                selected = history::normalize_limit(self.settings.history_limit).to_string();
            }
            _ => return,
        }
        self.ui.set_active_dropdown_id(which.into());
        self.ui.set_dropdown_selected_id(selected.into());
        self.ui.set_dropdown_items(model_rc(items));
        self.ui.set_dropdown_anchor_x(x);
        self.ui.set_dropdown_anchor_y(y);
        self.ui.set_dropdown_anchor_w(w);
        self.ui.set_dropdown_anchor_h(h);
    }

    fn on_dropdown_picked(&mut self, which: &str, id: &str) {
        self.ui.set_active_dropdown_id("".into());
        match which {
            "mic" => {
                if self.settings.microphone != id {
                    self.settings.microphone = id.to_string();
                    self.save_quietly();
                    self.render_mic_label();
                }
            }
            "engine-unload" => {
                self.settings.local_unload = id.to_string();
                self.save_quietly();
                self.render_local();
            }
            "engine-groq" | "setup-groq" => {
                self.settings.groq_model = id.to_string();
                self.save_quietly();
                self.render_labels();
                if self.setup_open {
                    self.render_setup();
                }
            }
            "engine-assemblyai" | "setup-assemblyai" => {
                self.settings.assemblyai_model = id.to_string();
                self.save_quietly();
                self.render_labels();
                if self.setup_open {
                    self.render_setup();
                }
            }
            "engine-rec-lang" | "setup-rec-lang" => {
                self.settings.recognition_language = id.to_string();
                self.save_quietly();
                self.render_labels();
                if self.setup_open {
                    self.render_setup();
                }
            }
            "post-provider" | "ask-provider" | "select-provider" => {
                if let Some(provider) = PostProvider::parse(id) {
                    let sec = match which {
                        "post-provider" => PickerSection::Post,
                        "ask-provider" => PickerSection::Ask,
                        _ => PickerSection::Select,
                    };
                    self.on_provider_picked(sec, provider);
                }
            }
            "post-nothink" => {
                if let Some(mode) = NoThinkMode::parse(id) {
                    self.settings.post_process.no_think_mode = mode;
                    self.save_quietly();
                    self.reset_nothink(NoThinkSection::Post);
                }
            }
            "select-nothink" => {
                if let Some(mode) = NoThinkMode::parse(id) {
                    self.settings.select_edit.no_think_mode = mode;
                    self.save_quietly();
                    self.reset_nothink(NoThinkSection::Select);
                }
            }
            "ask-reasoning" => {
                if let Some(mode) = ReasoningMode::parse(id) {
                    self.settings.quick_ask.reasoning_mode = mode;
                    self.save_quietly();
                    if mode == ReasoningMode::Custom
                        && self.settings.quick_ask.reasoning_custom.trim().is_empty()
                    {
                        self.start_custom_reasoning_edit();
                    } else {
                        self.editing_custom.set(false);
                        self.render_reasoning();
                    }
                }
            }
            "history-limit" => {
                if let Ok(limit) = id.parse::<usize>() {
                    self.settings.history_limit = history::normalize_limit(limit);
                    self.save_quietly();
                    self.render_history_limit();
                }
            }
            _ => {}
        }
    }

    // ── Setup wizard ───────────────────────────────────────

    fn recommended_engine(&self) -> String {
        match self.local_status.as_ref() {
            Some(status) if status.supported && status.recommended == Backend::Vulkan => {
                "local".to_string()
            }
            _ => "groq".to_string(),
        }
    }

    fn open_setup(&mut self) {
        self.refresh_local_status_only();
        let current = match self.settings.engine {
            Engine::Local => "local",
            Engine::Groq => "groq",
            Engine::AssemblyAi => "assemblyai",
            Engine::Polza => "polza",
        };
        self.setup_engine_choice = if self.settings.setup_done {
            current.to_string()
        } else {
            self.recommended_engine()
        };
        self.setup_autostart = !self.settings.setup_done || app_ops::autostart_enabled();
        self.ui.set_settings_autostart(self.setup_autostart);
        self.setup_step = 0;
        self.setup_open = true;
        self.ui.set_setup_open(true);
        self.render_setup();
        self.render_local();
    }

    fn setup_engine_id(&self) -> &str {
        &self.setup_engine_choice
    }

    fn setup_engine_name(&self) -> &'static str {
        match self.setup_engine_id() {
            "groq" => "Groq",
            "assemblyai" => "AssemblyAI",
            "polza" => "Polza",
            _ => "",
        }
    }

    fn setup_api_key_value(&self) -> String {
        match self.setup_engine_id() {
            "groq" => self.settings.api_keys.groq.clone(),
            "assemblyai" => self.settings.api_keys.assemblyai.clone(),
            "polza" => self.settings.api_keys.polza.clone(),
            _ => String::new(),
        }
    }

    fn setup_set_api_key(&mut self, value: String) {
        match self.setup_engine_id() {
            "groq" => self.settings.api_keys.groq = value,
            "assemblyai" => self.settings.api_keys.assemblyai = value,
            "polza" => self.settings.api_keys.polza = value,
            _ => {}
        }
    }

    fn render_setup(&mut self) {
        if !self.setup_open {
            return;
        }
        let lang = self.lang.clone();
        let step = self.setup_step;
        let step_text = tf(
            &lang,
            "setup.step",
            &[("n", &(step + 1).to_string()), ("total", "4")],
        );
        self.ui.set_setup_step(step);
        self.ui.set_setup_step_text(step_text.into());
        self.ui
            .set_setup_selected_engine(self.setup_engine_choice.clone().into());
        self.ui
            .set_setup_recommended_engine(self.recommended_engine().into());
        let (cpu_only, supported) = self
            .local_status
            .as_ref()
            .map(|s| (s.recommended == Backend::Cpu, s.supported))
            .unwrap_or((false, crate::local::is_supported()));
        self.ui.set_setup_local_cpu_only(cpu_only);
        self.ui.set_local_supported(supported);

        let engine_name = self.setup_engine_name();
        if engine_name.is_empty() {
            self.ui.set_setup_key_title("".into());
            self.ui.set_setup_key_text("".into());
            self.ui.set_setup_key_placeholder("".into());
        } else {
            let title = tf(&lang, "setup.keyTitle", &[("engine", engine_name)]);
            let text = tf(&lang, "setup.keyText", &[("engine", engine_name)]);
            let placeholder = if self.setup_engine_id() == "groq" {
                "gsk_...".to_string()
            } else {
                t(&lang, "engine.apiKey")
            };
            self.ui.set_setup_key_title(title.into());
            self.ui.set_setup_key_text(text.into());
            self.ui.set_setup_key_placeholder(placeholder.into());
        }
        let key_value = self.setup_api_key_value();
        if self.ui.get_setup_engine_api_key().as_str() != key_value {
            self.ui.set_setup_engine_api_key(key_value.into());
        }
        let done_text = if self.settings.recording_mode == RecordingMode::PushToTalk {
            t(&lang, "setup.donePtt")
        } else {
            t(&lang, "setup.doneToggle")
        };
        self.ui.set_setup_done_text(done_text.into());
        if self.recording.is_none() {
            self.ui.set_setup_recording_hotkey(false);
            self.ui
                .set_setup_hotkey_hint(self.idle_hint(HotkeySlot::SetupDictation).into());
            self.ui.set_setup_hotkey_hint_error(false);
        }
        self.ui.set_recording_mode_index(match self.settings.recording_mode {
            RecordingMode::Toggle => 0,
            RecordingMode::PushToTalk => 1,
        });
        self.ui.set_setup_open(true);
    }

    fn close_setup(&mut self, finished: bool) {
        if self.recording.is_some() {
            self.cancel_hotkey_recording();
        }
        self.settings.setup_done = true;
        if let Err(e) = self.save_settings() {
            log::error!("Failed to save settings: {}", e);
        }
        if finished {
            if let Err(e) = app_ops::set_autostart(self.setup_autostart) {
                log::error!("Failed to change starting with Windows: {}", e);
            }
            self.autostart = app_ops::autostart_enabled();
        }
        self.ui.set_settings_autostart(self.autostart);
        self.setup_open = false;
        self.ui.set_setup_open(false);
        self.settings = self.app.settings();
        self.fill_form();
        self.ui.set_active_section(0);
    }

    // ── App events ─────────────────────────────────────────

    fn on_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::RecordingState(state) => self.on_recording_state(state),
            AppEvent::RecordingError(message) => {
                self.status_reset_gen += 1;
                self.set_status(StatusView::Error(message));
                self.schedule_status_reset();
            }
            AppEvent::TranscriptionFallback(notice) => {
                self.status_reset_gen += 1;
                self.set_status(StatusView::Notice {
                    engine: notice.engine,
                    error: notice.error,
                });
                self.schedule_status_reset();
            }
            AppEvent::HotkeyEnabled(enabled) => {
                self.hotkey_enabled = enabled;
                if !matches!(self.status, StatusView::Recording | StatusView::Transcribing) {
                    self.status_reset_gen += 1;
                    let idle = self.idle_status();
                    self.set_status(idle);
                }
            }
            AppEvent::EngineChanged(engine) => {
                if self.settings.engine != engine {
                    self.settings.engine = engine;
                    self.render_labels();
                    if engine == Engine::Local {
                        self.refresh_local();
                    }
                }
            }
            AppEvent::UpdateAvailable(update) => {
                self.update = update;
                self.update_download = self.app.update_download();
                self.render_update();
            }
            AppEvent::UpdateDownload(state) => {
                self.update_download = state;
                self.render_update();
            }
            AppEvent::HistoryChanged(entries) => {
                self.set_entries(entries);
            }
            AppEvent::LocalDownload(progress) => {
                self.on_download_progress(progress);
            }
            AppEvent::LocalChanged => {
                self.refresh_local();
            }
            AppEvent::LogEntry(entry) => {
                self.add_log_entry(entry);
            }
            AppEvent::TrayChanged => {}
        }
    }

    fn on_recording_state(&mut self, state: crate::recorder::RecordingState) {
        use crate::recorder::RecordingState;
        match state {
            RecordingState::Recording => {
                self.status_reset_gen += 1;
                self.set_status(StatusView::Recording);
            }
            RecordingState::Transcribing => {
                self.status_reset_gen += 1;
                self.set_status(StatusView::Transcribing);
            }
            RecordingState::Ready => {
                if !matches!(self.status, StatusView::Error(_) | StatusView::Notice { .. }) {
                    let idle = self.idle_status();
                    self.set_status(idle);
                }
            }
        }
    }

    // ── Settings save ──────────────────────────────────────

    fn save_settings(&mut self) -> Result<(), String> {
        let settings = self.settings.clone();
        match app_ops::apply_settings(&self.app, settings) {
            Ok(()) => {
                self.pending_save = false;
                Ok(())
            }
            Err(error) => {
                log::error!("Failed to save settings: {}", error);
                Err(error)
            }
        }
    }

    fn save_quietly(&mut self) {
        let _ = self.save_settings();
    }

    fn schedule_save_ms(&mut self, ms: u64) {
        self.save_gen += 1;
        self.pending_save = true;
        let gen = self.save_gen;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            super::post(move |ctrl| {
                if ctrl.save_gen == gen {
                    ctrl.pending_save = false;
                    ctrl.save_quietly();
                }
            });
        });
    }

    fn flush_save(&mut self) {
        self.save_gen += 1;
        self.pending_save = false;
        self.save_quietly();
    }

    // ── UI callbacks: basics, engine, post, ask, select ────

    fn on_section_changed(&mut self, section: i32) {
        self.ui.set_active_section(section);
        match section {
            0 => {}
            1 => {
                if self.settings.engine == Engine::Local {
                    self.refresh_local();
                }
            }
            2 => {
                self.load_models(PickerSection::Post, false);
            }
            3 => {
                self.load_models(PickerSection::Ask, false);
            }
            4 => {
                self.load_models(PickerSection::Select, false);
            }
            5 => {
                self.entries = history::entries();
                self.render_history();
            }
            _ => {}
        }
    }

    fn on_basics_indicator_toggled(&mut self, value: bool) {
        self.settings.show_indicator = value;
        self.ui.set_basics_show_indicator(value);
        self.save_quietly();
    }

    fn on_basics_sounds_toggled(&mut self, value: bool) {
        self.settings.sounds = value;
        self.ui.set_basics_sounds(value);
        self.save_quietly();
    }

    fn on_basics_save_chat_toggled(&mut self, value: bool) {
        self.settings.quick_ask.save_chat = value;
        self.ui.set_basics_save_chat(value);
        self.save_quietly();
    }

    fn on_basics_fullscreen_toggled(&mut self, value: bool) {
        self.settings.ignore_fullscreen = value;
        self.ui.set_basics_ignore_fullscreen(value);
        self.save_quietly();
    }

    fn on_basics_updates_toggled(&mut self, value: bool) {
        self.settings.check_updates = value;
        self.ui.set_basics_check_updates(value);
        self.save_quietly();
    }

    fn on_engine_changed(&mut self, index: i32) {
        let engine = match index {
            0 => Engine::Local,
            1 => Engine::Groq,
            2 => Engine::AssemblyAi,
            _ => Engine::Polza,
        };
        self.settings.engine = engine;
        self.ui.set_engine_index(index);
        self.save_quietly();
        if engine == Engine::Local {
            self.refresh_local();
        }
    }

    fn on_local_backend_changed(&mut self, index: i32) {
        let backend = if index == 0 { Backend::Vulkan } else { Backend::Cpu };
        if let Some(status) = &self.local_status {
            if !status
                .backends
                .iter()
                .find(|b| b.id == backend)
                .is_some_and(|b| b.available)
            {
                return;
            }
        }
        self.settings.local_backend = backend.id().to_string();
        self.save_quietly();
        self.render_local();
        self.refresh_local();
    }

    fn on_engine_polza_changed(&mut self, model: &str, provider: &str) {
        self.settings.polza_model = model.trim().to_string();
        self.settings.polza_provider = provider.trim().to_string();
        self.schedule_save_ms(400);
    }

    fn on_engine_fallback_toggled(&mut self, value: bool) {
        self.settings.fallback_local = value;
        self.ui.set_engine_fallback_local(value);
        self.save_quietly();
    }

    fn on_post_mode_changed(&mut self, index: i32) {
        self.settings.post_process.enabled = index != 0;
        self.settings.post_process.work_on_hotkey = index == 2;
        self.ui.set_post_mode_index(index);
        self.save_quietly();
        // The hotkey's hint depends on whether it is in use now
        self.render_hotkeys_idle();
    }

    fn on_post_translate_toggled(&mut self, value: bool) {
        self.settings.post_process.translate = value;
        self.ui.set_post_translate(value);
        self.save_quietly();
        self.update_translate_languages_ui();
    }

    fn on_post_translate_language_picked(&mut self, code: &str) {
        if let Some(lang) = TranslationLanguage::parse(code) {
            self.settings.post_process.translate_to = lang;
            self.save_quietly();
            self.update_translate_languages_ui();
        }
    }

    fn on_post_preset_changed(&mut self, index: i32) {
        self.settings.post_process.preset = if index == 0 {
            crate::settings::Preset::Base
        } else {
            crate::settings::Preset::Custom
        };
        self.ui.set_post_preset_index(index);
        self.render_post_preset();
        self.save_quietly();
    }

    fn on_post_custom_prompt_edited(&mut self, value: &str) {
        self.settings.post_process.custom_prompt = value.to_string();
        self.schedule_save_ms(800);
    }

    fn on_post_custom_prompt_blurred(&mut self, value: &str) {
        self.settings.post_process.custom_prompt = value.to_string();
        self.flush_save();
    }

    fn on_post_nothink_toggled(&mut self, value: bool) {
        self.settings.post_process.no_think = value;
        self.ui.set_post_nothink_enabled(value);
        self.save_quietly();
    }

    fn on_post_polza_provider_changed(&mut self, value: &str) {
        self.settings.post_process.polza.provider_id = value.trim().to_string();
        self.reset_nothink(NoThinkSection::Post);
        self.schedule_save_ms(400);
    }

    fn on_ask_enabled_toggled(&mut self, value: bool) {
        self.settings.quick_ask.enabled = value;
        self.ui.set_ask_enabled(value);
        self.save_quietly();
        self.render_hotkeys_idle();
        self.update_enabled_hints();
    }

    fn on_ask_reasoning_toggled(&mut self, value: bool) {
        self.settings.quick_ask.reasoning = value;
        self.ui.set_ask_reasoning_enabled(value);
        self.save_quietly();
    }

    fn on_ask_web_search_toggled(&mut self, value: bool) {
        self.settings.quick_ask.web_search = value;
        self.ui.set_ask_web_search(value);
        self.save_quietly();
    }

    fn on_ask_polza_provider_changed(&mut self, value: &str) {
        self.settings.quick_ask.polza.provider_id = value.trim().to_string();
        self.schedule_save_ms(400);
    }

    fn on_ask_custom_submitted(&mut self, value: &str) {
        self.commit_custom_reasoning_edit(value);
    }

    fn on_ask_custom_escaped(&mut self) {
        if !self.editing_custom.get() {
            return;
        }
        self.editing_custom.set(false);
        self.render_reasoning();
    }

    fn on_select_enabled_toggled(&mut self, value: bool) {
        self.settings.select_edit.enabled = value;
        self.ui.set_select_enabled(value);
        self.save_quietly();
        self.render_hotkeys_idle();
        self.update_enabled_hints();
    }

    fn on_select_nothink_toggled(&mut self, value: bool) {
        self.settings.select_edit.no_think = value;
        self.ui.set_select_nothink_enabled(value);
        self.save_quietly();
    }

    fn on_select_polza_provider_changed(&mut self, value: &str) {
        self.settings.select_edit.polza.provider_id = value.trim().to_string();
        self.reset_nothink(NoThinkSection::Select);
        self.schedule_save_ms(400);
    }

    // ── UI callbacks: Settings / Setup / logs ──────────────

    fn on_settings_closed(&mut self) {
        self.close_settings();
    }

    fn on_log_level_changed(&mut self, index: i32) {
        self.log_level_filter = index.clamp(0, 4) as usize;
        self.ui.set_log_level_index(index);
        self.render_logs(true);
    }

    fn on_log_search_changed(&mut self, value: &str) {
        self.log_search = value.trim().to_lowercase();
        self.render_logs(true);
    }

    fn on_log_copy_clicked(&mut self) {
        let lines: Vec<String> = self
            .log_entries
            .iter()
            .filter(|entry| self.log_matches(entry))
            .map(format_log_line)
            .collect();
        if lines.is_empty() {
            let text = t(&self.lang, "developer.nothingToCopy").to_string();
            self.flash_log_copy(text);
            return;
        }
        let ok = self.copy_to_clipboard(&lines.join("\n"));
        let text = if ok {
            tf(&self.lang, "developer.copied", &[("count", &lines.len().to_string())])
        } else {
            t(&self.lang, "developer.copyFailed")
        };
        self.flash_log_copy(text);
    }

    fn on_log_clear_clicked(&mut self) {
        logger::clear();
        self.reset_log_view();
    }

    fn on_log_jump_to_latest(&mut self) {
        self.ui.invoke_scroll_logs_to_bottom();
        self.ui.set_log_at_bottom(true);
    }

    fn on_setup_api_key_edited(&mut self, value: &str) {
        let trimmed = value.trim().to_string();
        self.setup_set_api_key(trimmed);
        self.schedule_save_ms(500);
    }

    fn on_setup_api_key_committed(&mut self, value: &str) {
        let trimmed = value.trim().to_string();
        self.setup_set_api_key(trimmed);
        self.flush_save();
    }

    fn on_setup_get_key(&self) {
        let url = match self.setup_engine_id() {
            "groq" => Some("https://console.groq.com/keys"),
            "assemblyai" => Some("https://www.assemblyai.com/dashboard"),
            "polza" => Some("https://polza.ai/dashboard"),
            _ => None,
        };
        if let Some(url) = url {
            if let Err(e) = app_ops::open_link(url) {
                log::error!("Failed to open the page: {}", e);
            }
        }
    }

    fn on_setup_next(&mut self) {
        if self.setup_step == 3 {
            self.close_setup(true);
            return;
        }
        if self.setup_step == 1 {
            if let Some(engine) = engine_from_id(self.setup_engine_id()) {
                self.settings.engine = engine;
                self.render_labels();
            }
        }
        self.save_quietly();
        self.setup_step += 1;
        self.render_setup();
    }

    fn on_setup_back(&mut self) {
        if self.setup_step > 0 {
            self.setup_step -= 1;
            self.render_setup();
        }
    }

    fn on_setup_engine_picked(&mut self, engine_id: &str) {
        let Some(engine) = engine_from_id(engine_id) else {
            return;
        };
        self.setup_engine_choice = engine_id.to_string();
        self.settings.engine = engine;
        self.ui.set_engine_index(engine_index(engine));
        self.save_quietly();
        self.render_setup();
    }

    fn on_setup_local_model_picked(&mut self, id: &str) {
        self.settings.local_model = id.to_string();
        self.save_quietly();
        self.render_local();
    }

    fn on_setup_local_model_download(&mut self, id: &str) {
        self.settings.local_model = id.to_string();
        self.save_quietly();
        self.render_local();
        self.local_start(&format!("model:{}", id), |engine| engine.download_model(id));
    }

    // ── Settings autostart toggle from setup ───────────────

    fn on_setup_autostart_toggled(&mut self, value: bool) {
        self.setup_autostart = value;
        self.ui.set_settings_autostart(value);
    }
}

fn engine_from_id(id: &str) -> Option<Engine> {
    match id {
        "local" => Some(Engine::Local),
        "groq" => Some(Engine::Groq),
        "assemblyai" => Some(Engine::AssemblyAi),
        "polza" => Some(Engine::Polza),
        _ => None,
    }
}

fn engine_index(engine: Engine) -> i32 {
    match engine {
        Engine::Local => 0,
        Engine::Groq => 1,
        Engine::AssemblyAi => 2,
        Engine::Polza => 3,
    }
}

fn set_api_key(settings: &mut Settings, id: &str, value: String) {
    match id {
        "groq" => settings.api_keys.groq = value,
        "polza" => settings.api_keys.polza = value,
        "assemblyai" => settings.api_keys.assemblyai = value,
        "gemini" => settings.api_keys.gemini = value,
        "mistral" => settings.api_keys.mistral = value,
        "exa" => settings.api_keys.exa = value,
        _ => {}
    }
}

// ── Callback registration ───────────────────────────────────

pub fn bind_callbacks(ui: &ui::MainWindow) {
    // Window chrome
    ui.on_section_changed(move |index| {
        super::post(move |ctrl| ctrl.on_section_changed(index));
    });
    ui.on_open_update_clicked(move || {
        super::post(|ctrl| ctrl.open_update());
    });
    ui.on_open_settings_clicked(move || {
        super::post(|ctrl| ctrl.open_settings(0));
    });

    // Basics
    ui.on_basics_indicator_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_basics_indicator_toggled(value));
    });
    ui.on_basics_sounds_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_basics_sounds_toggled(value));
    });
    ui.on_basics_save_chat_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_basics_save_chat_toggled(value));
    });
    ui.on_basics_fullscreen_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_basics_fullscreen_toggled(value));
    });
    ui.on_basics_updates_action_clicked(move || {
        super::post(|ctrl| ctrl.check_updates_now());
    });
    ui.on_basics_updates_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_basics_updates_toggled(value));
    });

    // Engine
    ui.on_engine_changed(move |index| {
        super::post(move |ctrl| ctrl.on_engine_changed(index));
    });
    ui.on_local_download_runtime(move || {
        super::post(|ctrl| ctrl.local_start("runtime", |engine| engine.download_runtime()));
    });
    ui.on_local_download_model(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| {
            let key = format!("model:{}", id);
            let model_id = id.clone();
            ctrl.local_start(&key, |engine| engine.download_model(&model_id));
        });
    });
    ui.on_local_cancel_download(move |key| {
        let key = key.to_string();
        super::post(move |ctrl| {
            ctrl.app.local_engine().cancel_download(&key);
        });
    });
    ui.on_local_make_model_default(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| {
            ctrl.settings.local_model = id;
            ctrl.save_quietly();
            ctrl.render_local();
        });
    });
    ui.on_local_delete_model(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.local_delete_model_clicked(&id));
    });
    ui.on_local_backend_changed(move |index| {
        super::post(move |ctrl| ctrl.on_local_backend_changed(index));
    });
    ui.on_local_subtab_changed(move |index| {
        super::post(move |ctrl| {
            ctrl.local_subtab = index;
            ctrl.render_tiny();
        });
    });
    ui.on_tiny_search_changed(move |query| {
        let query = query.to_string();
        super::post(move |ctrl| {
            ctrl.tiny_search = query;
            ctrl.render_tiny();
        });
    });
    ui.on_tiny_filter_changed(move |index| {
        super::post(move |ctrl| {
            ctrl.tiny_filter = index;
            ctrl.tiny_confirm_batch_delete = false;
            ctrl.render_tiny();
        });
    });
    ui.on_tiny_select_visible(move || {
        super::post(|ctrl| ctrl.tiny_select_visible());
    });
    ui.on_tiny_clear_selection(move || {
        super::post(|ctrl| {
            ctrl.tiny_selected.clear();
            ctrl.tiny_confirm_batch_delete = false;
            ctrl.render_tiny();
        });
    });
    ui.on_tiny_toggle_pack(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.tiny_toggle_pack(&id));
    });
    ui.on_tiny_download_pack(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| {
            let key = tiny_catalog::model_key(&id);
            let include_lid = ctrl.settings.tiny_auto_detect;
            let pack_id = id.clone();
            ctrl.local_start(&key, |engine| engine.download_tiny_pack(&pack_id, include_lid));
        });
    });
    ui.on_tiny_make_default(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| {
            ctrl.settings.local_model = tiny_catalog::model_key(&id);
            ctrl.save_quietly();
            ctrl.render_local();
        });
    });
    ui.on_tiny_delete_pack(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.tiny_delete_pack_clicked(&id));
    });
    ui.on_tiny_batch_download(move || {
        super::post(|ctrl| ctrl.tiny_batch_download());
    });
    ui.on_tiny_batch_delete(move || {
        super::post(|ctrl| ctrl.tiny_batch_delete_clicked());
    });
    ui.on_tiny_download_all(move || {
        super::post(|ctrl| ctrl.tiny_download_all());
    });
    ui.on_tiny_cancel_all(move || {
        super::post(|ctrl| {
            ctrl.app.local_engine().cancel_all_tiny_downloads();
        });
    });
    ui.on_tiny_retry_failed(move || {
        super::post(|ctrl| ctrl.tiny_retry_failed());
    });
    ui.on_tiny_reset_filter(move || {
        super::post(|ctrl| {
            ctrl.tiny_search.clear();
            ctrl.tiny_filter = 0;
            ctrl.ui.set_tiny_search("".into());
            ctrl.render_tiny();
        });
    });
    ui.on_tiny_auto_detect_toggled(move |value| {
        super::post(move |ctrl| {
            ctrl.settings.tiny_auto_detect = value;
            ctrl.save_quietly();
            ctrl.render_tiny();
        });
    });
    ui.on_tiny_realtime_toggled(move |value| {
        super::post(move |ctrl| {
            ctrl.settings.tiny_realtime = value;
            ctrl.save_quietly();
            ctrl.render_tiny();
        });
    });
    ui.on_engine_polza_changed(move |model, provider| {
        let model = model.to_string();
        let provider = provider.to_string();
        super::post(move |ctrl| ctrl.on_engine_polza_changed(&model, &provider));
    });
    ui.on_engine_fallback_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_engine_fallback_toggled(value));
    });

    // Post-processing
    ui.on_post_mode_changed(move |index| {
        super::post(move |ctrl| ctrl.on_post_mode_changed(index));
    });
    ui.on_post_translate_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_post_translate_toggled(value));
    });
    ui.on_post_translate_language_picked(move |code| {
        let code = code.to_string();
        super::post(move |ctrl| ctrl.on_post_translate_language_picked(&code));
    });
    ui.on_post_polza_provider_changed(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_post_polza_provider_changed(&value));
    });
    ui.on_post_refresh_models(move || {
        super::post(|ctrl| ctrl.load_models(PickerSection::Post, true));
    });
    ui.on_post_search_changed(move |_value| {
        super::post(|ctrl| ctrl.render_picker(PickerSection::Post, false));
    });
    ui.on_post_model_selected(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.on_model_selected(PickerSection::Post, &id));
    });
    ui.on_post_preset_changed(move |index| {
        super::post(move |ctrl| ctrl.on_post_preset_changed(index));
    });
    ui.on_post_custom_prompt_edited(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_post_custom_prompt_edited(&value));
    });
    ui.on_post_custom_prompt_blurred(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_post_custom_prompt_blurred(&value));
    });
    ui.on_post_nothink_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_post_nothink_toggled(value));
    });
    ui.on_post_test_nothink(move || {
        super::post(|ctrl| ctrl.run_nothink_test(NoThinkSection::Post));
    });
    ui.on_post_append_space_toggled(move |value| {
        super::post(move |ctrl| {
            ctrl.settings.append_space = value;
            ctrl.ui.set_post_append_space(value);
            ctrl.save_quietly();
        });
    });

    // Quick Ask
    ui.on_ask_enabled_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_ask_enabled_toggled(value));
    });
    ui.on_ask_hotkey_badge_clicked(move || {
        super::post(|ctrl| ctrl.open_settings(2));
    });
    ui.on_ask_polza_provider_changed(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_ask_polza_provider_changed(&value));
    });
    ui.on_ask_refresh_models(move || {
        super::post(|ctrl| ctrl.load_models(PickerSection::Ask, true));
    });
    ui.on_ask_search_changed(move |_value| {
        super::post(|ctrl| ctrl.render_picker(PickerSection::Ask, false));
    });
    ui.on_ask_model_selected(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.on_model_selected(PickerSection::Ask, &id));
    });
    ui.on_ask_reasoning_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_ask_reasoning_toggled(value));
    });
    ui.on_ask_edit_custom_clicked(move || {
        super::post(|ctrl| ctrl.start_custom_reasoning_edit());
    });
    ui.on_ask_custom_submitted(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_ask_custom_submitted(&value));
    });
    ui.on_ask_custom_escaped(move || {
        super::post(|ctrl| ctrl.on_ask_custom_escaped());
    });
    ui.on_ask_custom_blurred(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_ask_custom_submitted(&value));
    });
    ui.on_ask_web_search_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_ask_web_search_toggled(value));
    });

    // Select&Edit
    ui.on_select_enabled_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_select_enabled_toggled(value));
    });
    ui.on_select_hotkey_badge_clicked(move || {
        super::post(|ctrl| ctrl.open_settings(2));
    });
    ui.on_select_polza_provider_changed(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_select_polza_provider_changed(&value));
    });
    ui.on_select_refresh_models(move || {
        super::post(|ctrl| ctrl.load_models(PickerSection::Select, true));
    });
    ui.on_select_search_changed(move |_value| {
        super::post(|ctrl| ctrl.render_picker(PickerSection::Select, false));
    });
    ui.on_select_model_selected(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.on_model_selected(PickerSection::Select, &id));
    });
    ui.on_select_nothink_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_select_nothink_toggled(value));
    });
    ui.on_select_test_nothink(move || {
        super::post(|ctrl| ctrl.run_nothink_test(NoThinkSection::Select));
    });

    // History
    ui.on_history_open_folder(move || {
        crate::app::spawn(async move {
            let result = crate::app::spawn_blocking(app_ops::open_history_folder)
                .await
                .map_err(|e| format!("Task stopped: {}", e))
                .and_then(|r| r);
            super::post(move |ctrl| {
                if let Err(error) = result {
                    let text = tf(&ctrl.lang, "history.openFailed", &[("error", &error)]);
                    ctrl.show_history_status(text, true);
                }
            });
        });
    });
    ui.on_history_upload_clicked(move || {
        super::post(|ctrl| {
            let path = file_dialog::pick_audio_file(ctrl.win.hwnd_raw(), &ctrl.lang);
            if let Some(path) = path {
                ctrl.start_upload_path(path);
            }
        });
    });
    ui.on_history_copy_entry_text(move |id, processed| {
        let id = id.parse::<u64>().unwrap_or(0);
        super::post(move |ctrl| ctrl.copy_history_text(id, processed));
    });
    ui.on_history_postprocess_entry(move |id| {
        let id = id.parse::<u64>().unwrap_or(0);
        super::post(move |ctrl| ctrl.postprocess_history_entry(id));
    });
    ui.on_history_delete_entry(move |id| {
        let id = id.parse::<u64>().unwrap_or(0);
        super::post(move |ctrl| ctrl.delete_history_entry(id));
    });
    ui.on_history_toggle_audio(move |id| {
        let id = id.parse::<u64>().unwrap_or(0);
        super::post(move |ctrl| ctrl.toggle_history_audio(id));
    });
    ui.on_history_seek_audio(move |id, ratio| {
        let id = id.parse::<u64>().unwrap_or(0);
        super::post(move |ctrl| ctrl.seek_history_audio(id, ratio));
    });

    // Settings modal
    ui.on_settings_closed(move || {
        super::post(|ctrl| ctrl.on_settings_closed());
    });
    ui.on_settings_tab_changed(move |index| {
        super::post(move |ctrl| ctrl.on_settings_tab_changed(index));
    });
    ui.on_settings_autostart_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_autostart_toggled(value));
    });
    ui.on_settings_language_changed(move |index| {
        super::post(move |ctrl| {
            let lang = if index == 1 { "ru" } else { "en" };
            ctrl.choose_language(lang);
        });
    });
    ui.on_settings_post_process_assistants_toggled(move |value| {
        super::post(move |ctrl| {
            ctrl.settings.post_process_assistants = value;
            ctrl.ui.set_settings_post_process_assistants(value);
            ctrl.save_quietly();
        });
    });
    ui.on_settings_open_setup_clicked(move || {
        super::post(|ctrl| {
            ctrl.close_settings();
            ctrl.open_setup();
        });
    });
    ui.on_settings_developer_mode_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_developer_mode_toggled(value));
    });
    ui.on_api_key_edited(move |id, value| {
        let id = id.to_string();
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_api_key_edited(&id, &value));
    });
    ui.on_api_key_committed(move |id, value| {
        let id = id.to_string();
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_api_key_committed(&id, &value));
    });
    ui.on_start_record_hotkey(move |slot| {
        let slot = slot.to_string();
        super::post(move |ctrl| {
            let target = match slot.as_str() {
                "dictation" => Some(HotkeySlot::Dictation),
                "ask" => Some(HotkeySlot::Ask),
                "selectedit" => Some(HotkeySlot::SelectEdit),
                "postprocess" => Some(HotkeySlot::PostProcess),
                _ => None,
            };
            if let Some(target) = target {
                ctrl.start_hotkey_recording(target);
            }
        });
    });
    ui.on_recording_mode_changed(move |index| {
        super::post(move |ctrl| ctrl.on_recording_mode_changed(index));
    });
    ui.on_log_level_changed(move |index| {
        super::post(move |ctrl| ctrl.on_log_level_changed(index));
    });
    ui.on_log_search_changed(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_log_search_changed(&value));
    });
    ui.on_log_copy_clicked(move || {
        super::post(|ctrl| ctrl.on_log_copy_clicked());
    });
    ui.on_log_clear_clicked(move || {
        super::post(|ctrl| ctrl.on_log_clear_clicked());
    });
    ui.on_log_jump_to_latest(move || {
        super::post(|ctrl| ctrl.on_log_jump_to_latest());
    });

    // Setup wizard
    ui.on_setup_skip_clicked(move || {
        super::post(|ctrl| ctrl.close_setup(false));
    });
    ui.on_setup_back_clicked(move || {
        super::post(|ctrl| ctrl.on_setup_back());
    });
    ui.on_setup_next_clicked(move || {
        super::post(|ctrl| ctrl.on_setup_next());
    });
    ui.on_setup_language_picked(move |index| {
        super::post(move |ctrl| {
            let lang = if index == 1 { "ru" } else { "en" };
            ctrl.choose_language(lang);
            if ctrl.setup_open {
                ctrl.render_setup();
            }
        });
    });
    ui.on_setup_engine_picked(move |engine| {
        let engine = engine.to_string();
        super::post(move |ctrl| ctrl.on_setup_engine_picked(&engine));
    });
    ui.on_setup_local_model_picked(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.on_setup_local_model_picked(&id));
    });
    ui.on_setup_local_model_download(move |id| {
        let id = id.to_string();
        super::post(move |ctrl| ctrl.on_setup_local_model_download(&id));
    });
    ui.on_setup_api_key_edited(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_setup_api_key_edited(&value));
    });
    ui.on_setup_api_key_committed(move |value| {
        let value = value.to_string();
        super::post(move |ctrl| ctrl.on_setup_api_key_committed(&value));
    });
    ui.on_setup_get_key_clicked(move || {
        super::post(|ctrl| ctrl.on_setup_get_key());
    });
    ui.on_setup_record_hotkey_clicked(move || {
        super::post(|ctrl| ctrl.start_hotkey_recording(HotkeySlot::SetupDictation));
    });
    ui.on_setup_autostart_toggled(move |value| {
        super::post(move |ctrl| ctrl.on_setup_autostart_toggled(value));
    });

    // Dropdown popup
    ui.on_open_dropdown(move |which, x, y, w, h| {
        let which = which.to_string();
        super::post(move |ctrl| ctrl.open_dropdown(&which, x, y, w, h));
    });
    ui.on_dropdown_picked(move |which, id| {
        let which = which.to_string();
        let id = id.to_string();
        super::post(move |ctrl| ctrl.on_dropdown_picked(&which, &id));
    });
    ui.on_dropdown_dismissed(move || {
        super::post(|ctrl| ctrl.ui.set_active_dropdown_id("".into()));
    });
}


#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use crate::local::{runtime::Paths, LocalEngine};
    use slint::ComponentHandle;

    fn with_controller(test: &str, f: impl FnOnce(&mut Controller) + Send + 'static) {
        let test = test.to_string();
        std::thread::spawn(move || {
            super::super::platform::install().expect("install MainPlatform");
            let ui = ui::MainWindow::new().expect("create MainWindow");
            let win = super::super::platform::current().expect("window adapter");
            win.open().expect("open offscreen window");
            let dir = std::env::temp_dir().join(format!(
                "typr-controller-{}-{}",
                test,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut settings = Settings::default();
            settings.setup_done = true;
            settings.language = "en".to_string();
            settings.recognition_language = "ru".to_string();
            let core = AppHandle::new(
                settings,
                dir.clone(),
                LocalEngine::new(Paths::new(dir.join("local"))),
            );
            let mut controller = Controller::new(core, ui.clone_strong(), win.clone());
            f(&mut controller);
            controller.shutdown();
            win.close_immediately();
            drop(controller);
            drop(ui);
            super::super::platform::cleanup_class();
            let _ = std::fs::remove_dir_all(&dir);
        })
        .join()
        .expect("controller test thread");
    }

    #[test]
    fn controller_status_pill_stays_short_and_details_hold_the_message() {
        // The pill label is always short; the full text goes to the detail
        let error = "Groq API key not set. Add it in the API keys section.";
        let (state, label, detail) =
            Controller::status_parts("en", &StatusView::Error(error.to_string()));
        assert_eq!(state, "error");
        assert_eq!(label, t("en", "status.error"));
        assert_eq!(detail, error);

        let (state, label, detail) = Controller::status_parts(
            "en",
            &StatusView::Notice {
                engine: "Groq".to_string(),
                error: error.to_string(),
            },
        );
        assert_eq!(state, "notice");
        assert_eq!(label, t("en", "status.fallback"));
        assert!(detail.contains("Groq") && detail.contains(error));

        let (state, label, detail) = Controller::status_parts("ru", &StatusView::Paused);
        assert_eq!(state, "paused");
        assert_eq!(label, t("ru", "status.hotkeyOff"));
        assert_eq!(detail, t("ru", "status.hotkeyOffHint"));
    }

    #[test]
    fn controller_form_language_dropdowns_and_pickers() {
        with_controller("form", |ctrl| {
            assert_eq!(ctrl.ui.get_active_section(), 0);
            assert_eq!(
                ctrl.ui.global::<ui::Strings<'_>>().get_nav_general().as_str(),
                "Basics"
            );
            assert_eq!(ctrl.ui.get_recognition_lang_label().as_str(), "Russian");
            assert_eq!(ctrl.ui.get_language_index(), 0);
            assert_eq!(ctrl.ui.get_engine_index(), 1);

            // Dropdown items and pick
            ctrl.open_dropdown("engine-rec-lang", 10.0, 20.0, 200.0, 32.0);
            assert_eq!(ctrl.ui.get_active_dropdown_id().as_str(), "engine-rec-lang");
            assert_eq!(ctrl.ui.get_dropdown_selected_id().as_str(), "ru");
            let items = ctrl.ui.get_dropdown_items();
            assert!(items.row_count() >= 10);
            ctrl.on_dropdown_picked("engine-rec-lang", "en");
            assert_eq!(ctrl.ui.get_active_dropdown_id().as_str(), "");
            assert_eq!(ctrl.settings.recognition_language, "en");
            assert_eq!(ctrl.app.settings().recognition_language, "en");
            assert_eq!(ctrl.ui.get_recognition_lang_label().as_str(), "English");

            // Language switches all strings and persisted choice
            ctrl.choose_language("ru");
            assert_eq!(
                ctrl.ui.global::<ui::Strings<'_>>().get_nav_general().as_str(),
                "Основное"
            );
            assert_eq!(ctrl.ui.get_language_index(), 1);
            assert_eq!(ctrl.app.settings().language, "ru");

            // Basics toggle saves and reflects
            ctrl.on_basics_sounds_toggled(false);
            assert!(!ctrl.settings.sounds);
            assert!(!ctrl.app.settings().sounds);
            assert!(!ctrl.ui.get_basics_sounds());

            // Provider picker: provider change resets search and saves
            ctrl.ui.set_post_model_search("query".into());
            ctrl.on_provider_picked(PickerSection::Post, PostProvider::Mistral);
            assert_eq!(ctrl.settings.post_process.provider, PostProvider::Mistral);
            assert_eq!(ctrl.app.settings().post_process.provider, PostProvider::Mistral);
            assert_eq!(ctrl.ui.get_post_provider().as_str(), "mistral");
            assert_eq!(ctrl.ui.get_post_provider_label().as_str(), "Mistral");
            assert_eq!(ctrl.ui.get_post_model_search().as_str(), "");

            // Model pick updates per-provider model and current label
            ctrl.on_model_selected(PickerSection::Post, "mistral-small");
            assert_eq!(ctrl.settings.post_process.mistral.model, "mistral-small");
            assert_eq!(ctrl.app.settings().post_process.mistral.model, "mistral-small");
            assert_eq!(ctrl.ui.get_post_model_id().as_str(), "mistral-small");
            assert!(ctrl
                .ui
                .get_post_model_current_label()
                .as_str()
                .contains("mistral-small"));

            // Reasoning custom edit round-trip
            ctrl.settings.quick_ask.reasoning_mode = ReasoningMode::Custom;
            ctrl.settings.quick_ask.reasoning_custom.clear();
            ctrl.render_reasoning();
            assert_eq!(ctrl.ui.get_ask_reasoning_mode_label().as_str(), "custom");
            ctrl.start_custom_reasoning_edit();
            assert!(ctrl.ui.get_ask_editing_reasoning_custom());
            ctrl.on_ask_custom_submitted("xhigh");
            assert!(!ctrl.ui.get_ask_editing_reasoning_custom());
            assert_eq!(ctrl.settings.quick_ask.reasoning_custom, "xhigh");
            assert_eq!(ctrl.ui.get_ask_reasoning_mode_label().as_str(), "xhigh");
        });
    }

    #[test]
    fn controller_records_hotkeys_and_handles_capture_errors() {
        with_controller("hotkeys", |ctrl| {
            // Keep global shortcuts from registering during the test
            ctrl.app.set_hotkey_enabled_flag(false);
            ctrl.start_hotkey_recording(HotkeySlot::Ask);
            assert_eq!(ctrl.ui.get_recording_hotkey_slot().as_str(), "ask");
            assert_eq!(
                ctrl.ui.get_ask_hotkey_display().as_str(),
                t("en", "hotkeys.askPressKeys")
            );
            assert!(ctrl.app.swap_hotkeys_paused(true));
            // Recording two modifiers: Ctrl + Alt
            ctrl.on_capture_input(CaptureInput::Key { vk: 0xA2, scan: 0, extended: false, pressed: true });
            ctrl.on_capture_input(CaptureInput::Key { vk: 0xA4, scan: 0, extended: false, pressed: true });
            ctrl.on_capture_input(CaptureInput::Key { vk: 0xA4, scan: 0, extended: false, pressed: false });
            ctrl.on_capture_input(CaptureInput::Key { vk: 0xA2, scan: 0, extended: false, pressed: false });
            assert_eq!(ctrl.settings.ask_hotkey, "Ctrl+Alt");
            assert_eq!(ctrl.app.settings().ask_hotkey, "Ctrl+Alt");
            assert_eq!(ctrl.ui.get_ask_hotkey_display().as_str(), "Ctrl+Alt");
            assert_eq!(ctrl.ui.get_recording_hotkey_slot().as_str(), "");
            assert!(ctrl.recording.is_none());

            // Single Ctrl is not enough for Quick Ask: complains, stays recording
            ctrl.start_hotkey_recording(HotkeySlot::Ask);
            ctrl.on_capture_input(CaptureInput::Key { vk: 0xA2, scan: 0, extended: false, pressed: true });
            ctrl.on_capture_input(CaptureInput::Key { vk: 0xA2, scan: 0, extended: false, pressed: false });
            assert!(ctrl.recording.is_some());
            assert_eq!(
                ctrl.ui.get_ask_hotkey_display().as_str(),
                t("en", "recording.needKeys")
            );
            // Escape cancels recording and clears UI state
            ctrl.on_capture_input(CaptureInput::Key { vk: 0x1B, scan: 0, extended: false, pressed: true });
            assert!(ctrl.recording.is_none());
            assert_eq!(ctrl.ui.get_recording_hotkey_slot().as_str(), "");
            assert_eq!(ctrl.ui.get_ask_hotkey_display().as_str(), "Ctrl+Alt");
        });
    }

    #[test]
    fn controller_formats_sizes_and_sorts_hotkeys() {
        assert_eq!(format_size("en", 740_363_168), "740 MB");
        assert_eq!(format_size("ru", 17_433_342), "17 МБ");
        assert_eq!(format_size("en", 1_668_741_440), "1.67 GB");
        assert_eq!(format_size("ru", 1_668_741_440), "1,67 ГБ");
        assert_eq!(sort_hotkey_keys(&["Space".into(), "Shift".into(), "Ctrl".into()]), "Ctrl+Shift+Space");
        assert_eq!(format_hotkey("en", "Ctrl+Shift+KeyA"), "Ctrl+Shift+A");
        assert_eq!(format_hotkey("ru", "MouseBack"), "Мышь: назад");
        assert_eq!(format_duration(65.4), "1:05");
    }
}
