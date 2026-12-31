# AGENTS.md — Typr

Typr (v4.2.1) is a **native Windows desktop dictation app** written in **Rust** with a **Slint `=1.19.1` software-rendered UI** and native Win32 windows — there is **no Tauri, no Node.js/Vite/TypeScript, and no WebView**.

It records audio via a global hotkey, transcribes it locally with [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) (loaded dynamically via `libloading`) or embedded pure-Rust [TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) CPU language packs (38 selectable packs), or in the cloud with Groq, AssemblyAI or Polza.AI, optionally runs LLM post-processing (in **Off / Always / Hotkey** modes, with optional translation into 16 languages), and auto-pastes into the active window. With text selected, the dictation hotkey asks a language model about it instead (**Quick Ask**): the recording indicator unfolds into a small layered popup with streamed Markdown answers, optional Exa web search, Reasoning controls, and a typeable text field. A separate hotkey opens Quick Ask empty; while open, the dictation hotkey asks follow-ups (or dictates into the open text field). **Select&Edit** uses its own hotkey to rewrite the selected text in place from a standalone spoken instruction (no conversation history). Each service's API key is stored once in Settings → API keys. The UI is in English and Russian.

---

## Architecture

```text
typr/
├── .github/workflows/
│   └── build.yml               # CI (windows-latest): release build, WiX MSI + portable exe, artifact & tag release
├── assets/                     # README copies of logo.svg and slint-logo.png + EN/RU screenshots
├── README.md, README.ru.md     # Bilingual user docs (keep in step on feature/version changes)
├── LICENSE                     # MIT
├── Cargo.toml                  # v4.2.1, Slint =1.19.1 exact pins, vendored path dep `tinyasr`, dev opt-level overrides
├── Cargo.lock                  # Locked dependencies (--locked in CI)
├── vendor/
│   └── tinyasr/                # Vendored pure-Rust tinyasr crate (23 files, zero deps, Apache 2.0, edition 2024)
├── build.rs                    # Embeds Common Controls v6 manifest (MSVC), watches ui/, compiles ask.slint & main.slint
├── windows-app-manifest.xml    # Common Controls v6 manifest (required for TaskDialog APIs / tests)
├── wix/Typr.wxs                # WiX Toolset MSI installer definition (per-machine ProgramFiles64\Typr)
├── icons/                      # App icon set (icon.ico embedded by tray.rs & used by WiX)
├── sounds/                     # start.wav, stop.wav, cancel.wav (from hex, MIT), embedded via include_bytes!
├── tests/
│   └── local_recognition.rs    # --ignored integration test: real GPU/CPU transcription via worker child
├── ui/                         # All Slint markup and bundled UI assets (watched recursively by build.rs)
│   ├── main.slint              # Root MainWindow: embeds 6 TTFs, composes sidebar, 6 pages, overlays, window controls
│   ├── ask.slint               # AskWindow: dot-to-card morph, Markdown blocks, spring height, text field, inline Lucide Icons
│   ├── components/
│   │   ├── theme.slint         # Charcoal/orange Theme tokens, Wave, OutlinedBox, Card, PageHeader, GroupTitle, PrefRow, WidePrefRow
│   │   ├── i18n.slint          # Global Strings (194 in-out properties, English defaults)
│   │   ├── widgets.slint       # Shared structs & controls (TinyPackItem, ToggleSwitch, SegmentedControl, DropdownBox, StatusPill, ...)
│   │   ├── dropdown_popup.slint # Window-level floating popup (auto-flip, max 240 px, optional hint, check icon)
│   │   └── model_picker.slint  # Reusable ModelPickerCard (Polza sub-provider, refresh, search, list) & NoThinkCard
│   ├── pages/
│   │   ├── basics.slint        # Microphone, indicator, sounds, Save chat, fullscreen apps, update check/download
│   │   ├── engine.slint        # 4-way engine selector, Local sub-tabs (Universal / TinyASR), cloud settings, language, fallback
│   │   ├── postprocess.slint   # Off/Always/Hotkey mode, translation + 16-flag grid, model picker, style, NoThinkCard, appendSpace
│   │   ├── quick_ask.slint     # Enable + hotkey badge, model picker, 5-mode Reasoning + inline custom edit, web search, 3-step guide
│   │   ├── select_edit.slint   # Enable + hotkey badge, model picker, NoThinkCard, 3-step guide
│   │   └── history.slint       # Open folder, limit dropdown, upload, day-grouped cards, HistoryAudioRow, redo PP, delete
│   ├── overlays/
│   │   ├── settings.slint      # Centered modal (max 600×480): General (+ Slint attribution), API keys, Hotkeys (4 slots), Developer logs
│   │   └── setup.slint         # Full-window 4-step first-run wizard (Language, Engine, Configure, Done)
│   ├── icons/                  # 23 Lucide v1.48.0 SVGs (17 used in .slint, 6 unused) + LICENSE (ISC + Feather MIT)
│   ├── flags/                  # 16 Twemoji v16.0.1 flag SVGs + LICENSE (CC-BY 4.0)
│   ├── fonts/                  # 6 TTFs: Inter (Reg/Med/SemiBold), JetBrainsMono (Reg/Bold), SourceSerif4-Regular + OFL-*.txt
│   └── assets/                 # logo.svg, slint-logo.png (SHA-256 identical to root assets/)
└── src/
    ├── lib.rs                  # Declares the 37 modules of `typr_lib`
    ├── main.rs                 # Slim entry: worker/demo CLI dispatch, single-instance lock, startup sequence, park loop
    ├── app.rs                  # AppHandle/WeakAppHandle state, AppEvent pub-sub (12 variants), UpdateDownload, Tokio runtime (`typr-async`)
    ├── app_ops.rs              # Orchestration hub: tray, apply_settings, 4-slot hotkeys, recording, updates, models, NoThink, History ops/uploads
    ├── single_instance.rs      # Windows named mutex + HWND_MESSAGE IPC window to focus running instance
    ├── tray.rs                 # Native Win32 tray icon (`icon.ico`), TaskbarCreated recovery, DPI-aware menu, action thread
    ├── recorder.rs             # RecordingState machine, Purpose::{Dictation, PostProcess, SelectEdit}, realtime TinyASR, fallback, file transcription
    ├── audio.rs                # cpal capture in memory, StreamingResampler tap, mono/resample, WAV/FLAC encoding, decode → 16 kHz mono WAV
    ├── transcribe_groq.rs      # Groq Whisper multipart FLAC client
    ├── transcribe_polza.rs     # Polza.AI JSON base64-data-URL WAV client (provider.only, 14 MiB data URL cap)
    ├── transcribe_assemblyai.rs # AssemblyAI 3-step FLAC client (upload → job → 400 ms poll, 180 s total)
    ├── transcribe_local.rs     # Adapter from in-memory samples to local::LocalEngine
    ├── local/
    │   ├── mod.rs              # LocalEngine: ActiveModel::{Gguf, Tiny(Arc)}, worker/preload/unload, GPU fallback, TinyASR batch queue
    │   ├── catalog.rs          # Pinned transcribe.cpp v0.2.4 runtime, header hash, Backend enum, 4 Q8_0 GGUF models with SHA-256
    │   ├── tiny_catalog.rs     # Pinned TinyASR 38 packs (`.tzf.gz`) + 3 helpers (`silero_vad`, `tinylid`, `tinypar`) with SHA-256
    │   ├── tiny_engine.rs      # LoadedTiny wrapper, RealtimeTracker over vendored pure-Rust `tinyasr` (CPU SIMD, LID, paragraphing, word join)
    │   ├── hardware.rs         # Registry PCI display-adapter enumeration + vulkan-1.dll check
    │   ├── download.rs         # Resumable, cancellable, SHA-256/size-verified HTTP downloader (own reqwest::Client)
    │   ├── runtime.rs          # %LOCALAPPDATA%\com.typr.app\local layout, tar.gz & atomic `.gz` unpack, contract.json check
    │   ├── worker.rs           # `--local-recognition` child process + framed stdin/stdout IPC (u32 len + JSON / f32 samples)
    │   └── ffi.rs              # Runtime libloading of transcribe.dll (v0.2.4 C ABI, version & struct-size checks)
    ├── settings.rs             # config.json structs, string_enum!, defaults (`tinyAutoDetect`, `tinyRealtime`), 4 migrations, masked summary/diff logging
    ├── cleanup.rs              # Whitespace, sentence capitalization, final punctuation, abbreviation/ellipsis guards, `<unk>` quotes
    ├── paste.rs                # Clipboard save/restore with exclude_from_monitoring(), enigo VK_V Ctrl+V (macOS osascript), focus helpers
    ├── live_type.rs            # Windows SendInput live typing & in-place replacement (VK_BACK/KEYEVENTF_UNICODE, paste fallback)
    ├── postprocess.rs          # Model listing (Gemini/Mistral/Groq/Polza), layered PP/translation & standalone Select&Edit calls
    ├── translate.rs            # English names and conservative script/letter/word check for 16 TranslationLanguages
    ├── selection.rs            # Windows synthetic Ctrl+C / Ctrl+Insert copy, clipboard seq counter, terminal/line/Excel guards, 10k cap
    ├── history.rs              # history.json + history-audio/ (TR-/IM- files), `TinyASR · <id>` label, limits 0/5/10/20, 1 s watcher
    ├── keyboard.rs             # Hotkey canonicalization, ShortcutSpec validation, GetAsyncKeyState extra-key check
    ├── hotkey_combo.rs         # Win32 RegisterHotKey (MOD_NOREPEAT) on HWND_MESSAGE for 4 slots, 10 ms release timer
    ├── modifier_hotkey.rs      # On-demand WH_KEYBOARD_LL hook for modifier-only hotkeys (4 slots, Hold/OnRelease, hides lone LAlt)
    ├── mouse.rs                # On-demand WH_MOUSE_LL hook for MouseMiddle/Back/Forward (4 slots)
    ├── escape_key.rs           # Recording-only WH_KEYBOARD_LL hook: swallows Escape (and non-mod keydowns in Realtime mode)
    ├── fullscreen.rs           # EnumWindows full-monitor coverage check (excludes taskbar, desktop, cloaked, tool windows, own PID)
    ├── i18n.rs                 # System locale → "ru"/"en" (sys-locale) + tray menu strings
    ├── ui_text.rs              # Generated sorted EN/RU lookup tables (341 keys each, incl. 29 `tiny.*`), binary-search t() and tf()
    ├── net.rs                  # Shared reqwest::Client (15 s connect, 120 s timeout/idle), HEAD warm_up, error helpers
    ├── autostart.rs            # HKCU\...\Run "Typr" entry with --autostart (refresh() is release-only)
    ├── updates.rs              # GitHub releases/latest check, MSI download/verify (%TEMP%\typr-update), PowerShell installer handoff
    ├── links.rs                # Allow-listed browser opener (5 prefixes) + http(s)-only open_web_page for Quick Ask links
    ├── logger.rs               # Global `log` backend: console mirror, 5,000-entry gated ring buffer, recursion guard, AppEvent::LogEntry
    ├── overlay.rs              # Native Windows SDF layered recording indicator (no-op on non-Windows)
    ├── sounds.rs               # Embedded Start/Stop/Cancel WAV cues scaled once to 30% volume, PlaySoundW async
    ├── native_slint.rs         # Shared Win32/Slint software-renderer primitives (Bgra, DIB Surface, KeyTracker, WaitableTimer, clipboard)
    ├── main_window/
    │   ├── mod.rs              # `typr-main-window` thread host (open_shell/close_shell/is_open/post), includes $OUT_DIR/main_ui.rs
    │   ├── platform.rs         # Frameless resizable Win32 window (BitBlt, DWM dark/round/#31302e border, DPI v2, drag, drop, CaptureHook)
    │   ├── controller.rs       # Main window state/event controller (all 6 pages, Settings, Setup, 4-slot recorder, debounced saves)
    │   ├── strings.rs          # Pushes `lang` + 193 ui_text::t values (194 setters) into Slint's Strings global
    │   ├── audio_player.rs     # Native cpal History player (F32/I16/U16, decode + resample, lock-free atomic seek/generation)
    │   └── file_dialog.rs      # Native Win32 GetOpenFileNameW audio picker (STA COM guard, EN/RU filters)
    └── ask/
        ├── mod.rs              # Quick Ask lifecycle, claim/ask/submit/toggle/fold/new_chat/save_chat_changed/close, 24-msg cap, 3 searches
        ├── search.rs           # Exa POST /search client (type: "auto", 5 results, 1,500-char highlights) + formatter
        ├── stream.rs           # Gemini SSE / OpenAI-compatible streaming, <think> filter, web_search tool exchange, test_no_think
        ├── window.rs           # Geometry over indicator, Layout/DisplayMessage/Recording/Command/Event/Stats, reveal handshake
        └── native/
            ├── mod.rs          # Persistent `typr-ask-window` thread (lazy start, sleeps when closed), slint::include_modules!()
            ├── platform.rs     # Topmost non-activating layered window (UpdateLayeredWindowIndirect, DwmFlush, 30 ms hit poll, take/release keyboard)
            ├── view.rs         # Quick Ask view controller (own EN/RU Strings, system fonts, timers, incremental Markdown, copy/links/dictation)
            ├── markdown.rs     # Incremental HTML-safe Markdown parser + transmute into slint::StyledText (verified by unit test)
            └── demo.rs         # `--ask-demo`, `--ask-bench`, `--ask-child` standalone runner with PNG snapshots
```

