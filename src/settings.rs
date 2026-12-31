//! Typr's settings and their file, config.json in the app data folder.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// An enum saved as a plain string id in config.json. An unknown id (a typo,
/// a value from a newer version) reads as the default instead of failing the
/// whole file.
macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        $name:ident (default $default:ident) {
            $($(#[$vmeta:meta])* $variant:ident = $id:literal $(| $alias:literal)*,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(from = "String", into = "String")]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant,)+];

            pub fn id(self) -> &'static str {
                match self {
                    $($name::$variant => $id,)+
                }
            }

            pub fn parse(id: &str) -> Option<Self> {
                match id.trim() {
                    $($id $(| $alias)* => Some($name::$variant),)+
                    _ => None,
                }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                $name::$default
            }
        }

        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self::parse(&id).unwrap_or_default()
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.id().to_string()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.id())
            }
        }
    };
}

string_enum! {
    /// What turns the speech into text. In the order of the tray menu and
    /// the Engine section. A config with the OpenAI-compatible engine, which
    /// is gone ("openai"), reads as the default.
    Engine (default Groq) {
        Local = "local",
        Groq = "groq",
        AssemblyAi = "assemblyai",
        Polza = "polza",
    }
}

impl Engine {
    /// Name for logs, messages and the tray menu (English)
    pub fn label(self) -> &'static str {
        match self {
            Engine::Local => "Local",
            Engine::Groq => "Groq",
            Engine::AssemblyAi => "AssemblyAI",
            Engine::Polza => "Polza",
        }
    }

    pub fn is_cloud(self) -> bool {
        self != Engine::Local
    }
}

string_enum! {
    RecordingMode (default PushToTalk) {
        /// The hotkey starts a dictation, the next press stops it
        Toggle = "toggle",
        /// Records while the hotkey is held
        PushToTalk = "push-to-talk",
    }
}

string_enum! {
    /// Service that runs a language model (post-processing, quick ask). A
    /// config with OpenRouter, which Mistral replaced ("openrouter"), reads
    /// as the default.
    PostProvider (default Gemini) {
        Gemini = "gemini",
        Mistral = "mistral",
        Groq = "groq",
        Polza = "polza",
    }
}

string_enum! {
    /// Post-processing style. The removed presets ("chill", "proper" and the
    /// older "official") read as the default.
    Preset (default Base) {
        Base = "base",
        Custom = "custom",
    }
}

string_enum! {
    /// Language the dictation is translated into (Post-processing →
    /// Translation); names and detection in translate.rs.
    TranslationLanguage (default English) {
        English = "en",
        Russian = "ru",
        Ukrainian = "uk",
        Spanish = "es",
        French = "fr",
        German = "de",
        Chinese = "zh",
        Japanese = "ja",
        Hindi = "hi",
        Hebrew = "he",
        Persian = "fa",
        Arabic = "ar",
        Portuguese = "pt",
        Korean = "ko",
        Turkish = "tr",
        Italian = "it",
    }
}

string_enum! {
    /// How hard a section asks the model not to reason (NoThink; quick ask
    /// and post-processing): which request field carries the value depends
    /// on the provider.
    NoThinkMode (default None) {
        /// No reasoning at all: `reasoning_effort: "none"` (Groq, Mistral),
        /// Polza `reasoning: {effort: "none"}`, Gemini `thinkingBudget: 0`
        None = "none",
        /// The least reasoning the model allows: `reasoning_effort: "low"`
        Low = "low",
        /// The explicit disable flag: Polza `reasoning: {enabled: false}`;
        /// `reasoning_effort: "disabled"` where an OpenAI-compatible API takes it
        Disabled = "disabled",
    }
}

string_enum! {
    /// How much reasoning quick ask asks the model for (Reasoning): which
    /// request field carries the value depends on the provider.
    ReasoningMode (default None) {
        /// No reasoning at all: `reasoning_effort: "none"` (Groq, Mistral),
        /// Polza `reasoning: {effort: "none"}`, Gemini `thinkingBudget: 0`
        None = "none",
        /// `reasoning_effort: "low"`
        Low = "low",
        /// `reasoning_effort: "medium"`
        Medium = "medium",
        /// `reasoning_effort: "high"`
        High = "high",
        /// The user's own parameter (`reasoningCustom`), sent as the effort
        /// value verbatim
        Custom = "custom",
    }
}

/// Languages offered for recognition; empty means detect automatically.
pub const RECOGNITION_LANGUAGES: &[&str] = &["ru", "en", "uk", "de", "fr", "es", "it", "pt", "pl"];

fn default_true() -> bool {
    true
}

/// The API key of every service, in one place (the API keys section). The
/// other sections only choose a service and a model.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ApiKeys {
    pub groq: String,
    pub polza: String,
    pub assemblyai: String,
    pub gemini: String,
    pub mistral: String,
    /// Web search for quick ask
    pub exa: String,
}

impl ApiKeys {
    /// Every key with its name in config.json
    pub fn all(&self) -> [(&'static str, &str); 6] {
        [
            ("groq", &self.groq),
            ("polza", &self.polza),
            ("assemblyai", &self.assemblyai),
            ("gemini", &self.gemini),
            ("mistral", &self.mistral),
            ("exa", &self.exa),
        ]
    }

    /// The key of a language model provider (post-processing, quick ask).
    pub fn model(&self, provider: PostProvider) -> &str {
        match provider {
            PostProvider::Gemini => self.gemini.trim(),
            PostProvider::Mistral => self.mistral.trim(),
            PostProvider::Groq => self.groq.trim(),
            PostProvider::Polza => self.polza.trim(),
        }
    }

    /// The key of a cloud engine; the local one has none.
    pub fn engine(&self, engine: Engine) -> &str {
        match engine {
            Engine::Groq => self.groq.trim(),
            Engine::AssemblyAi => self.assemblyai.trim(),
            Engine::Polza => self.polza.trim(),
            Engine::Local => "",
        }
    }

    pub fn exa(&self) -> &str {
        self.exa.trim()
    }
}

/// Where the keys were kept before the API keys section, by their new name.
/// The first one set becomes the shared key.
const OLD_KEY_PLACES: &[(&str, &[&[&str]])] = &[
    ("groq", &[&["groqApiKey"], &["postProcess", "groq", "apiKey"], &["quickAsk", "groq", "apiKey"]]),
    ("polza", &[&["polzaApiKey"], &["postProcess", "polza", "apiKey"], &["quickAsk", "polza", "apiKey"]]),
    ("assemblyai", &[&["assemblyaiApiKey"]]),
    ("gemini", &[&["postProcess", "gemini", "apiKey"], &["quickAsk", "gemini", "apiKey"]]),
    ("exa", &[&["quickAsk", "exaApiKey"]]),
];

/// Takes the string at `path` out of the config, if it is there.
fn take_string(root: &mut Map<String, Value>, path: &[&str]) -> Option<String> {
    let (last, parents) = path.split_last()?;
    let mut object = root;
    for name in parents {
        object = object.get_mut(*name)?.as_object_mut()?;
    }
    match object.remove(*last)? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// Quick chat, its own switch and hotkey before 3.4, is quick ask now: the
/// chat hotkey becomes the quick ask one, and a chat that was on turns quick
/// ask on.
fn migrate_quick_chat(config: &mut Value) {
    let Some(root) = config.as_object_mut() else {
        return;
    };
    if let Some(hotkey) = take_string(root, &["chatHotkey"]) {
        if !root.contains_key("askHotkey") {
            root.insert("askHotkey".to_string(), Value::String(hotkey));
        }
    }
    let Some(quick_ask) = root.get_mut("quickAsk").and_then(Value::as_object_mut) else {
        return;
    };
    if quick_ask.remove("chat").and_then(|chat| chat.as_bool()) == Some(true) {
        quick_ask.insert("enabled".to_string(), Value::Bool(true));
        log::info!("Quick chat is part of quick ask now: quick ask is on");
    }
}

/// Parakeet TDT 0.6B v3 is Parakeet Ultra now: an old config points at the
/// new model.
fn migrate_local_model(config: &mut Value) {
    let Some(root) = config.as_object_mut() else {
        return;
    };
    if root.get("localModel").and_then(Value::as_str) == Some("parakeet-tdt-0.6b-v3") {
        root.insert("localModel".to_string(), Value::String("parakeet-ultra".to_string()));
    }
}

/// Quick ask asks for a set amount of reasoning now (Reasoning), NoThink
/// asked against it: the old switch and parameter move to the new names,
/// "disabled" counting as "none".
fn migrate_quick_ask_reasoning(config: &mut Value) {
    let Some(quick_ask) = config
        .as_object_mut()
        .and_then(|root| root.get_mut("quickAsk"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if let Some(mode) = quick_ask.remove("noThinkMode") {
        if !quick_ask.contains_key("reasoningMode") {
            let mode = mode.as_str().unwrap_or_default();
            let mode = if mode == "disabled" { "none" } else { mode };
            quick_ask.insert("reasoningMode".to_string(), Value::String(mode.to_string()));
        }
    }
    if let Some(no_think) = quick_ask.remove("noThink") {
        if !quick_ask.contains_key("reasoning") {
            quick_ask.insert("reasoning".to_string(), no_think);
        }
    }
}

/// Moves the keys of a config from before the API keys section (each engine
/// and section had its own) into `apiKeys`. A key already there stays.
fn migrate_keys(config: &mut Value) {
    let Some(root) = config.as_object_mut() else {
        return;
    };
    let mut keys = root
        .get("apiKeys")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut moved = Vec::new();
    for (name, places) in OLD_KEY_PLACES {
        let found: Vec<String> = places
            .iter()
            .filter_map(|path| take_string(root, path))
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty())
            .collect();
        let Some(first) = found.first() else {
            continue;
        };
        let current = keys.get(*name).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let kept = if current.is_empty() {
            keys.insert(name.to_string(), Value::String(first.clone()));
            moved.push(*name);
            first.clone()
        } else {
            current
        };
        if found.iter().any(|key| *key != kept) {
            log::warn!(
                "The settings had different {} keys in different sections; API keys keeps one of them",
                name
            );
        }
    }
    if !moved.is_empty() {
        log::info!("API keys moved to the API keys section: {}", moved.join(", "));
    }
    root.insert("apiKeys".to_string(), Value::Object(keys));
}

/// The model chosen with one language model provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProviderModel {
    pub model: String,
    /// Sub-provider that serves the model (Polza only); empty means automatic
    #[serde(rename = "providerId", skip_serializing_if = "String::is_empty")]
    pub provider_id: String,
}

/// A language model rewrites the transcribed text before it is pasted.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PostProcess {
    pub enabled: bool,
    /// Post-processing runs only for dictations made with its own hotkey;
    /// the dictation hotkey pastes the text as transcribed
    #[serde(rename = "workOnHotkey")]
    pub work_on_hotkey: bool,
    pub provider: PostProvider,
    pub preset: Preset,
    /// The user's own instructions for the "custom" preset
    #[serde(rename = "customPrompt")]
    pub custom_prompt: String,
    /// The same model translates the dictation into `translate_to`, with
    /// post-processing off too; a dictation already in that language isn't sent
    pub translate: bool,
    #[serde(rename = "translateTo")]
    pub translate_to: TranslationLanguage,
    /// Ask the model not to reason, or to reason minimally (NoThink)
    #[serde(rename = "noThink")]
    pub no_think: bool,
    /// How the NoThink request is passed
    #[serde(rename = "noThinkMode")]
    pub no_think_mode: NoThinkMode,
    pub gemini: ProviderModel,
    pub mistral: ProviderModel,
    pub groq: ProviderModel,
    pub polza: ProviderModel,
}

impl PostProcess {
    /// Whether dictations go to the model at all (edited, translated or both)
    pub fn uses_model(&self) -> bool {
        self.enabled || self.translate
    }

    /// Whether a dictation from the dictation hotkey goes to the model by
    /// itself (Always), rather than only through the post-processing hotkey
    pub fn automatic(&self) -> bool {
        self.enabled && !self.work_on_hotkey
    }

    pub fn provider_settings(&self, provider: PostProvider) -> &ProviderModel {
        match provider {
            PostProvider::Gemini => &self.gemini,
            PostProvider::Mistral => &self.mistral,
            PostProvider::Groq => &self.groq,
            PostProvider::Polza => &self.polza,
        }
    }

    fn providers(&self) -> impl Iterator<Item = (PostProvider, &ProviderModel)> {
        PostProvider::ALL
            .iter()
            .map(move |&provider| (provider, self.provider_settings(provider)))
    }
}

/// Quick ask: with text selected anywhere, the hotkey records a question
/// about it instead of a dictation, and a language model answers in a small
/// window that grows out of the recording indicator; `Settings::ask_hotkey`
/// opens that window empty. While it is open, the hotkey asks follow-up
/// questions (or types into its text field).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct QuickAsk {
    pub enabled: bool,
    /// Keep the current conversation in memory when its window closes;
    /// the window's plus starts a new one
    #[serde(rename = "saveChat")]
    pub save_chat: bool,
    pub provider: PostProvider,
    pub gemini: ProviderModel,
    pub mistral: ProviderModel,
    pub groq: ProviderModel,
    pub polza: ProviderModel,
    /// The model may search the web (Exa) when a question needs it
    #[serde(rename = "webSearch")]
    pub web_search: bool,
    /// Ask the model for a set amount of reasoning (Reasoning)
    #[serde(rename = "reasoning")]
    pub reasoning: bool,
    /// How much reasoning the request asks for
    #[serde(rename = "reasoningMode")]
    pub reasoning_mode: ReasoningMode,
    /// The parameter of the "custom" reasoning mode
    #[serde(rename = "reasoningCustom")]
    pub reasoning_custom: String,
}

impl QuickAsk {
    pub fn provider_settings(&self, provider: PostProvider) -> &ProviderModel {
        match provider {
            PostProvider::Gemini => &self.gemini,
            PostProvider::Mistral => &self.mistral,
            PostProvider::Groq => &self.groq,
            PostProvider::Polza => &self.polza,
        }
    }

    fn providers(&self) -> impl Iterator<Item = (PostProvider, &ProviderModel)> {
        PostProvider::ALL
            .iter()
            .map(move |&provider| (provider, self.provider_settings(provider)))
    }
}