---

## Core Runtime & Startup

### `main.rs` startup order
1. If `args[1] == "--local-recognition"` → `local::worker::run()` and exit immediately (before logger/mutex).
2. On Windows, if `args[1]` is `--ask-demo`, `--ask-bench`, or `--ask-child` → run `ask::native::demo::*` and return.
3. `logger::init()`.
4. `single_instance::acquire(app_ops::on_second_instance)` — exit if `Secondary`.
5. `app_ops::config_dir()` (`TYPR_CONFIG_DIR` in debug builds, else `dirs::config_dir()/com.typr.app`), `Settings::load`, `logger::set_enabled(developer_mode)`.
6. Detect `--autostart` (`autostart::ARG`).
7. Create `AppHandle` (`app.rs`) with `LocalEngine::new(LocalPaths::new(LocalPaths::default_root()))`.
8. `set_global_app`, `install_event_bridge` (keeps tray synced for process lifetime via `std::mem::forget`), `logger::attach_app`, `local_engine().attach`.
9. `history::init` + `history::watch_files`.
10. `local_engine().remove_retired_model()` (if `true`, starts downloading `catalog::DEFAULT_MODEL`, i.e., `parakeet-ultra`).
11. `local_engine().restore_runtime()`.
12. `app_ops::log_environment`.
13. `autostart::refresh()` (release builds only).
14. `sounds::set_enabled(settings.sounds)`.
15. `ask::read_settings_with(|core| core.settings())`.
16. `app_ops::start_tray`.
17. `overlay::create()` + `app_ops::sync_overlay`.
18. `app_ops::register_hotkeys`.
19. `app_ops::show_main_window()` unless `autostarted && setup_done`.
20. `app_ops::start_update_checks` (`15 s` delay, then every `12 h`).
21. Debug builds only: if `TYPR_ASK_PREVIEW` is non-empty (`!q.trim().is_empty()`), sleeps 4 s and calls `ask::preview`.
22. Infinite `std::thread::park_timeout(3600 s)` loop; every subsystem runs on its own thread.

### `app.rs` & `app_ops.rs`
- `app.rs` replaces the old Tauri `AppState` and event bus: `AppHandle` wraps `Arc<AppInner>` (13 fields: `settings`, `config_dir`, `recorder`, `local_engine`, `ptt_held`, `hotkey_enabled`, `hotkeys_paused`, `last_dictation`, `update`, `update_download`, `update_busy`, `listeners`, `next_listener`). `WeakAppHandle` avoids reference cycles in globals (`logger`, `LocalEngine`).
- `AppEvent` has 12 variants: `RecordingState`, `RecordingError`, `TranscriptionFallback`, `HotkeyEnabled`, `EngineChanged`, `UpdateAvailable`, `UpdateDownload`, `HistoryChanged`, `LocalDownload`, `LocalChanged`, `LogEntry`, `TrayChanged`.
- Shared multi-threaded Tokio runtime (`typr-async`) via `app::runtime()`, `app::spawn()`, and `app::spawn_blocking()` so sync Win32 hooks, timers, and UI callbacks can launch async work.
- `app_ops::apply_settings(app, settings)` is the single path for all settings updates (UI or tray): checks `hotkeys_changed` (`hotkey`, `ask_hotkey`, `recording_mode`, `quick_ask.enabled`, `select_edit_hotkey`, `select_edit.enabled`, `post_process_hotkey`, `post_process.enabled`, `post_process.work_on_hotkey`), re-registers (rolling back hotkeys only on `register_hotkeys` failure, not `settings.save()` failure), saves `config.json`, toggles logger, logs masked diff (`describe_changes`), updates history limit, notifies `LocalEngine`, updates sounds/overlay/tray, notifies `ask::save_chat_changed`, closes Quick Ask if disabled, and triggers immediate update check when `checkUpdates` flips on.

---

## Key Modules & Invariants