/// Select&Edit: with text selected, its hotkey records an instruction,
/// and a language model rewrites the selected text the way it asks; the
/// reply replaces the selection. Every request stands alone: the model
/// sees only the selection and the instruction, never the previous edits.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SelectEdit {
    pub enabled: bool,
    pub provider: PostProvider,
    pub gemini: ProviderModel,
    pub mistral: ProviderModel,
    pub groq: ProviderModel,
    pub polza: ProviderModel,
    /// Ask the model not to reason, or to reason minimally (NoThink)
    #[serde(rename = "noThink")]
    pub no_think: bool,
    /// How the NoThink request is passed
    #[serde(rename = "noThinkMode")]
    pub no_think_mode: NoThinkMode,
}

impl SelectEdit {
    pub fn provider_settings(&self, provider: PostProvider) -> &ProviderModel {
        match provider {
            PostProvider::Gemini => &self.gemini,
            PostProvider::Mistral => &self.mistral,
            PostProvider::Groq => &self.groq,
            PostProvider::Polza => &self.polza,
        }
    }

    fn providers(&self) -> impl Iterator<Item = (PostProvider, &ProviderModel)> {
        PostProvider::ALL
            .iter()
            .map(move |&provider| (provider, self.provider_settings(provider)))
    }
}

/// Everything in config.json. A field missing from the file gets its value
/// from `Default` below.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub microphone: String,
    pub engine: Engine,
    #[serde(rename = "apiKeys")]
    pub api_keys: ApiKeys,
    /// "whisper-large-v3-turbo" or "whisper-large-v3"
    #[serde(rename = "groqModel")]
    pub groq_model: String,
    #[serde(rename = "polzaModel")]
    pub polza_model: String,
    #[serde(rename = "polzaProvider")]
    pub polza_provider: String,
    /// "universal-3-5-pro" (no Russian) or "universal-2"
    #[serde(rename = "assemblyaiModel")]
    pub assemblyai_model: String,
    /// Language of the speech, e.g. "ru"; empty detects it
    #[serde(rename = "recognitionLanguage")]
    pub recognition_language: String,
    /// A failed cloud transcription is retried with a downloaded local model
    #[serde(rename = "fallbackLocal")]
    pub fallback_local: bool,
    /// Local engine: the model used for dictation (an id from local::catalog)
    #[serde(rename = "localModel")]
    pub local_model: String,
    /// Local engine: "vulkan" | "cpu", or empty for the one recommended
    /// for this computer
    #[serde(rename = "localBackend")]
    pub local_backend: String,
    /// Local engine: when an idle model leaves memory:
    /// "immediate" | "30s" | "5m" | "10m" | "never"
    #[serde(rename = "localUnload")]
    pub local_unload: String,
    /// TinyASR: auto-detect language across packs/languages using tinylid
    #[serde(rename = "tinyAutoDetect", default = "default_true")]
    pub tiny_auto_detect: bool,
    /// TinyASR: type recognized text into the focused field in real time
    #[serde(rename = "tinyRealtime")]
    pub tiny_realtime: bool,
    #[serde(rename = "recordingMode")]
    pub recording_mode: RecordingMode,
    pub hotkey: String,
    /// Opens the quick ask window empty and closes it: keys, two or three
    /// modifiers alone (e.g. "Ctrl+Alt") or a mouse button
    #[serde(rename = "askHotkey")]
    pub ask_hotkey: String,
    /// Records a Select&Edit instruction about the selected text: keys or
    /// a mouse button
    #[serde(rename = "selectEditHotkey")]
    pub select_edit_hotkey: String,
    /// Records a dictation that goes through post-processing (Hotkey mode):
    /// keys, a modifier alone or a mouse button
    #[serde(rename = "postProcessHotkey")]
    pub post_process_hotkey: String,
    /// Select&Edit: rewrites the selected text the way a spoken instruction
    /// asks
    #[serde(rename = "selectEdit")]
    pub select_edit: SelectEdit,
    /// Adds a space after the pasted text, so the next dictation doesn't stick to it
    #[serde(rename = "appendSpace")]
    pub append_space: bool,
    /// Recording indicator that slides in at the edge of the screen while dictating
    #[serde(rename = "showIndicator")]
    pub show_indicator: bool,
    /// Short cues when a recording starts, ends and is thrown away
    #[serde(rename = "sounds")]
    pub sounds: bool,
    /// Ignore the hotkeys while a window covers a whole screen
    #[serde(rename = "ignoreFullscreen")]
    pub ignore_fullscreen: bool,
    /// Interface language: "en", "ru", or empty to follow the system
    pub language: String,
    /// Runs what is dictated into Quick Ask and Select&Edit through the
    /// Post-processing style first (never translated)
    #[serde(rename = "postProcessAssistants")]
    pub post_process_assistants: bool,
    /// How many of the latest dictations History keeps: 5, 10 or 20, or 0
    /// (Off): new dictations aren't kept, uploaded files and the ones
    /// already there stay
    #[serde(rename = "historyLimit")]
    pub history_limit: usize,
    #[serde(rename = "postProcess")]
    pub post_process: PostProcess,
    #[serde(rename = "quickAsk")]
    pub quick_ask: QuickAsk,
    /// Looks for a newer release on GitHub
    #[serde(rename = "checkUpdates")]
    pub check_updates: bool,
    /// The first-run setup was finished or skipped. A config file from before
    /// the setup existed counts as set up.
    #[serde(rename = "setupDone", default = "default_true")]
    pub setup_done: bool,
    /// Shows the Developer section and turns on log collection
    #[serde(rename = "developerMode")]
    pub developer_mode: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            microphone: "default".to_string(),
            engine: Engine::default(),
            api_keys: ApiKeys::default(),
            groq_model: "whisper-large-v3-turbo".to_string(),
            polza_model: "openai/whisper-large-v3".to_string(),
            polza_provider: String::new(),
            assemblyai_model: "universal-3-5-pro".to_string(),
            recognition_language: String::new(),
            fallback_local: true,
            local_model: crate::local::catalog::DEFAULT_MODEL.to_string(),
            local_backend: String::new(),
            local_unload: "5m".to_string(),
            tiny_auto_detect: true,
            tiny_realtime: false,
            recording_mode: RecordingMode::default(),
            hotkey: "Ctrl+Shift+Space".to_string(),
            ask_hotkey: "Ctrl+Alt".to_string(),
            select_edit_hotkey: "Ctrl+Shift+E".to_string(),
            post_process_hotkey: "Ctrl+Alt+P".to_string(),
            append_space: false,
            show_indicator: true,
            sounds: true,
            ignore_fullscreen: false,
            language: String::new(),
            post_process_assistants: false,
            history_limit: 20,
            post_process: PostProcess::default(),
            quick_ask: QuickAsk::default(),
            select_edit: SelectEdit::default(),
            check_updates: true,
            setup_done: false,
            developer_mode: false,
        }
    }
}

fn key_state(key: &str) -> &'static str {
    if key.trim().is_empty() {
        "not set"
    } else {
        "set"
    }
}

fn or_auto(value: &str) -> &str {
    if value.is_empty() {
        "auto"
    } else {
        value
    }
}