### `recorder.rs` — Central orchestrator
State machine: `Ready → Recording → Transcribing → Ready` (errors always return `Ready` and emit `AppEvent::RecordingError` via `notify_error`).
- `recorder.rs`: `RecordingState` machine (`Ready → Recording → Transcribing → Ready`), `Purpose::{Dictation, PostProcess, SelectEdit}`, `run_post_process()` shared by batch and realtime flows.
  - Standard (batch) flow: `AudioRecorder::start` captures in memory (FLAC for Groq/AssemblyAI, WAV for Polza, raw f32 for Local). Recordings `< 0.3 s` (`MIN_RECORDING_SECS`) or with `peak <= 0.0` fail before sending. Cloud failure + `fallbackLocal` + downloaded local model retries locally (`AppEvent::TranscriptionFallback`). Runs `cleanup::cleanup_text()`.
  - **TinyASR Realtime flow** (`should_use_tiny_realtime`: Windows + `engine == Local` + `tinyRealtime` + `tiny:<id>` + `Dictation | PostProcess`, skipped when `Dictation` runs while Quick Ask is open; `Select&Edit` always uses batch): skips `ask::recording_started` and `LocalEngine::preload`, installs `escape_key::start_realtime(target_hwnd, ...)` before opening the mic, streams mono 16 kHz audio via `AudioRecorder::start_with_tap` into a `"tinyasr-realtime"` worker thread (`run_tiny_realtime`), and types live via `LiveTyper`. On stop, `finish_recording` disables Escape cancellation while keeping the typing guard active and `RecordingState::Transcribing` (mic overlay spinner) alive through `session.finish()`, `cleanup_text()`, optional `run_post_process()` (Always mode or `Purpose::PostProcess`), History save, `appendSpace`, and final in-place replacement; `Escape` cancel rolls back any live-typed text.
- `Purpose::SelectEdit`: waits up to `1500 ms` (`SELECTION_WAIT`) for `selection::take`, optionally runs `for_assistant` (Post-processing style only when `postProcessAssistants && postProcess.enabled`, never translated), calls `postprocess::edit_selection`, replaces selection via `paste::paste_text`. No Quick Ask, no translation, no `appendSpace`, no History, no conversation memory. (Note: `app_ops::finish_recording` still updates `LastDictation` with `Outcome::Pasted(edited)`.)
- `Purpose::Dictation` (non-realtime, or when Quick Ask is open): if `ask::claim` claims it (selection present, window open, or text field open), runs `for_assistant` and calls `ask::ask` (`Outcome::Asked`, nothing pasted).
- Post-processing / translation step (`run_post_process`): `sends_to_model = config.automatic() || purpose == Purpose::PostProcess`, where `config.automatic()` is `enabled && !work_on_hotkey`. If `sends_to_model && config.translate`, checks `translate::is_written_in`; if not surely already in target language, passes `Some(translate_to)`. Failure preserves the transcribed text and reports the error afterwards. **Important quirk**: despite UI/code comments elsewhere saying translation works with `postProcess.enabled` off, `run_post_process` currently never invokes the model when `postProcess.enabled` is `false`.
- History entry is written before `append_space` and `paste_text` when `history_limit() > 0`; `LastDictation` stores the post-`append_space` text.
- `warm_up_connections` sends unauthenticated HEAD requests (`net.rs`, 10 s timeout) at recording start to engine, post-processing (`PostProcess::uses_model()` = `enabled || translate`), Quick Ask, Select&Edit, and Exa (if enabled with key).

### `settings.rs` — Configuration (`config.json`)
`#[serde(default)]` everywhere; enums use `string_enum!` (unknown IDs fall back to default).
- `Engine` (default `Groq`): `"local"`, `"groq"`, `"assemblyai"`, `"polza"` (`Engine::ALL` defines UI & tray order).
- `RecordingMode` (default `PushToTalk`): `"toggle"`, `"push-to-talk"`.
- `PostProvider` (default `Gemini`): `"gemini"`, `"mistral"`, `"groq"`, `"polza"`.
- `Preset` (default `Base`): `"base"`, `"custom"`.
- `TranslationLanguage` (default `English`, **16 languages**): `en`, `ru`, `uk`, `es`, `fr`, `de`, `zh`, `ja`, `hi`, `he`, `fa`, `ar`, `pt`, `ko`, `tr`, `it`.
- `NoThinkMode` (default `None`): `"none"`, `"low"`, `"disabled"`.
- `ReasoningMode` (default `None`): `"none"`, `"low"`, `"medium"`, `"high"`, `"custom"`.
- `RECOGNITION_LANGUAGES`: `["ru", "en", "uk", "de", "fr", "es", "it", "pt", "pl"]` (empty = auto-detect).
- `ApiKeys`: `{ groq, polza, assemblyai, gemini, mistral, exa }`. Accessed via `engine()`, `model()`, `exa()`.
- Key defaults: `microphone: "default"`, `groqModel: "whisper-large-v3-turbo"`, `polzaModel: "openai/whisper-large-v3"`, `polzaProvider: ""`, `assemblyaiModel: "universal-3-5-pro"` (no Russian), `fallbackLocal: true`, `localModel: "parakeet-ultra"` (bare ID for Universal, `"tiny:<id>"` for TinyASR packs), `localBackend: ""`, `localUnload: "5m"` (`immediate` | `30s` | `5m` | `10m` | `never`), `tinyAutoDetect: true`, `tinyRealtime: false`, `hotkey: "Ctrl+Shift+Space"`, `askHotkey: "Ctrl+Alt"`, `selectEditHotkey: "Ctrl+Shift+E"`, `postProcessHotkey: "Ctrl+Alt+P"`, `appendSpace: false`, `showIndicator: true`, `sounds: true`, `ignoreFullscreen: false`, `language: ""`, `postProcessAssistants: false`, `historyLimit: 20`, `checkUpdates: true`, `setupDone: false` (missing field in existing file defaults to `true`), `developerMode: false`.
- Section defaults: `postProcess` (`enabled: false`, `workOnHotkey: false`, `provider: Gemini`, `preset: Base`, `customPrompt: ""`, `translate: false`, `translateTo: English`, `noThink: false`, `noThinkMode: None`), `quickAsk` (`enabled: false`, `saveChat: false`, `provider: Gemini`, `webSearch: false`, `reasoning: false`, `reasoningMode: None`, `reasoningCustom: ""`), `selectEdit` (`enabled: false`, `provider: Gemini`, `noThink: false`, `noThinkMode: None`). `ProviderModel.provider_id` (`providerId`) has `skip_serializing_if = "String::is_empty"` across all 3 sections.
- Migrations in `Settings::from_json` (in order):
  1. `migrate_keys` (`OLD_KEY_PLACES` covers only `groq`, `polza`, `assemblyai`, `gemini`, `exa` — **not** `mistral` or `selectEdit`; existing `apiKeys` value wins, warns on mismatch).
  2. `migrate_quick_chat` (`chatHotkey` → `askHotkey`, `quickAsk.chat: true` → `quickAsk.enabled: true`).
  3. `migrate_local_model` (`"parakeet-tdt-0.6b-v3"` → `"parakeet-ultra"`).
  4. `migrate_quick_ask_reasoning` (`quickAsk.noThinkMode` → `reasoningMode` with `"disabled"` → `"none"`, `quickAsk.noThink` → `reasoning`).
- Removed values tolerated silently: `engine: "openai"` (`openaiEndpoint`/`openaiModel`/`apiKeys.openai`), `provider: "openrouter"`, `preset: "chill"|"proper"|"official"`, `keepAskWindow`, `indicatorPosition`.
- Never log raw keys: use `Settings::summary()` / `describe_changes()`.

### Cloud STT & `net.rs`
- `net.rs`: shared `reqwest::Client` (`CONNECT_TIMEOUT = 15s`, `REQUEST_TIMEOUT = 120s`, `IDLE_TIMEOUT = 120s`, `WARM_UP_TIMEOUT = 10s`, `User-Agent: Typr/<version>`). Truncates error bodies to 600 chars (`read_json`) or 300 chars (parse error / missing `text`).
- `transcribe_groq.rs`: `POST https://api.groq.com/openai/v1/audio/transcriptions` (multipart FLAC).
- `transcribe_polza.rs`: `POST https://polza.ai/api/v1/audio/transcriptions` (JSON base64 data URL, WAV only, `provider.only`, `MAX_BODY_BYTES = 14 MiB` checked against `data_url.len()` before building the JSON body).
- `transcribe_assemblyai.rs`: `POST /v2/upload` (raw FLAC) → `POST /v2/transcript` (`speech_models`, `punctuate: true`, `format_text: true`, `language_code` or `language_detection: true`) → poll every `400 ms`; raw `authorization` header on all 3 requests, `MAX_WAIT = 180 s` measured from upload start. Universal-3.5 Pro rejects Russian (suggests Universal-2).

### `local/` — transcribe.cpp (dynamic, isolated child process)
- `catalog.rs`: `TRANSCRIBE_VERSION = "0.2.4"`, `HEADER_HASH = "7df72bf9e667b8c2"`, `DEFAULT_MODEL = "parakeet-ultra"`, `RETIRED_MODEL_FILE = "parakeet-tdt-0.6b-v3-Q8_0.gguf"`.
  - `RUNTIME`: `transcribe-native-0.2.4-windows-x86_64-cpu-vulkan.tar.gz` (17,433,342 B / 16.63 MiB, SHA-256 pinned, dir `transcribe-0.2.4-vulkan`).
  - `MODELS` (Q8_0 GGUF from `huggingface.co/handy-computer`): `parakeet-ultra` (706.1 MiB / 740.4 MB), `whisper-large-v3` (1.55 GiB / 1.67 GB), `whisper-large-v3-turbo` (845.3 MiB / 886.4 MB), `qwen3-asr-0.6b` (811.0 MiB / 850.4 MB), each with pinned exact byte size and SHA-256 (`local/mod.rs` formats sizes in MiB via `1024 * 1024`).
- `runtime.rs`: stored under `%LOCALAPPDATA%\com.typr.app\local` (`models`, `runtimes`, `downloads`), marker `.typr-complete`, `LIBRARY_NAME = "transcribe.dll"`, `<target>.partial` staging (replaces existing `target` via `remove_dir_all` + `rename`, not a single atomic swap), rejects path traversal, checks `contract.json` against `TRANSCRIBE_VERSION` + `HEADER_HASH`.
- `download.rs`: own `reqwest::Client` (`connect_timeout: 20s`, `read_timeout: 60s`, no total timeout), resumes `.part`, deletes `.part` on HTTP 416 or SHA-256 mismatch. Delete-on-cancel (`fetch_model`/`fetch_runtime`) and `PROGRESS_INTERVAL = 200ms` live in `local/mod.rs`.
- `hardware.rs`: scans `HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}` (`0..64`, `pci\ven_`) and `%SystemRoot%\System32\vulkan-1.dll`. GPU + Vulkan → Vulkan recommended, else CPU.
- `worker.rs` & `ffi.rs`: never loads `transcribe.dll` into the main Typr process (keeps idle RAM tiny and isolates GPU crashes). Spawns `typr.exe --local-recognition` (`CREATE_NO_WINDOW`, `MAX_FRAME = 512 MiB`, `EXIT_TIMEOUT = 3s`). Prefers `DEVICE_TYPE_GPU` > `IGPU` > `CPU`; retries CPU on `ERR_BACKEND`; parent records `gpu_crash` on crash (cleared when `local_backend` changes). `ffi.rs` loads with `LOAD_WITH_ALTERED_SEARCH_PATH` + `SetDllDirectoryW`, `Box::leak`s the library inside the child, checks version + 64-bit struct sizes (`ModelLoadParams=24`, `SessionParams=24`, `RunParams=72`, `DeviceInfo=64`), retries language detection on `ERR_UNSUPPORTED_LANGUAGE`, keeps text with warning on `ERR_OUTPUT_TRUNCATED`.
- `LocalEngine`: `begin_recording` calls `preload()` only when `engine == Engine::Local` (runs in `app::spawn_blocking`); idle unload timer uses a generation counter (`transcribe_local::dictation_ended` maps `"never"` to `"5m"` for cloud fallback models). `download_model` calls `fetch_missing_runtime()` if missing; `restore_runtime()` runs only at startup (`main.rs:66`), while dictation (`ensure_model`) calls `download_runtime()` directly. `is_supported()` = 64-bit Windows.
- Integration test: `cargo test --test local_recognition -- --ignored --nocapture` with `TYPR_TEST_WAV` (16 kHz mono; test asserts output contains `"country"`).

### `local/tiny_*` & `vendor/tinyasr/` — TinyASR (v4.2.0, embedded pure-Rust CPU engine)
- **Vendored crate (`vendor/tinyasr/`)**: 23 source files (~730 KB, zero external dependencies, `#![deny(unsafe_code)]`, `edition = "2024"`, Apache 2.0 `LICENSE` kept) copied verbatim from `dkaraush/tinyasr` (commit `c2e03f26442ab2e4b9e14c3919a85eede2f86d84`, without `models/`). Linked via `tinyasr = { path = "vendor/tinyasr", default-features = false, features = ["std"] }` in `Cargo.toml`. Emits 1 upstream `dead_code` warning on unused `code0` in `vendor/tinyasr/src/model.rs:1361` (left untouched).
- **`local/tiny_catalog.rs`**: `TINY_PREFIX = "tiny:"`, `HF_BASE = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models"`, **3** companion helpers (`SILERO_VAD` `1,936,861 B`, `TINYLID` `3,877,996 B`, `TINYPAR` `714,826 B`), and **38** `.tzf.gz` language packs (`1,354,486,382 B` total) with exact sizes and SHA-256 checksums cross-checked against Hugging Face LFS metadata and `checkpoints/manifest.json`. Includes RU/EN names, `codes`, search matching, and unit tests.
- **`local/tiny_engine.rs`**: `LoadedTiny` wraps `tinyasr::Models::load_file` (CPU SIMD, up to 4 threads), optional `tinypar` paragraphing, `tinylid` + Silero VAD spoken language detection (`load_lid`, `detect_pack_and_lang`, `choose_lang_in_pack`), and `join_words`. `RealtimeTracker` merges `tinyasr::Event::{Commit, Partial, Replace}` into single-line `live_text()` (collapses newlines and strips provisional trailing `"..."` during speech) and `final_text()` (preserves `tinypar` newlines on `finish()`).
- **`local/runtime.rs` & `local/mod.rs`**: stores unpacked files under `%LOCALAPPDATA%\com.typr.app\local\tinyasr\` using `unpack_gz_atomic()`. `LocalEngine` holds a unified `ActiveModel::{Gguf(LoadedModel), Tiny(Arc<LoadedTiny>)}` slot (at most 1 model in RAM; `Arc` keeps active realtime streams safe across unload/delete), caches `tiny_lid` and clears it on unload, provides `pick_tiny_eager` (loads immediately when pack/language is unambiguous or `tinylid` is missing) and `load_tiny_for_realtime` (runs `tinylid` once `0.8–3.0 s` of pre-roll arrives: `LID_MIN_SAMPLES = 12_800`, `LID_RETRY_STEP = 5_120`, `LID_MAX_SAMPLES = 48_000`), enforces `MAX_TINY_CONCURRENT = 3` for queued batch downloads, restores missing helpers on startup when packs exist, auto-fetches `tinylid` when `tinyAutoDetect` flips on, and includes TinyASR in `fallback_model()` (`Option<String>`).
- **Wiring**: `settings.rs` adds `tinyAutoDetect` (default `true`) and `tinyRealtime` (default `false`); `localModel` uses `"tiny:<id>"` so Universal and TinyASR share one default local model and stay backward-compatible. `recorder.rs`, `transcribe_local.rs`, and `app_ops.rs` forward `tiny_auto_detect`, `tiny_realtime`, and the selected model id. `history.rs` formats `"tiny:<id>"` as `"TinyASR · <id>"`.
- **Slint UI (`ui/pages/engine.slint`, `ui/components/widgets.slint`, `main_window/controller.rs`, `main_window/mod.rs`)**:
  - Added 2-way sub-tab inside Local: `Universal` (`transcribe.cpp`, 4 models) vs `TinyASR` (38 packs). Acceleration, Unload-after, and Speech-language cards are shown only on `Universal` (and cloud engines for Speech-language).
  - Clean `TinyASR` checklist: search + clear button, 3-way filter (`All` / `Installed` / `Available` with counts), `Select visible` / `Clear selection` ghost buttons, inset scrollable list with `VecModel::set_row_data` in-place updates (preserves scroll position), uniform `6px` row corners, **no horizontal row dividers** (`spacing: 2px` only; dividers were removed after Slint `ReusedBuffer` `round_out()` partial repaints erased them on hover, along with the temporary divider hover-sweep test and `platform.rs` `set_test_scale` helper), opaque `#2b2320` inner fill on the error banner (prevents translucent border compounding in software rendering), batch footer bar with `"Download"` / `"Скачать"` (no redundant count/size inside the selected-download button; `"Download all ({size})"` stays when nothing is selected; 3 s auto-reset confirm for batch delete), and `Auto-detect language` + `Realtime` toggles.
  - Removed clutter elements requested during preview review (`Multi` tab, `Zipformer` label, language counts, overlap/script notes below IDs, RAM claim, implementation notes, `(tinylid)` suffix, extra one-pack hint).
  - Fixed Universal `local-models` action buttons (`Make default`, `Cancel`, `Confirm delete`, `Download`) stretching to 50% card width by adding `horizontal-stretch: 0` on the right column, `alignment: end` on the inner `HorizontalLayout`, and `width: self.min-width` on each `AppButton`.
  - Temporary standalone browser preview folder `tinyasr-ui-preview/` and its dev server were removed completely once transferred into the crate.