impl Settings {
    /// config.json in `dir`.
    pub fn file_in(dir: &Path) -> PathBuf {
        dir.join("config.json")
    }

    /// The settings saved in `dir`; the defaults when there is no file yet
    /// or it can't be read.
    pub fn load(dir: &Path) -> Self {
        fs::read_to_string(Self::file_in(dir)).map_or_else(|_| Self::default(), |json| Self::from_json(&json))
    }

    /// Reads config.json, moving the keys of an older one into `apiKeys`,
    /// its quick chat into quick ask and its NoThink into Reasoning. A file
    /// that isn't JSON gives the defaults.
    pub fn from_json(contents: &str) -> Self {
        match serde_json::from_str::<Value>(contents) {
            Ok(mut config) => {
                migrate_keys(&mut config);
                migrate_quick_chat(&mut config);
                migrate_local_model(&mut config);
                migrate_quick_ask_reasoning(&mut config);
                serde_json::from_value(config).unwrap_or_default()
            }
            Err(_) => Self::default(),
        }
    }

    /// The recognition language as an API expects it: `None` detects it.
    pub fn language_hint(&self) -> Option<&str> {
        let code = self.recognition_language.trim();
        (!code.is_empty()).then_some(code)
    }

    /// How many entries History keeps: one of its choices.
    pub fn history_limit(&self) -> usize {
        crate::history::normalize_limit(self.history_limit)
    }