### `postprocess.rs` & `translate.rs`
- `list_models(provider, key)`: Gemini `GET /v1beta/models?pageSize=1000` (filters `generateContent`, drops `embedding`/`tts`/`image`/`aqa`); Mistral `GET /models` (`capabilities.completion_chat`, lists aliases); Groq (`type`, `output_modalities`, `active: false`, drops ids containing `whisper`/`tts`/`orpheus`/`playai`/`guard`); Polza (`type`, `output_modalities`, `active: false`).
- `process(settings, text, translate_to)` and `edit_selection(settings, instruction, selection)`: Gemini `models/{id}:generateContent` (`x-goog-api-key`) or OpenAI-compatible `/chat/completions` (Bearer), both at `temperature: 0.2` (retry without temperature only in OpenAI-compatible `chat_completion`), attaches NoThink when enabled. `clean_reply` strips `<think>...</think>` (or unclosed `<think>` to EOF), `<dictation>`/`</dictation>`, and outer triple-backtick code fences (not `<selected_text>`, `<user_style>`, or `<thinking>`). Layered system prompt puts app rules first, `<dictation>` / `<user_style>` tags isolate untrusted text; `SELECT_EDIT_SYSTEM` runs standalone with one user message.
- `translate.rs`: all **16** languages (`"Chinese (Simplified, Mandarin)"`, `"Persian (Farsi)"`, etc.). Conservative `is_written_in`: CJK/Korean/Hindi/Hebrew (`>= 80%` script; Chinese requires `kana == 0`, Japanese requires `kana > 0`), Persian/Arabic (`>= 80%` Arabic script + distinctive letter checks; `NOT_PERSIAN_LETTERS` excludes both Arabic and Urdu letters), Russian/Ukrainian (`>= 80%` Cyrillic, exclusive letters, `-шь` for Russian, Bulgarian rival), 7 Latin languages (`en, es, fr, de, it, pt, tr`; alphabet exclusions + common words, Dutch & Polish rivals). Word check requires `score >= 1 && score >= 3 * rival && score * 6 >= words.len()` (`score` counts `words`, `own_letters`, and `own_ending`; note 10 `LATIN` profile pairs share 15 overlapping words despite the code comment).

### `ask/` & `selection.rs` — Quick Ask
- `selection.rs` (Windows): `SendInput` synthetic copy (scan codes `0x1D`, `0x2E`, and `0x52` with `KEYEVENTF_EXTENDEDKEY` on `0x52` only) after modifiers are all up (`KEYS_UP_BUDGET = 120s`, `COPY_BUDGET = 300ms`, `POLL = 15ms`, `30ms` settle, `take()` polls every `20ms`), reads only if `clipboard_win::seq_num()` changed, restores previous clipboard (`paste::save`/`restore`). Skips Typr's own window, 7 terminal window classes / 22 terminal exes; uses `Ctrl+Insert` for **26** exes across two separate arrays: `EDITORS_WITH_TERMINAL` (**12**) and `JETBRAINS_APPS` (**14**); rejects empty-selection line copies (`isFromEmptySelection`, `MSDEVLineSelect`, `VisualStudioEditorOperationsLineCutCopyClipboardTag`, JetBrains/Sublime lone lines) and single Excel cells (`XML Spreadsheet`/`Biff12`/`Biff8`). `MAX_CHARS = 10_000`.
- `ask/mod.rs`: `SELECTION_WAIT = 1500ms` (`preview()` waits `3 s`), `MAX_MESSAGES = 24`, `FLUSH_EVERY = 40ms`, `MAX_SEARCHES = 3` (checked *after* each round's call loop, so multi-call rounds can exceed 3), `FOLD_WAIT = 1500ms`, `SELECTION_PREVIEW = 240`. `typing()` causes `recording_started` to return early and `claim` to return `Question { selection: None }` without waiting. `close()` keeps conversation only when `enabled && save_chat && !display.is_empty()` and always drops a trailing unanswered question from both `state.messages` and `state.display`. Nothing is persisted to disk.
- `ask/search.rs`: Exa `POST https://api.exa.ai/search` (`x-api-key`, `type: "auto"`, 5 results, `highlights.maxCharacters = 1500`, fallback to `text`, `publishedDate` trimmed to `YYYY-MM-DD`, `TIMEOUT = 30s`).
- `ask/stream.rs`: `STREAM_TIMEOUT = 300s`, `TICK = 50ms`, `SEARCH_TOOL = "web_search"`. Gemini `streamGenerateContent?alt=sse` or OpenAI-compatible SSE (`stream: true`). Handles incremental OpenAI tool calls by index and whole Gemini function calls (echoing `functionCall.id` and thought signatures). `tools_refused` matches `"api error"` + (`"tool"` | `"function call"` | `"function_call"`), retrying without search only when `exchange.is_empty()`. Reasoning deltas (`reasoning_content`/`reasoning`/`thinking` — 3 fields, no `reasoning_details` — Gemini thought parts, `<think>` opening) call `sink.thinking()` once per round (emitting `Command::Thinking` via `ask/mod.rs:732-736`). `test_no_think` sends non-streaming requests (`stream: false` / `:generateContent`) over the shared `120 s` `net::client()`, checking 4 OpenAI fields (`reasoning`, `reasoning_content`, `reasoning_details`, `thinking`), `<think>`/`<thinking>`, and reasoning token usage (`thoughtsTokenCount`, `completion_tokens_details.reasoning_tokens`, `reasoning_tokens`). Note: streaming `ThinkFilter` only strips `<think>...</think>`, not `<thinking>`.
- `ask/window.rs`: `CARD_WIDTH = 440.0`, `MAX_CARD_HEIGHT = 560.0` (capped at `70%` of work area height, min `160.0`), `ORB_INSET = 18.0`, `CARD_MARGIN = 28.0`, `SHOWN_WAIT = 1500ms`. `reveal()` suppresses native overlay even on timeout.
  - `Command` (21 variants): `Open(Layout)`, `Reveal`, `Restore(Vec<DisplayMessage>)`, `NewChat`, `SaveChat(bool)`, `Question`, `Answer`, `Search`, `Thinking`, `Delta`, `Done`, `Error`, `Cancel`, `Recording`, `RecordingError`, `Dictated`, `Field(bool)`, `Fold`, `Destroy`, `Snapshot`, `Stats`.
  - `Event` (5 variants): `Shown(Instant)`, `Closed`, `Typing(bool)`, `Submit(String)`, `NewChat`.
- `ask/native/`: persistent `typr-ask-window` thread (lazy start, sleeps when closed, `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`).
  - `platform.rs`: layered popup class `TyprQuickAsk` (title `"Typr"`, `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`), `UpdateLayeredWindowIndirect` + dirty `RECT`, `DwmFlush()` on show, 30 ms `HIT_TIMER` click-through toggle, `button_hook` for click-to-copy vs link/button arbitration, `take_keyboard()`/`release_keyboard()` (`SetForegroundWindow` with `AttachThreadInput` fallback, restores `previous` HWND), deferred `WM_ACTIVATE`, `VK_F4` → `WM_CLOSE` → folds, `WM_MOUSEWHEEL` only (no `WM_MOUSEHWHEEL`), `QueryThreadCycleTime` for `Stats`.
  - `view.rs`: own 12-string EN/RU `Strings` (not `ui_text.rs`); uses **system fonts** (`Segoe UI Variable Text` or `Segoe UI`; `Cascadia Mono` or `Consolas`), **not** the bundled TTFs. Timings: `NOTICE = 6000ms`, `TOAST = 1400ms`, `UNFOLD_EMPTY = (330, 500)ms`, `UNFOLD_QUESTION = (420, 640)ms`, `ARRIVE = 210ms`, `FOLD_GONE = 340ms`, `FOLD_DONE = 600ms`, `FIELD_GROW = 240ms`, `FIELD_SHRINK = 180ms`. Incremental block diffing; `spaced()` pads dictated text into the open field; if field closed mid-transcription, `on_dictated` falls back to `Event::Submit`.
  - `markdown.rs`: incremental, HTML-safe parser to flat `Vec<Block>` (`gap`, `quoted`, `joined`, `nest`) supporting headings, nested lists, fenced code (unclosed renders so far; trailing lang on closing fence still closes; indented code/text nests under list item), rules, block quotes, pipe tables, inline formatting (`**`/`__`, `*`/`_`, `~~`, `` ` ``, links, escapes). `styled()` transmutes `SharedVector<StyledTextParagraph>` into `slint::StyledText` (guarded by `test_styled_text_matches_slints_own`).

### `paste.rs`, `live_type.rs` & `cleanup.rs`
- `paste.rs`: saves clipboard (text/image/empty), sets text with `exclude_from_monitoring()`, `SETTLE_DELAY = 50ms`, sends Ctrl+V (`enigo` `VK_V = 0x56` on Windows; `osascript` on macOS), waits `RESTORE_DELAY = 300ms`, restores only if clipboard text still equals ours. Provides `copy_text`, `foreground_window`, `focus_window`.
- `live_type.rs`: Windows live typing & in-place replacement for TinyASR Realtime. `compute_edit(current, target)` diffs by Unicode scalar prefix. Tracks `target_hwnd` (if foreground window changes, stops typing and `recorder.rs` copies the final result to the clipboard). Short single-line edits use `SendInput` (`VK_BACK` with `MapVirtualKeyW` scan codes + `KEYEVENTF_UNICODE`, checking `sent == inputs.len()`, keeping UTF-16 surrogate pairs together, lifting held modifiers except hidden lone `VK_LMENU` via `modifier_hotkey::is_left_alt_hidden()` with `0xE8` mask for `Alt`/`Win`, and pacing deletions past `FAST_BACK_LIMIT = 4` in chunks of `10` with `5 ms` gaps + `15 ms` settle before insert). Final edits longer than 30 chars or containing newlines delete via `VK_BACK`, sleep `40 ms`, and insert via `paste::paste_text` so `\n` never submits chat inputs.
- `cleanup.rs`: collapses whitespace, capitalizes sentence starts (guards numbers, addresses, abbreviations, ellipsis, inner capitals), ensures single final mark, restores `<unk>` pairs to `«…»` (Cyrillic) or `"…"`.

### `history.rs`, `audio.rs`, `main_window/audio_player.rs` & `file_dialog.rs`
- `history.rs`: `history.json` (camelCase: `id, createdAt, duration, text, processed?, model, file?, audio?`) + `history-audio/`. `history::add` always names stored audio via `recording_name()` (`TR-`/`IM-` + sanitized model name + 6-char base36 random tag); uploaded files keep their original filename only in `Entry.file`. `LIMITS = &[0, 5, 10, 20]` (default `20`); `set_limit(0)` keeps uploads and existing entries without emitting `HistoryChanged`. Watcher thread (`"history-watch"`) reconciles folder every `1 s`.
- Upload is pure Rust (`app_ops::upload_history_file(app, path: &Path)`): enforces `recorder::MAX_FILE_BYTES` (24 MiB) before and after conversion; `needs_wav_conversion` converts `mp3`/`mpeg`/`mpga`/`opus` to 16 kHz mono WAV via `audio::convert_to_wav_16k` (`hound`/`symphonia`) on `spawn_blocking` for `Local` and `Polza`. `audio::format_for_file` accepts `.wav`, `.flac`, `.mp3`/`.mpeg`/`.mpga`, `.m4a`/`.mp4`, `.ogg`/`.oga`/`.opus`, `.webm`. Cloud uploads record `duration = 0.0` (computed only for `Local`). **Codec caveat**: `symphonia` in `Cargo.toml:44` omits `opus` and `webm`/Matroska, and `Local`/`Polza` leave `.flac`/`.m4a`/`.mp4`/`.ogg`/`.oga`/`.webm` unconverted so `recorder::transcribe_file` rejects them.
- `main_window/audio_player.rs`: `cpal` output (`F32`/`I16`/`U16`), decodes + resamples via `audio::decode_audio` (`prepare_track_pcm`), lock-free `AtomicU64` packing 16-bit seek generation + 48-bit frame offset, `on_ended` fires once.
- `audio.rs`: `AudioRecorder::start_with_tap` runs an incremental linear `StreamingResampler` (16 kHz mono chunks via `mpsc::Sender<Vec<f32>>`) alongside the full recording buffer used for History WAV encoding. (Note: input capture always assumes `&[f32]` without branching on `format.sample_format()`.)
- `main_window/file_dialog.rs`: Win32 `GetOpenFileNameW` with STA COM guard (`COINIT_APARTMENTTHREADED`), `4096`-`u16` buffer, EN/RU filter strings (must run on owner HWND thread).

### Hotkeys, Escape & Fullscreen
All three hotkey backends share **4 slots**: `Dictation`, `Ask`, `SelectEdit`, `PostProcess`.
- `hotkey_combo.rs`: native Win32 `RegisterHotKey` (`MOD_NOREPEAT`) on hidden `HWND_MESSAGE` window (`"typr-hotkey-combo"`, thread `"hotkey-combo"`), `10 ms` `WM_TIMER` release polling while held, per-slot handler threads `"hotkey-combo-1"`..`"hotkey-combo-4"` (`Dictation=1, Ask=2, SelectEdit=3, PostProcess=4`), 2 s sync timeout.
- `modifier_hotkey.rs`: on-demand `WH_KEYBOARD_LL` hook; hides lone left Alt (`Binding::hide_alt`, right Alt/AltGr preserved; exposed via `is_left_alt_hidden()`); `Trigger::Hold` for PTT, `Trigger::OnRelease` for toggle & Quick Ask; `Dictation` and `PostProcess` allow a single modifier (`Ctrl`/`Alt`/`Shift`, never `Super` alone).
- `mouse.rs`: on-demand `WH_MOUSE_LL` hook for `MouseMiddle`, `MouseBack`, `MouseForward` (swallows release only if press was swallowed).
- `keyboard.rs`: canonicalizes hotkey names (`super|meta|cmd` → `Super`; `parse()` also accepts `win`), builds `ShortcutSpec`, checks `extra_keys_held()` (`GetAsyncKeyState` `0x01..=0xFE`).
- `escape_key.rs`: user-mode `WH_KEYBOARD_LL` hook (no admin rights needed for non-elevated target windows), installed/stopped by `app_ops.rs` (`begin_recording`, `finish_recording`, `cancel_recording`). In non-realtime mode, swallows Escape and cancels recording. In TinyASR Realtime mode (`start_realtime(target_hwnd, ...)`), installed before opening the mic and also swallows physical non-injected `WM_KEYDOWN`/`WM_SYSKEYDOWN` (including auto-repeat) for non-modifier, non-media/non-`PrintScreen` keys aimed at `target_hwnd`; `WM_KEYUP`/`WM_SYSKEYUP`, modifiers, and `LLKHF_INJECTED` input always pass through. On release, `set_cancel_enabled(false)` turns off Escape cancel while keeping the typing block active until final in-place replacement (including post-processing) completes.
- `fullscreen.rs`: `EnumWindows` full-monitor check; blocks starting recording or opening Quick Ask (never blocks stopping or closing).
- **Conflict-check caveat**: `register_post_process_hotkey` checks all 3 other slots, `register_select_edit_hotkey` checks `dictation` & `ask` (not `post_process`), while `register_ask_hotkey` (`app_ops.rs:1042-1049`) checks only `dictation` (not `select_edit` or `post_process`). Disabled slots still block conflicts (the UI controller checks clashes across all 4 slots during recording).

### Native Slint Main Window & Shared Platform Layer
- `native_slint.rs`: shared by `main_window` and `ask::native`. `FRAME = 16_667 µs` (~60 fps), `WHEEL_STEP = 60.0`, `Bgra` top-down premultiplied DIB `Surface`, `KeyTracker` (layout-independent Ctrl+`A..Z`/`0..9`, UTF-16 surrogate pairs, modifier-release before `type_text`), `WaitableTimer` (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`), `arboard` clipboard helpers.
- `main_window/mod.rs`: `STARTUP_LOCK` serializes open/close; spawns `typr-main-window` thread (`DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`); closing destroys HWND, HICONs, DIB, WaitableTimer, Slint context, and thread (0% UI CPU in tray). Includes compiled `$OUT_DIR/main_ui.rs` from `build.rs`.
- `main_window/platform.rs`: frameless resizable `WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN` window (`BitBlt` with `RepaintBufferType::ReusedBuffer`, reset via `reset_renderer_cache()` on `WM_DPICHANGED` and in `resize_surface()`), `900×600` default / `700×500` min logical, `6 dp` 8-edge `WM_NCHITTEST` resize, maximize blocked, DWM dark mode + `DWMWCP_ROUND` + `DWMWA_BORDER_COLOR = 0x002e_3031` (`#31302e`), deferred drag (`WM_NCLBUTTONDOWN(HTCAPTION)` after `PointerReleased`), `WM_DROPFILES` (reads index `0` only) wired to History upload, raw `CaptureHook` for hotkey recording, `KeyHook` (Escape order: hotkey capture → `editing_custom` → dropdown → Settings), `WM_MOUSEWHEEL` + `WM_MOUSEHWHEEL`, deferred `WM_ACTIVATE`.
- `main_window/controller.rs`: subscribes to `AppHandle` and forwards events via `post()`. Debounces saves (API keys `500 ms`, Polza model/provider `400 ms`, custom prompt `800 ms`; `flush_save()` runs on API key commit, custom prompt blur, Settings close, and shutdown — Polza model/provider blur re-schedules `400 ms`, custom reasoning blur calls `save_quietly()`). Manages 4-slot hotkey recorder (`pause_hotkeys`), **per-section** model picker state (`pickers: HashMap<PickerSection, PickerState>` with independent `loaded`, `views`, `request_id`), NoThink tester (`revision`; note `on_nothink_result` clears `state.testing = false` even on stale `revision`), inline custom Reasoning edit (`editing_custom`), History (`ДД.ММ.ГГГГ`, `HH:MM:SS` via Win32 local tz), 4-step Setup wizard (`setup_autostart` defaults `true` when `!setup_done`, applied on Finish only), Settings modal, and Developer log console (5,000 entries, 5 level filters, search, copy, unseen error badge).
- **3 internal Slint hooks** pinned to `=1.19.1` (`slint-build`, `slint`, `i-slint-core`, `i-slint-common`):
  1. `WindowAdapterInternal::set_mouse_cursor` (both `main_window/platform.rs` and `ask/native/platform.rs`).
  2. `markdown::styled` `repr(transparent)` transmute to `slint::StyledText` (`ask/native/markdown.rs`).
  3. `WindowEvent::internal(BackendMouseEvent::Wheel { ..., phase: TouchPhase::Moved })` (both `main_window/platform.rs` and `ask/native/platform.rs`, for smooth `Flickable` scrolling).

### UI Conventions, Localization & Assets
- `ui/`: dark charcoal palette (`bg #1b1a19`, `surface-sidebar #131312`, `surface-card #242322`, `surface-inset #161615`, `surface-raised #31302e`, `accent #d97757`, `success #829a70`). Responsive breakpoint `root.width < 820px` (sidebar `190→176px`, X pad `36→20px`, translation grid `4→3` cols). No shadows; rounded boxes with borders typically use double-fill rects (`Box`, `Card`; `OutlinedBox` in `theme.slint:60` is unused) and pre-mixed opaque border colors to prevent light corner artifacts in Slint's software renderer (though some widgets still use `border-width: 1px/2px`).
- **Slint gotchas**: wrap text in `ask.slint` needs explicit computed width (`root.card-width - 38px`, `402px` at default `440px`); hidden `SegmentedItem`s must zero `min/preferred/max-width` and `horizontal-stretch`; `StatusDetail` clips with no preferred height; `ask.slint` `open-height` updates imperatively in `fit()` and animates `shown-height` with a 16 ms critically damped spring `Timer` (ω = 22/s). In `ask.slint`, the outer listening ring uses a 50 ms `Timer`, while the inner ring, `Spinner`, `Wave`, `TypingDots`, and copy flash still use `animation-tick()` (also used in `theme.slint:53` `Wave` and `widgets.slint:686` `LocalProgressBar`).
- `SegmentedControl` (`widgets.slint`): up to 5 segments, click-only (no drag/momentum), `190ms cubic-bezier(0.22, 1.12, 0.36, 1)`.
- **Slint attribution**: `slint-logo.png` + `"works on your machine"` (hardcoded English) lives in **Settings → General** (`ui/overlays/settings.slint:244-265`), plus badges/credits in `README.md` and `README.ru.md`.
- **Basics page** (`ui/pages/basics.slint`): microphone, recording indicator toggle (no position control), sounds, Save chat, fullscreen apps, update check/download button + toggle.
- **Settings modal** (`ui/overlays/settings.slint`): max `600×480`, 4 tabs (General, API keys, Hotkeys, conditional Developer); closes on X, backdrop click, or Escape (no arrow-key tab navigation or focus restoration).
- **Localization** (4 layers):
  1. `ui_text.rs` — 341 sorted EN + 341 RU keys (`t()`, `tf()`), including 29 `tiny.*` keys.
  2. `ui/components/i18n.slint` — `Strings` global (194 properties, EN defaults).
  3. `main_window/strings.rs` — pushes `lang` + 193 `ui_text::t` values (194 setters) on start/switch.
  4. `ask/native/view.rs` (`EN`/`RU`, 12 strings) + `file_dialog.rs` (inline EN/RU filter/title). Tray strings live in `i18n.rs`. System locale → `"ru"` for `ru, uk, be, kk, ky, tg, uz, tk, hy, az`, else `"en"`. "Quick Ask" and "Select&Edit" stay English in both languages.
- **Assets**:
  - `ui/icons/`: 23 Lucide `v1.48.0` SVGs (17 used in `.slint`; 6 unused: `copy`, `key-round`, `keyboard`, `mic`, `plus`, `square-terminal`; 22 have the `lucide-static v1.48.0 - ISC` header, `pen-line.svg` omits it) + `LICENSE`. `ask.slint` strokes 7 inline Lucide paths via `Icon`.
  - `ui/flags/`: 16 Twemoji `v16.0.1` SVGs (all used in `postprocess.slint`) + `LICENSE`.
  - `ui/fonts/`: 6 TTFs (`Inter-{Regular,Medium,SemiBold}`, `JetBrainsMono-{Regular,Bold}`, `SourceSerif4-Regular`) + 3 `OFL-*.txt`. `JetBrains Mono` is used in Developer logs; several other mono widgets still specify `"Consolas"`.

### `overlay.rs`, `sounds.rs`, `tray.rs`, `single_instance.rs`, `updates.rs`, `links.rs`, `logger.rs`, `autostart.rs`
- `overlay.rs`: native Windows SDF layered window (`"TyprOverlay"`, thread `"typr-overlay"`, `UpdateLayeredWindow`), `50 dp` indicator + `10 dp` edge offset (`60 dp` window height), `20 dp` disc radius, slides from bottom-center work area above taskbar (`0.22 s` cubic ease-out, `2500 ms` error flash), re-applies `HWND_TOPMOST` and re-reads DPI/work area on each show; gated by `set_enabled` and `set_suppressed`. Non-Windows is a **no-op**.
- `sounds.rs`: embeds `start.wav`, `stop.wav`, `cancel.wav`, scales 16-bit PCM once to `VOLUME = 0.3`, plays async via `PlaySoundW` (Windows only).
- `tray.rs`: hidden tool window (class `"typr-tray-window"`, title `"Typr Tray"`, thread `"typr-tray"`, action thread `"typr-tray-actions"`), handles `TaskbarCreated`, selects `icon.ico` frame via `select_ico_frame`, moves window to cursor before `TrackPopupMenuEx` for DPI v2. Clicking update item triggers `app_ops::start_update_install`.
- `single_instance.rs`: mutex `"Local\com.typr.app.single_instance"`, IPC window class `"typr-single-instance-ipc"` (title = mutex name, `WM_APP + 1`), secondary polls 25 attempts (24 sleeps × `20 ms`) and calls `AllowSetForegroundWindow`.
- `updates.rs`: checks `neodym121/typr` `releases/latest` (`CHECK_TIMEOUT = 20s`, `DOWNLOAD_TIMEOUT = 600s`). Downloads `Typr_*.msi` to `%TEMP%\typr-update\<name>` (`.msi.part`, checks size + MSI magic `D0 CF 11 E0 A1 B1 1A E1`, safe filename, reuses complete file), writes `apply-update.ps1`, launches hidden `powershell.exe` (`CREATE_NO_WINDOW`) with `TYPR_UPDATE_PID`, `TYPR_UPDATE_MSI`, `TYPR_UPDATE_NEW_EXE`, and `TYPR_UPDATE_OLD_EXE`, runs `msiexec.exe /i "<msi>" /passive /norestart`, relaunches `%ProgramFiles%\Typr\typr.exe` (exit codes `0 | 3010 | 1641`) or old exe, cleans up. Falls back to `links::open` only if no `.msi` asset exists.
- `links.rs`: `ALLOWED` has 5 prefixes: `updates::RELEASES_PAGE`, `console.groq.com/`, `polza.ai/`, `www.assemblyai.com/`, `aistudio.google.com/` (no Mistral or Exa). `open_web_page` permits `http://` and `https://` without empty host, leading `/`, whitespace, control chars, or `"`.
- `logger.rs`: `MAX_ENTRIES = 5000`, `ENABLED` defaults `false` (`set_enabled(false)` calls `clear()`), global `set_max_level(Debug)` drops `Trace` everywhere (own targets `typr`, `typr::*`, `typr_lib*` log Debug+, deps capped at Info), always mirrors to stdout/stderr, `IN_LOGGER` guards buffer/events (not console printing), emits `AppEvent::LogEntry`.
- `autostart.rs`: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `"Typr"`, data `"<exe>" --autostart`; `refresh()` is release-only.

---

## Development Setup & Testing

### Prerequisites
- [Rust](https://rustup.rs/) (stable toolchain, MSVC on Windows). Nothing else is needed to build or run locally.

### Run & build
```powershell
cargo run                       # dev build (opt-level 1, deps opt-level 3 for Slint software renderer)
cargo build --release --locked  # release binary: target/release/typr.exe
```

- Quit any installed Typr from the tray first (both share `Local\com.typr.app.single_instance`).
- Dev and installed builds share `%APPDATA%\com.typr.app\config.json` unless `TYPR_CONFIG_DIR` is set (debug builds only).
- All logs print to the terminal as `[Typr][level][source] message` regardless of `developerMode`.

### Debug / standalone flags & env vars
- `--local-recognition`: internal child worker entrypoint (`local::worker::ARG`).
- `--autostart`: starts hidden in the tray if `setupDone` is true (`autostart::ARG`).
- `--ask-demo [empty] [ru] [long|code|type] [save]`: standalone Quick Ask demo (note: there is **no** `bottom` flag).
- `--ask-bench`: measures Quick Ask memory, first-frame time, and CPU (use release build; spawns `--ask-child`).
- `TYPR_ASK_SNAPSHOTS=<dir>`: writes PNGs in demo/bench (and exits early instead of waiting 60 s).
- `TYPR_ASK_DARK`: renders snapshot backdrop dark (`#12`) instead of the `#3a`/`#44` checkerboard.
- `TYPR_ASK_LAYOUT=static`: skips streaming in `--ask-bench` (and stops early after `bench-long.png` when any value is set).
- `TYPR_ASK_PREVIEW="<question>"` (debug only): asks about the foreground selection 4 s after startup.
- `TYPR_TEST_WAV=<path>`: 16 kHz mono WAV for the ignored `local_recognition` integration test.

### Tests
```powershell
cargo test                                         # 203 unit tests (incl. TinyASR catalog/engine/realtime/atomic-gz & offscreen Slint renders)
cargo test --lib cleanup::                         # single module
cargo test --test local_recognition -- --ignored --nocapture  # real Vulkan/CPU worker test
```

`build.rs` embeds `windows-app-manifest.xml` (Common Controls v6) on MSVC Windows for every target including tests.

---

## CI / Release

`.github/workflows/build.yml` runs on `windows-latest` on manual dispatch or `v*` tag push (run name `typr <ref>`):
1. Installs stable Rust (`dtolnay/rust-toolchain@stable`), reads version from `Cargo.toml`.
2. Runs `cargo build --release --locked`.
3. Finds or installs WiX Toolset (`choco install wixtoolset`), runs `candle.exe` / `light.exe` on `wix/Typr.wxs` → `out/Typr_<version>_x64.msi`.
4. Copies `typr.exe` → `out/Typr_<version>_x64_portable.exe`.
5. Uploads artifact `typr-<version>` containing both files.
6. On `refs/tags/v*`, publishes a GitHub Release via `softprops/action-gh-release@v2` with both files attached (uses `steps.version.outputs.release_name`; `v4.2.0` is titled `Typr 4.2.0 · New Year Edition 🎄`).

**Cut a release:** bump version in `Cargo.toml`, `Cargo.lock` (`typr` package), `README.md`, and `README.ru.md` (plus the Slint badge if Slint's minor version changed), commit ending with `(vX.Y.Z)`, then:
```bash
git tag v4.x.y
git push origin v4.x.y
```

---

## AI Agent Guidelines

- **Rust/UI edits**: backend lives in `src/`, Slint UI in `ui/`. Verify with `cargo test` (or `cargo check` for quick iterations); do not forget `Cargo.lock` stays locked in CI.
- **Adding a transcription engine**: create `src/transcribe_<name>.rs`, declare it in `lib.rs`, extend `Engine` in `settings.rs` (compiler guides `Engine::label`, `ApiKeys::engine`, `recorder.rs` matches, `history::model_label` at `history.rs:85-98`, `tray` uses `Engine::ALL`), add key to `ApiKeys`, update `settings.rs` `summary()`/`describe_changes()` for any per-engine fields, extend `ui/pages/engine.slint`, `ui/overlays/setup.slint`, `main_window/controller.rs`, and `ui_text.rs` (EN + RU).
- **Adding a setting**: add camelCase field + `Default` + `summary()`/`describe_changes()` + tests in `settings.rs`; wire immediate effects in `app_ops::apply_settings`; expose property/callback in `.slint`, bind/sync in `main_window/controller.rs`, add EN+RU keys in `ui_text.rs` (and `ui/components/i18n.slint` + `main_window/strings.rs` if static).
- **Changing UI strings**: `ui_text.rs` must stay **sorted** (binary search!) with matching EN and RU key sets (currently 341 each). Keep `ui/components/i18n.slint` and `main_window/strings.rs` in lockstep (194 properties).
- **Updating Slint**: bump `=1.19.1` on all four crates together (`slint-build`, `slint`, `i-slint-core`, `i-slint-common`) and re-verify all **3** internal hooks (`set_mouse_cursor`, `markdown::styled` transmute test, `BackendMouseEvent::Wheel`).
- **Logging & secrets**: use `log::*` (not `println!`). Never hardcode or log API keys.
- **Docs in step**: keep this file, `README.md`, and `README.ru.md` updated on feature changes.
- **Do not commit** `target/`, logs, or `релизы/` (check `.gitignore`).

### Known contradictions & stale comments in the repo
Keep these in mind when reading code so they don't mislead you:
- `Cargo.toml:44` / `app_ops.rs:493-500` / `audio.rs:248-259`: `symphonia` omits `opus` and `webm`/Matroska despite `.opus`/`.webm` being accepted; for `Local`/`Polza`, `.flac`/`.m4a`/`.mp4`/`.ogg`/`.oga`/`.webm` are not converted and fail in `recorder::transcribe_file`.
- `audio.rs:101`: input capture callback always requests `&[f32]` without branching on `format.sample_format()`.
- `recorder.rs:345-374`: `translate` and `noThink` do **not** run when `postProcess.enabled` is `false` (despite `PostProcess::uses_model()` and comments claiming they do); conversely, `app_ops::postprocess_history_entry` calls `postprocess::process` directly even when `enabled == false`.
- `app_ops.rs:805-832, 906-921, 1042-1049`: `register_ask_hotkey` checks conflicts only against `dictation` (not `select_edit` or `post_process`); `register_select_edit_hotkey` checks `dictation` & `ask` (not `post_process`); disabled slots still block conflicts.
- `settings.rs:245-251`: `OLD_KEY_PLACES` migrates only 5 providers (not `mistral` or `selectEdit`).
- `ask/stream.rs:348-350` vs `653-654` / `315` vs `596`: `test_no_think` detects `<thinking>` and `reasoning_details` (4 OpenAI fields, 120 s client), while streaming checks 3 fields (no `reasoning_details`) and `ThinkFilter` only strips `<think>`.
- `ask/mod.rs:671-692`: `MAX_SEARCHES = 3` is checked after each round's call loop, so multi-call rounds can exceed 3.
- `main_window/controller.rs:2021-2038`: `on_nothink_result` clears `state.testing = false` even when `revision` mismatches.
- `ui/pages/basics.slint:20`: `update-ready-to-download` is written by the controller but never read in `.slint`.
- `ui_text.rs`: **15** unused keys (`ask.reasoningEdit`, `developer.emptyHint`, `developer.noMatchHint`, `history.copy`, `history.delete`, `history.deleteFailed`, `history.loadFailed`, `history.pause`, `history.play`, `history.postprocess`, `history.seek`, `local.unavailable.cpu`, `local.unavailable.vulkan`, `post.translateTo`, `recording.hotkeyChange`). Additionally, 12 `Strings` properties (`window-minimize`, `window-close`, `local-delete`, plus `lang`, `status-recording`, `status-transcribing`, `status-error`, `status-hotkey-off`, `status-hotkey-off-hint`, `status-fallback`, `general-updates-open`, `post-custom-hint`) have zero `Strings.*` reads in `.slint`.
- Stale comments / dead constants from before the Slint migration or earlier versions: `Cargo.toml:38-40` (claims Slint draws the overlay and only two internal hooks exist), `local/mod.rs:39,42` & `history.rs:23` (dead Tauri event constants), `main_window/platform.rs:4` (`#3d3d3a`, actual border `#31302e`), `main_window/mod.rs:300` (`"11 flags"`, actual 16), `ui/main.slint:2` (omits `JetBrains Mono`), `overlay.rs:124,257` (`General` vs Basics; `src/icons/mic.svg`), `local/mod.rs:12-13` (says runtime stays loaded once used; it exits with the worker child), `ui/components/{i18n,theme,widgets,model_picker}.slint` & `ui/ask.slint:7,98` & `ui_text.rs:1,271,586` & `ui/components/i18n.slint:99` & `ask/native/{view,markdown,demo}.rs` & `main_window/controller.rs:2,4705` (old `src/*.ts`, WebView, `global shortcuts`, or `"every dictation"` translation text), `app_ops.rs:123,205,839,891,899,904,948,1040` (`General`, `engine-changed`, `global shortcut`), `keyboard.rs`/`mouse.rs:2`/`modifier_hotkey.rs` (`global shortcut plugin`, missing slots), `logger.rs:6,69` (`log-entry` / frontend logs), `history.rs:60,372` (`"12.wav"`, `history-changed`), `recorder.rs:87-88,302-303,361,473` (omitted warm-up targets, `no post-processing`, normally unreachable `"Translation"` label, says window converts MP3/Opus), `settings.rs:106,150-151,218,390-391`, `postprocess.rs:1-3,557-561`, `transcribe_assemblyai.rs:2` (says WAV, actual FLAC), `cleanup.rs:93-95 vs 101` (self-contradicting comment on period placement), `ask/mod.rs:177` (says `main.rs` keeps the settings; `AppInner` holds them, `main.rs:71` registers the reader closure).