    /// Writes config.json into `dir`, making the folder first if needed.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| format!("Settings can't be written as JSON: {}", e))?;
        let file = Self::file_in(dir);
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&file, json))
            .map_err(|e| format!("Failed to write {}: {}", file.display(), e))
    }

    /// One-line description for logs. API keys are never included,
    /// only whether they are set.
    pub fn summary(&self) -> String {
        format!(
            "engine={}, mode={}, hotkey={}, askHotkey={}, selectEditHotkey={}, postProcessHotkey={}, appendSpace={}, mic='{}', recognitionLanguage={}, fallbackLocal={}, apiKeys={}, groqModel={}, polzaModel={}, polzaProvider={}, assemblyaiModel={}, localModel={}, localBackend={}, localUnload={}, tinyAutoDetect={}, tinyRealtime={}, showIndicator={}, sounds={}, ignoreFullscreen={}, language={}, assistantsPostProcess={}, historyLimit={}, postProcess={}, quickAsk={}, selectEdit={}, checkUpdates={}, developerMode={}",
            self.engine,
            self.recording_mode,
            self.hotkey,
            self.ask_hotkey,
            self.select_edit_hotkey,
            self.post_process_hotkey,
            self.append_space,
            self.microphone,
            or_auto(&self.recognition_language),
            self.fallback_local,
            self.keys_summary(),
            self.groq_model,
            self.polza_model,
            or_auto(&self.polza_provider),
            self.assemblyai_model,
            self.local_model,
            or_auto(&self.local_backend),
            self.local_unload,
            self.tiny_auto_detect,
            self.tiny_realtime,
            self.show_indicator,
            self.sounds,
            self.ignore_fullscreen,
            if self.language.is_empty() { "system" } else { self.language.as_str() },
            self.post_process_assistants,
            self.history_limit(),
            self.post_process_summary(),
            self.quick_ask_summary(),
            self.select_edit_summary(),
            self.check_updates,
            self.developer_mode
        )
    }

    /// The services that have a key, e.g. "groq+gemini"
    fn keys_summary(&self) -> String {
        let set: Vec<&str> = self
            .api_keys
            .all()
            .iter()
            .filter(|(_, key)| !key.trim().is_empty())
            .map(|(name, _)| *name)
            .collect();
        if set.is_empty() {
            "none".to_string()
        } else {
            set.join("+")
        }
    }

    fn post_process_summary(&self) -> String {
        let pp = &self.post_process;
        let model = pp.provider_settings(pp.provider).model.as_str();
        format!(
            "{} (provider {}, model {}, preset {}, translate {}, nothink {}/{}, key {})",
            if !pp.enabled {
                "off"
            } else if pp.work_on_hotkey {
                "hotkey"
            } else {
                "always"
            },
            pp.provider,
            if model.is_empty() { "none" } else { model },
            pp.preset,
            if pp.translate { format!("to {}", pp.translate_to) } else { "off".to_string() },
            if pp.no_think { "on" } else { "off" },
            pp.no_think_mode,
            key_state(self.api_keys.model(pp.provider))
        )
    }

    fn quick_ask_summary(&self) -> String {
        let qa = &self.quick_ask;
        let model = qa.provider_settings(qa.provider).model.as_str();
        format!(
            "{} (provider {}, model {}, key {}, web search {}, save chat {}, reasoning {}/{}, Exa key {})",
            if qa.enabled { "on" } else { "off" },
            qa.provider,
            if model.is_empty() { "none" } else { model },
            key_state(self.api_keys.model(qa.provider)),
            if qa.web_search { "on" } else { "off" },
            if qa.save_chat { "on" } else { "off" },
            if qa.reasoning { "on" } else { "off" },
            qa.reasoning_mode,
            key_state(self.api_keys.exa())
        )
    }

    fn select_edit_summary(&self) -> String {
        let se = &self.select_edit;
        let model = se.provider_settings(se.provider).model.as_str();
        format!(
            "{} (provider {}, model {}, key {}, nothink {}/{})",
            if se.enabled { "on" } else { "off" },
            se.provider,
            if model.is_empty() { "none" } else { model },
            key_state(self.api_keys.model(se.provider)),
            if se.no_think { "on" } else { "off" },
            se.no_think_mode,
        )
    }

    /// Human-readable list of what differs from `old`, with API keys masked.
    pub fn describe_changes(&self, old: &Settings) -> Vec<String> {
        let mut changes = Vec::new();
        let mut changed = |name: &str, before: &dyn std::fmt::Display, after: &dyn std::fmt::Display| {
            let (before, after) = (before.to_string(), after.to_string());
            if before != after {
                changes.push(format!("{}: '{}' → '{}'", name, before, after));
            }
        };

        changed("engine", &old.engine, &self.engine);
        changed("microphone", &old.microphone, &self.microphone);
        changed("recordingMode", &old.recording_mode, &self.recording_mode);
        changed("hotkey", &old.hotkey, &self.hotkey);
        changed("askHotkey", &old.ask_hotkey, &self.ask_hotkey);
        changed("selectEditHotkey", &old.select_edit_hotkey, &self.select_edit_hotkey);
        changed("postProcessHotkey", &old.post_process_hotkey, &self.post_process_hotkey);
        changed("recognitionLanguage", &old.recognition_language, &self.recognition_language);
        changed("fallbackLocal", &old.fallback_local, &self.fallback_local);
        changed("groqModel", &old.groq_model, &self.groq_model);
        changed("polzaModel", &old.polza_model, &self.polza_model);
        changed("polzaProvider", &old.polza_provider, &self.polza_provider);
        changed("assemblyaiModel", &old.assemblyai_model, &self.assemblyai_model);
        changed("localModel", &old.local_model, &self.local_model);
        changed("localBackend", &old.local_backend, &self.local_backend);
        changed("localUnload", &old.local_unload, &self.local_unload);
        changed("tinyAutoDetect", &old.tiny_auto_detect, &self.tiny_auto_detect);
        changed("tinyRealtime", &old.tiny_realtime, &self.tiny_realtime);
        changed("language", &old.language, &self.language);
        changed("postProcessAssistants", &old.post_process_assistants, &self.post_process_assistants);
        changed("historyLimit", &old.history_limit(), &self.history_limit());
        changed("appendSpace", &old.append_space, &self.append_space);
        changed("showIndicator", &old.show_indicator, &self.show_indicator);
        changed("sounds", &old.sounds, &self.sounds);
        changed("ignoreFullscreen", &old.ignore_fullscreen, &self.ignore_fullscreen);
        changed("checkUpdates", &old.check_updates, &self.check_updates);
        changed("setupDone", &old.setup_done, &self.setup_done);
        changed("developerMode", &old.developer_mode, &self.developer_mode);

        let pp_old = &old.post_process;
        let pp_new = &self.post_process;
        changed("postProcess.enabled", &pp_old.enabled, &pp_new.enabled);
        changed("postProcess.workOnHotkey", &pp_old.work_on_hotkey, &pp_new.work_on_hotkey);
        changed("postProcess.provider", &pp_old.provider, &pp_new.provider);
        changed("postProcess.preset", &pp_old.preset, &pp_new.preset);
        changed("postProcess.translate", &pp_old.translate, &pp_new.translate);
        changed("postProcess.translateTo", &pp_old.translate_to, &pp_new.translate_to);
        changed("postProcess.noThink", &pp_old.no_think, &pp_new.no_think);
        changed("postProcess.noThinkMode", &pp_old.no_think_mode, &pp_new.no_think_mode);
        for ((provider, before), (_, after)) in pp_old.providers().zip(pp_new.providers()) {
            changed(&format!("postProcess.{}.model", provider), &before.model, &after.model);
            changed(
                &format!("postProcess.{}.providerId", provider),
                &before.provider_id,
                &after.provider_id,
            );
        }

        let qa_old = &old.quick_ask;
        let qa_new = &self.quick_ask;
        changed("quickAsk.enabled", &qa_old.enabled, &qa_new.enabled);
        changed("quickAsk.saveChat", &qa_old.save_chat, &qa_new.save_chat);
        changed("quickAsk.provider", &qa_old.provider, &qa_new.provider);
        changed("quickAsk.webSearch", &qa_old.web_search, &qa_new.web_search);
        changed("quickAsk.reasoning", &qa_old.reasoning, &qa_new.reasoning);
        changed("quickAsk.reasoningMode", &qa_old.reasoning_mode, &qa_new.reasoning_mode);
        changed("quickAsk.reasoningCustom", &qa_old.reasoning_custom, &qa_new.reasoning_custom);
        for ((provider, before), (_, after)) in qa_old.providers().zip(qa_new.providers()) {
            changed(&format!("quickAsk.{}.model", provider), &before.model, &after.model);
            changed(
                &format!("quickAsk.{}.providerId", provider),
                &before.provider_id,
                &after.provider_id,
            );
        }

        let se_old = &old.select_edit;
        let se_new = &self.select_edit;
        changed("selectEdit.enabled", &se_old.enabled, &se_new.enabled);
        changed("selectEdit.provider", &se_old.provider, &se_new.provider);
        changed("selectEdit.noThink", &se_old.no_think, &se_new.no_think);
        changed("selectEdit.noThinkMode", &se_old.no_think_mode, &se_new.no_think_mode);
        for ((provider, before), (_, after)) in se_old.providers().zip(se_new.providers()) {
            changed(&format!("selectEdit.{}.model", provider), &before.model, &after.model);
            changed(
                &format!("selectEdit.{}.providerId", provider),
                &before.provider_id,
                &after.provider_id,
            );
        }

        for ((name, before), (_, after)) in old.api_keys.all().into_iter().zip(self.api_keys.all()) {
            if before != after {
                changes.push(format!("apiKeys.{} updated ({})", name, key_state(after)));
            }
        }

        if pp_old.custom_prompt != pp_new.custom_prompt {
            changes.push(format!(
                "postProcess.customPrompt updated ({} characters)",
                pp_new.custom_prompt.chars().count()
            ));
        }

        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for one test under the system's temp folder,
    /// empty at the start and removed at the end.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("typr-{}-{}", test, std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Scratch(dir)
        }

        /// The folder with a config.json holding `json`.
        fn with_config(test: &str, json: &str) -> Self {
            let scratch = Self::new(test);
            fs::create_dir_all(&scratch.0).unwrap();
            fs::write(Settings::file_in(&scratch.0), json).unwrap();
            scratch
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_defaults_of_a_new_config() {
        let settings = Settings::default();
        assert_eq!(
            (
                settings.microphone.as_str(),
                settings.hotkey.as_str(),
                settings.ask_hotkey.as_str(),
                settings.select_edit_hotkey.as_str(),
                settings.post_process_hotkey.as_str(),
            ),
            ("default", "Ctrl+Shift+Space", "Ctrl+Alt", "Ctrl+Shift+E", "Ctrl+Alt+P")
        );
        assert!(!settings.select_edit.enabled);
        assert_eq!(settings.select_edit.provider, PostProvider::Gemini);
        assert_eq!(settings.engine, Engine::Groq);
        assert_eq!(settings.api_keys, ApiKeys::default());
        assert_eq!(settings.groq_model, "whisper-large-v3-turbo");
        assert!(!settings.append_space);
        assert!(!settings.post_process.enabled);
        assert!(!settings.post_process.work_on_hotkey);
        assert!(!settings.post_process.automatic());
        assert_eq!(settings.post_process.provider, PostProvider::Gemini);
        assert_eq!(settings.post_process.preset, Preset::Base);
        assert_eq!(settings.polza_model, "openai/whisper-large-v3");
        assert_eq!(settings.assemblyai_model, "universal-3-5-pro");
        assert_eq!(settings.recognition_language, "");
        assert!(settings.fallback_local);
        assert_eq!(settings.local_model, "parakeet-ultra");
        assert_eq!(settings.local_backend, "");
        assert_eq!(settings.local_unload, "5m");
        assert!(settings.tiny_auto_detect);
        assert!(!settings.tiny_realtime);
        assert_eq!(settings.language, "");
        assert!(!settings.post_process_assistants);
        assert_eq!(settings.history_limit, 20);
        assert_eq!(settings.recording_mode, RecordingMode::PushToTalk);
        assert!(!settings.post_process.translate);
        assert_eq!(settings.post_process.translate_to, TranslationLanguage::English);
        assert!(settings.show_indicator);
        assert!(settings.sounds);
        assert!(!settings.ignore_fullscreen);
        assert!(settings.check_updates);
        assert!(!settings.setup_done);
        assert!(!settings.developer_mode);
    }

    #[test]
    fn test_missing_fields_get_defaults() {
        let settings: Settings = serde_json::from_str(r#"{"engine":"local"}"#).unwrap();
        assert_eq!(settings.engine, Engine::Local);
        assert_eq!(settings.microphone, Settings::default().microphone);
        assert_eq!(settings.local_model, "parakeet-ultra");
        assert_eq!(settings.local_unload, "5m");
        assert_eq!(settings.post_process, PostProcess::default());
        assert_eq!(settings.quick_ask, QuickAsk::default());
        assert_eq!(settings.select_edit, SelectEdit::default());
        assert_eq!(settings.select_edit_hotkey, "Ctrl+Shift+E");
        assert_eq!(settings.post_process_hotkey, "Ctrl+Alt+P");
        assert!(!settings.post_process.work_on_hotkey);
        assert!(!settings.post_process_assistants);
        assert!(settings.show_indicator);
        assert!(settings.sounds);
        assert!(!settings.ignore_fullscreen);
        assert!(settings.fallback_local);
        assert!(settings.check_updates);
        assert!(!settings.developer_mode);
    }

    #[test]
    fn test_a_removed_setting_is_ignored() {
        // "Keep WebView2 in the background" went with the WebView quick ask
        // window (3.3.0)
        let settings = Settings::from_json(r#"{"keepAskWindow":true,"developerMode":true}"#);
        assert!(settings.developer_mode);
    }

    #[test]
    fn test_a_config_from_before_the_setup_counts_as_set_up() {
        let settings: Settings = serde_json::from_str(r#"{"microphone":"default"}"#).unwrap();
        assert!(settings.setup_done);
    }

    #[test]
    fn test_ids_round_trip_and_unknown_ids_get_the_default() {
        for &engine in Engine::ALL {
            assert_eq!(Engine::parse(engine.id()), Some(engine));
        }
        assert_eq!(Engine::from("whatever".to_string()), Engine::Groq);
        for &provider in PostProvider::ALL {
            assert_eq!(PostProvider::parse(provider.id()), Some(provider));
        }
        for id in ["chill", "proper", "official"] {
            assert_eq!(Preset::parse(id), None);
            assert_eq!(Preset::from(id.to_string()), Preset::Base);
        }
        assert_eq!(RecordingMode::from("toggle".to_string()), RecordingMode::Toggle);
        for &language in TranslationLanguage::ALL {
            assert_eq!(TranslationLanguage::parse(language.id()), Some(language));
        }
        assert_eq!(TranslationLanguage::from("xx".to_string()), TranslationLanguage::English);
        for &mode in NoThinkMode::ALL {
            assert_eq!(NoThinkMode::parse(mode.id()), Some(mode));
        }
        assert_eq!(NoThinkMode::from("whatever".to_string()), NoThinkMode::None);

        let settings: Settings = serde_json::from_str(
            r#"{"engine":"nonsense","indicatorPosition":"top-right","postProcess":{"provider":"mistral"}}"#,
        )
        .unwrap();
        assert_eq!(settings.engine, Engine::Groq);
        assert_eq!(settings.post_process.provider, PostProvider::Mistral);

        let json = serde_json::to_string(&Settings::default()).unwrap();
        assert!(json.contains(r#""engine":"groq""#));
        assert!(json.contains(r#""recordingMode":"push-to-talk""#));
        assert!(!json.contains("indicatorPosition"));
        assert!(json.contains(r#""translate":false,"translateTo":"en""#));
    }

    #[test]
    fn test_the_openai_compatible_engine_is_gone() {
        let settings = Settings::from_json(
            r#"{"engine":"openai","openaiEndpoint":"http://localhost:8080/v1","openaiModel":"large-v3","apiKeys":{"openai":"sk-local","groq":"gsk"}}"#,
        );
        assert_eq!(settings.engine, Engine::Groq);
        assert_eq!(settings.api_keys.groq, "gsk");
        let saved = serde_json::to_string(&settings).unwrap();
        for old_field in ["openaiEndpoint", "openaiModel", "sk-local"] {
            assert!(!saved.contains(old_field), "{} is still saved", old_field);
        }
        assert_eq!(Engine::ALL, &[Engine::Local, Engine::Groq, Engine::AssemblyAi, Engine::Polza]);
    }

    #[test]
    fn test_openrouter_is_gone() {
        // Mistral took its place
        let settings = Settings::from_json(
            r#"{"apiKeys":{"openrouter":"sk-or-key","gemini":"AIza"},"postProcess":{"provider":"openrouter","openrouter":{"model":"m"}},"quickAsk":{"enabled":true,"provider":"openrouter","openrouter":{"apiKey":"sk-or-old"}}}"#,
        );
        assert_eq!(settings.post_process.provider, PostProvider::Gemini);
        assert_eq!(settings.quick_ask.provider, PostProvider::Gemini);
        assert!(settings.quick_ask.enabled);
        assert_eq!(settings.api_keys.gemini, "AIza");
        let saved = serde_json::to_string(&settings).unwrap();
        for old in ["openrouter", "sk-or-key", "sk-or-old"] {
            assert!(!saved.contains(old), "{} is still saved", old);
        }
        assert_eq!(
            PostProvider::ALL,
            &[PostProvider::Gemini, PostProvider::Mistral, PostProvider::Groq, PostProvider::Polza]
        );
    }

    #[test]
    fn test_translation_reads_from_the_file_and_is_logged() {
        let settings: Settings =
            serde_json::from_str(r#"{"postProcess":{"translate":true,"translateTo":"es"}}"#).unwrap();
        assert!(settings.post_process.translate);
        assert_eq!(settings.post_process.translate_to, TranslationLanguage::Spanish);
        assert!(!settings.post_process.enabled);
        assert!(settings.post_process.uses_model());
        assert!(!Settings::default().post_process.uses_model());

        let changes = settings.describe_changes(&Settings::default()).join("; ");
        assert!(changes.contains("postProcess.translate: 'false' → 'true'"));
        assert!(changes.contains("postProcess.translateTo: 'en' → 'es'"));
        assert!(settings.summary().contains("translate to es"));
    }

    #[test]
    fn test_post_processing_work_on_hotkey() {
        // An older config with `enabled` only means Always on
        let settings: Settings = serde_json::from_str(r#"{"postProcess":{"enabled":true}}"#).unwrap();
        assert!(settings.post_process.enabled);
        assert!(!settings.post_process.work_on_hotkey);
        assert!(settings.post_process.automatic());

        let settings =
            Settings::from_json(r#"{"postProcess":{"enabled":true,"workOnHotkey":true}}"#);
        assert!(settings.post_process.enabled);
        assert!(settings.post_process.work_on_hotkey);
        assert!(!settings.post_process.automatic());
        assert!(settings.post_process.uses_model());

        let changes = settings.describe_changes(&Settings::default()).join("; ");
        assert!(changes.contains("postProcess.enabled: 'false' → 'true'"));
        assert!(changes.contains("postProcess.workOnHotkey: 'false' → 'true'"));
        assert!(settings.summary().contains("postProcess=hotkey"));
    }

    #[test]
    fn test_logs_never_contain_api_keys() {
        let old = Settings::default();
        let mut new = Settings::default();
        new.api_keys.groq = "gsk_secret".to_string();
        new.api_keys.assemblyai = "aai_secret".to_string();
        new.api_keys.gemini = "AIza_secret".to_string();
        new.post_process.enabled = true;
        new.engine = Engine::Polza;

        let summary = new.summary();
        let changes = new.describe_changes(&old).join("; ");
        for secret in ["gsk_secret", "aai_secret", "AIza_secret"] {
            assert!(!summary.contains(secret));
            assert!(!changes.contains(secret));
        }
        assert!(changes.contains("apiKeys.assemblyai updated (set)"));
        assert!(changes.contains("apiKeys.groq updated (set)"));
        assert!(changes.contains("apiKeys.gemini updated (set)"));
        assert!(summary.contains("apiKeys=groq+assemblyai+gemini"));
        assert!(changes.contains("postProcess.enabled: 'false' → 'true'"));
        assert!(changes.contains("engine: 'groq' → 'polza'"));
    }

    #[test]
    fn test_parakeet_v3_reads_as_parakeet_ultra() {
        let scratch = Scratch::with_config("parakeet-v3", r#"{"localModel":"parakeet-tdt-0.6b-v3"}"#);
        assert_eq!(Settings::load(&scratch.0).local_model, "parakeet-ultra");
    }

    #[test]
    fn test_removed_presets_read_as_base() {
        for id in ["chill", "proper", "official"] {
            let scratch = Scratch::with_config(
                &format!("preset-{id}"),
                &format!(r#"{{"microphone":"default","postProcess":{{"preset":"{id}"}}}}"#),
            );
            assert_eq!(Settings::load(&scratch.0).post_process.preset, Preset::Base);
        }
    }

    #[test]
    fn test_empty_provider_id_is_not_saved() {
        let json = serde_json::to_string(&Settings::default()).unwrap();
        assert!(!json.contains("providerId"));
    }

    #[test]
    fn test_one_key_per_service() {
        let keys = ApiKeys {
            groq: " gsk_key ".to_string(),
            gemini: "AIza_key".to_string(),
            mistral: "mistral_key".to_string(),
            ..Default::default()
        };
        assert_eq!(keys.engine(Engine::Groq), "gsk_key");
        assert_eq!(keys.model(PostProvider::Groq), "gsk_key");
        assert_eq!(keys.model(PostProvider::Gemini), "AIza_key");
        assert_eq!(keys.model(PostProvider::Mistral), "mistral_key");
        assert_eq!(keys.model(PostProvider::Polza), "");
        assert_eq!(keys.engine(Engine::Local), "");
    }

    #[test]
    fn test_old_keys_move_to_api_keys() {
        let old = r#"{
            "engine": "groq",
            "groqApiKey": "gsk_engine",
            "postProcess": {"provider": "gemini", "gemini": {"apiKey": "AIza_post", "model": "gemini-2.5-flash"}, "groq": {"apiKey": "gsk_post"}},
            "quickAsk": {"enabled": true, "mistral": {"model": "m"}, "polza": {"apiKey": "pk_ask", "model": "p"}, "exaApiKey": "exa_key"}
        }"#;
        let settings = Settings::from_json(old);
        assert_eq!(settings.api_keys.groq, "gsk_engine");
        assert_eq!(settings.api_keys.gemini, "AIza_post");
        assert_eq!(settings.api_keys.polza, "pk_ask");
        assert_eq!(settings.api_keys.exa, "exa_key");
        assert_eq!(settings.api_keys.assemblyai, "");
        // The models stay where they were
        assert_eq!(settings.post_process.gemini.model, "gemini-2.5-flash");
        assert_eq!(settings.quick_ask.polza.model, "p");
        assert_eq!(settings.quick_ask.mistral.model, "m");
        assert!(settings.quick_ask.enabled);

        let saved = serde_json::to_string(&settings).unwrap();
        for old_field in [r#""groqApiKey""#, r#""apiKey""#, r#""exaApiKey""#] {
            assert!(!saved.contains(old_field), "{} is still saved", old_field);
        }
        assert_eq!(Settings::from_json(&saved), settings);
    }

    #[test]
    fn test_a_key_in_api_keys_wins_over_an_old_one() {
        let settings = Settings::from_json(r#"{"apiKeys": {"groq": "gsk_new"}, "groqApiKey": "gsk_old"}"#);
        assert_eq!(settings.api_keys.groq, "gsk_new");
    }

    #[test]
    fn test_quick_ask_is_off_by_default_and_reads_from_the_file() {
        let defaults = QuickAsk::default();
        assert!(!defaults.enabled);
        assert!(!defaults.save_chat);
        assert_eq!(defaults.provider, PostProvider::Gemini);

        let settings: Settings = serde_json::from_str(
            r#"{"quickAsk":{"enabled":true,"saveChat":true,"provider":"groq","groq":{"model":"m"}}}"#,
        )
        .unwrap();
        assert!(settings.quick_ask.enabled);
        assert!(settings.quick_ask.save_chat);
        assert_eq!(settings.quick_ask.provider, PostProvider::Groq);
        assert_eq!(settings.quick_ask.groq.model, "m");
        assert!(serde_json::to_string(&settings).unwrap().contains(r#""quickAsk":{"enabled":true"#));
    }

    #[test]
    fn test_select_edit_is_off_by_default_and_reads_from_the_file() {
        let defaults = SelectEdit::default();
        assert!(!defaults.enabled);
        assert_eq!(defaults.provider, PostProvider::Gemini);

        let settings: Settings = serde_json::from_str(
            r#"{"selectEdit":{"enabled":true,"provider":"groq","groq":{"model":"m"},"noThink":true,"noThinkMode":"low"}}"#,
        )
        .unwrap();
        assert!(settings.select_edit.enabled);
        assert_eq!(settings.select_edit.provider, PostProvider::Groq);
        assert_eq!(settings.select_edit.groq.model, "m");
        assert!(settings.select_edit.no_think);
        assert_eq!(settings.select_edit.no_think_mode, NoThinkMode::Low);
        assert!(serde_json::to_string(&settings).unwrap().contains(r#""selectEdit":{"enabled":true"#));
    }

    #[test]
    fn test_select_edit_changes_are_logged_without_keys() {
        let old = Settings::default();
        let mut new = Settings::default();
        new.select_edit.enabled = true;
        new.select_edit.provider = PostProvider::Mistral;
        new.select_edit.mistral.model = "mistral-small-latest".to_string();
        new.select_edit_hotkey = "Ctrl+Shift+KeyQ".to_string();
        new.api_keys.mistral = "mistral_secret".to_string();

        let changes = new.describe_changes(&old).join("; ");
        assert!(changes.contains("selectEdit.enabled: 'false' → 'true'"));
        assert!(changes.contains("selectEdit.provider: 'gemini' → 'mistral'"));
        assert!(changes.contains("selectEdit.mistral.model: '' → 'mistral-small-latest'"));
        assert!(changes.contains("selectEditHotkey: 'Ctrl+Shift+E' → 'Ctrl+Shift+KeyQ'"));
        assert!(changes.contains("apiKeys.mistral updated (set)"));
        let summary = new.summary();
        assert!(summary.contains("selectEdit=on (provider mistral, model mistral-small-latest, key set, nothink off/none)"));
        assert!(!changes.contains("mistral_secret"));
        assert!(!summary.contains("mistral_secret"));
    }

    #[test]
    fn test_quick_chat_becomes_quick_ask() {
        let settings = Settings::from_json(r#"{"chatHotkey":"MouseBack","quickAsk":{"enabled":false,"chat":true}}"#);
        assert_eq!(settings.ask_hotkey, "MouseBack");
        assert!(settings.quick_ask.enabled);
        let saved = serde_json::to_string(&settings).unwrap();
        assert!(!saved.contains("chat"));

        // A chat that was off leaves quick ask as it was
        let settings = Settings::from_json(r#"{"quickAsk":{"enabled":false,"chat":false}}"#);
        assert!(!settings.quick_ask.enabled);
        assert_eq!(settings.ask_hotkey, "Ctrl+Alt");
        // A quick ask hotkey already set stays
        let settings = Settings::from_json(r#"{"askHotkey":"Ctrl+Shift","chatHotkey":"MouseBack"}"#);
        assert_eq!(settings.ask_hotkey, "Ctrl+Shift");
    }

    #[test]
    fn test_no_think_becomes_reasoning() {
        let settings = Settings::from_json(r#"{"quickAsk":{"noThink":true,"noThinkMode":"low"}}"#);
        assert!(settings.quick_ask.reasoning);
        assert_eq!(settings.quick_ask.reasoning_mode, ReasoningMode::Low);
        // Post-processing and Select&Edit keep their NoThink, quick ask doesn't
        let saved = serde_json::to_string(&settings).unwrap();
        assert!(saved.contains("\"reasoning\":true"));
        assert!(!saved.contains("\"noThink\":true"));

        // The explicit disable flag counts as "none"
        let settings = Settings::from_json(r#"{"quickAsk":{"noThinkMode":"disabled"}}"#);
        assert_eq!(settings.quick_ask.reasoning_mode, ReasoningMode::None);
        // A mode already saved under the new name stays
        let settings = Settings::from_json(r#"{"quickAsk":{"noThinkMode":"low","reasoningMode":"high"}}"#);
        assert_eq!(settings.quick_ask.reasoning_mode, ReasoningMode::High);
    }

    #[test]
    fn test_quick_ask_changes_are_logged_without_keys() {
        let old = Settings::default();
        let mut new = Settings::default();
        new.quick_ask.enabled = true;
        new.quick_ask.provider = PostProvider::Polza;
        new.ask_hotkey = "Ctrl+Shift".to_string();
        new.quick_ask.polza.model = "openai/gpt-5-mini".to_string();
        new.api_keys.polza = "pk_secret".to_string();
        new.quick_ask.web_search = true;
        new.quick_ask.save_chat = true;
        new.api_keys.exa = "exa_secret".to_string();
        new.quick_ask.reasoning = true;
        new.quick_ask.reasoning_mode = ReasoningMode::Custom;
        new.quick_ask.reasoning_custom = "xhigh".to_string();

        let changes = new.describe_changes(&old).join("; ");
        assert!(changes.contains("quickAsk.enabled: 'false' → 'true'"));
        assert!(changes.contains("quickAsk.provider: 'gemini' → 'polza'"));
        assert!(changes.contains("quickAsk.polza.model: '' → 'openai/gpt-5-mini'"));
        assert!(changes.contains("askHotkey: 'Ctrl+Alt' → 'Ctrl+Shift'"));
        assert!(changes.contains("apiKeys.polza updated (set)"));
        assert!(changes.contains("quickAsk.webSearch: 'false' → 'true'"));
        assert!(changes.contains("quickAsk.saveChat: 'false' → 'true'"));
        assert!(changes.contains("apiKeys.exa updated (set)"));
        assert!(changes.contains("quickAsk.reasoning: 'false' → 'true'"));
        assert!(changes.contains("quickAsk.reasoningMode: 'none' → 'custom'"));
        assert!(changes.contains("quickAsk.reasoningCustom: '' → 'xhigh'"));
        let summary = new.summary();
        assert!(summary.contains(
            "quickAsk=on (provider polza, model openai/gpt-5-mini, key set, web search on, save chat on, reasoning on/custom, Exa key set)"
        ));
        for secret in ["pk_secret", "exa_secret"] {
            assert!(!changes.contains(secret));
            assert!(!summary.contains(secret));
        }
    }

    #[test]
    fn test_post_process_nothink_is_logged() {
        let old = Settings::default();
        let mut new = Settings::default();
        new.post_process.no_think = true;
        new.post_process.no_think_mode = NoThinkMode::Low;

        let changes = new.describe_changes(&old).join("; ");
        assert!(changes.contains("postProcess.noThink: 'false' → 'true'"));
        assert!(changes.contains("postProcess.noThinkMode: 'none' → 'low'"));
        assert!(new.summary().contains("nothink on/low"));
    }

    #[test]
    fn test_the_history_limit_stays_in_its_range() {
        let settings = Settings::from_json(r#"{"historyLimit":10}"#);
        assert_eq!(settings.history_limit, 10);
        assert!(settings.summary().contains("historyLimit=10"));

        // A config from before History, or a value out of the choices
        assert_eq!(Settings::default().history_limit(), 20);
        assert_eq!(Settings { history_limit: 0, ..Default::default() }.history_limit(), 0);
        assert_eq!(Settings { history_limit: 2, ..Default::default() }.history_limit(), 5);
        assert_eq!(Settings { history_limit: 7, ..Default::default() }.history_limit(), 10);
        assert_eq!(Settings { history_limit: 30, ..Default::default() }.history_limit(), 20);

        let changes = Settings { history_limit: 10, ..Default::default() }
            .describe_changes(&Settings::default())
            .join("; ");
        assert!(changes.contains("historyLimit: '20' → '10'"));
    }

    #[test]
    fn test_language_hint() {
        let with = |code: &str| Settings { recognition_language: code.to_string(), ..Default::default() };
        assert_eq!(with("").language_hint(), None);
        assert_eq!(with(" ru ").language_hint(), Some("ru"));
    }

    #[test]
    fn test_local_changes_are_logged() {
        let old = Settings::default();
        let mut new = Settings::default();
        new.local_backend = "vulkan".to_string();
        new.local_unload = "never".to_string();
        let changes = new.describe_changes(&old).join("; ");
        assert!(changes.contains("localBackend: '' → 'vulkan'"));
        assert!(changes.contains("localUnload: '5m' → 'never'"));
        assert!(new.summary().contains("localBackend=vulkan"));
    }

    #[test]
    fn saved_settings_read_back_the_same() {
        let scratch = Scratch::new("round-trip");
        let mut settings = Settings {
            engine: Engine::AssemblyAi,
            assemblyai_model: "universal-2".to_string(),
            recognition_language: "en".to_string(),
            api_keys: ApiKeys { mistral: "mistral_key".to_string(), ..Default::default() },
            ..Default::default()
        };
        settings.quick_ask.provider = PostProvider::Mistral;
        settings.quick_ask.mistral.model = "mistral-small-latest".to_string();
        // The folder doesn't exist yet: saving makes it
        settings.save(&scratch.0).unwrap();
        assert_eq!(Settings::load(&scratch.0), settings);
    }

    #[test]
    fn no_file_or_a_broken_one_gives_the_defaults() {
        let missing = Settings::load(&Scratch::new("missing").0);
        assert_eq!(missing, Settings::default());
        assert!(!missing.setup_done);

        let broken = Scratch::with_config("broken", "{ this is not json");
        assert_eq!(Settings::load(&broken.0), Settings::default());
    }
}
