//! One dictation from the hotkey to the paste: recording, transcription
//! (with the local fallback), quick ask or post-processing, pasting.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use crate::app::{self, AppEvent, AppHandle};

use crate::audio::{self, AudioFormat, AudioRecorder, CapturedAudio, EncodedAudio};
use crate::cleanup::cleanup_text;
use crate::live_type::LiveTyper;
use crate::local::tiny_engine::RealtimeTracker;
use crate::overlay::{self, Indicator};
use crate::selection;
use crate::settings::{Engine, Settings};
use crate::sounds::{self, Sound};
use crate::{
    ask, history, net, paste, postprocess, transcribe_assemblyai, transcribe_groq, transcribe_local, transcribe_polza,
    translate,
};

/// Minimum buffered audio (0.8 s at 16 kHz) before running `tinylid` in realtime mode.
const LID_MIN_SAMPLES: usize = 12_800;
/// Extra audio waited between `tinylid` retries while waiting for speech onset (0.32 s).
const LID_RETRY_STEP: usize = 5_120;
/// Upper bound on pre-roll buffering before falling back to the selected pack (3 s).
const LID_MAX_SAMPLES: usize = 48_000;

/// Returns `true` when this recording should stream text directly into the
/// focused window via TinyASR Realtime mode.
pub fn should_use_tiny_realtime(settings: &Settings, purpose: Purpose) -> bool {
    cfg!(target_os = "windows")
        && settings.engine == Engine::Local
        && settings.tiny_realtime
        && crate::local::tiny_catalog::is_tiny_id(&settings.local_model)
        && matches!(purpose, Purpose::Dictation | Purpose::PostProcess)
        && !(purpose == Purpose::Dictation && ask::is_open())
}

/// Shorter recordings are almost always accidental taps; Whisper tends to
/// hallucinate text for them.
const MIN_RECORDING_SECS: f32 = 0.3;
/// How long a Select&Edit recording waits for the selection to be read
const SELECTION_WAIT: Duration = Duration::from_millis(1500);
/// The largest audio file History takes for transcription
pub const MAX_FILE_BYTES: usize = 24 * 1024 * 1024;

/// Where the dictation is; the window shows it as the status, the indicator
/// follows it.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub enum RecordingState {
    #[default]
    Ready,
    Recording,
    Transcribing,
}

fn publish_state(app: &AppHandle, state: RecordingState) {
    app.emit(AppEvent::RecordingState(state));
    let indicator = match state {
        RecordingState::Ready => Indicator::Idle,
        RecordingState::Recording => Indicator::Recording,
        RecordingState::Transcribing => Indicator::Transcribing,
    };
    overlay::set_indicator(indicator);
    // An open quick ask window listens while the user asks a follow-up
    ask::recording_state(&state);
}

/// Shows a failed dictation in the main window (and in an open quick ask
/// window) and briefly flashes the overlay.
pub fn notify_error(app: &AppHandle, message: &str) {
    app.emit(AppEvent::RecordingError(message.to_string()));
    ask::recording_error(message);
    overlay::flash_error();
}

/// Why a recording runs: a dictation to paste at the cursor, a dictation
/// that goes through post-processing (its own hotkey), or a Select&Edit
/// instruction about the text selected in the window in front.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Purpose {
    #[default]
    Dictation,
    /// A dictation from the post-processing hotkey (Hotkey mode)
    PostProcess,
    SelectEdit,
}

/// What became of a recording.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Pasted into the active window (empty: nothing was said)
    Pasted(String),
    /// A quick ask question, answered in its window
    Asked,
}

/// A cloud engine failed and a local model transcribed the dictation instead.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FallbackNotice {
    /// The cloud engine that failed, e.g. "Groq"
    pub engine: String,
    pub error: String,
}

/// Opens the connections a dictation will need while the user is still
/// speaking: the cloud engine and, if they are on, post-processing (or
/// translation) and quick ask (or its window that is open).
pub fn warm_up_connections(settings: &Settings) {
    let engine_url = match settings.engine {
        Engine::Local => None,
        Engine::Groq => Some(transcribe_groq::HOST.to_string()),
        Engine::AssemblyAi => Some(transcribe_assemblyai::HOST.to_string()),
        Engine::Polza => Some(transcribe_polza::HOST.to_string()),
    };
    let post_url = settings
        .post_process
        .uses_model()
        .then(|| postprocess::host(settings.post_process.provider).to_string());
    let ask = &settings.quick_ask;
    let asking = ask.enabled || ask::is_open();
    let ask_url = asking.then(|| postprocess::host(ask.provider).to_string());
    let search_url = (asking && ask.web_search && !settings.api_keys.exa().is_empty())
        .then(|| ask::search::HOST.to_string());
    // A Select&Edit recording sends the selection to its own model
    let select_edit_url = settings
        .select_edit
        .enabled
        .then(|| postprocess::host(settings.select_edit.provider).to_string());
    // The same server for two of them: one connection serves both requests
    let mut urls: Vec<String> = engine_url
        .into_iter()
        .chain(post_url)
        .chain(ask_url)
        .chain(search_url)
        .chain(select_edit_url)
        .collect();
    urls.sort();
    urls.dedup();
    for url in urls {
        net::warm_up(url);
    }
}

/// How the recording is packed for `settings.engine`.
fn upload_format(settings: &Settings) -> AudioFormat {
    match settings.engine {
        Engine::Groq => transcribe_groq::FORMAT,
        Engine::AssemblyAi => transcribe_assemblyai::FORMAT,
        Engine::Polza => transcribe_polza::FORMAT,
        // Never packed: the local engine takes the samples
        Engine::Local => AudioFormat::Wav,
    }
}

/// Runs one dictation at a time: Ready → Recording → Transcribing → Ready.
#[derive(Default)]
pub struct Recorder {
    /// The state and the microphone change together, under one lock
    inner: Mutex<Inner>,
}

struct RealtimeHandle {
    stop_flag: Arc<AtomicBool>,
    cancel_flag: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<RealtimeFinished>,
}

struct RealtimeFinished {
    raw_text: String,
    typer: LiveTyper,
    error: Option<String>,
}

#[derive(Default)]
struct Inner {
    state: RecordingState,
    microphone: AudioRecorder,
    /// Why the current recording runs
    purpose: Purpose,
    /// The selection read for a Select&Edit recording
    /// (selection.rs generation, 0 for a dictation)
    selection_generation: u64,
    /// Active TinyASR Realtime streaming session, when enabled for this recording
    realtime: Option<RealtimeHandle>,
}

impl Recorder {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn state(&self) -> RecordingState {
        self.lock().state
    }

    pub fn is_realtime_active(&self) -> bool {
        self.lock().realtime.is_some()
    }

    /// Opens `microphone` and starts recording; only from `Ready`. A
    /// Select&Edit recording also starts reading the selection of the
    /// window in front, to be collected once the speech is transcribed.
    /// When `realtime_settings` is `Some`, spawns a TinyASR Realtime streaming
    /// worker that types recognized text into the focused window as you speak.
    pub fn start(
        &self,
        app: &AppHandle,
        microphone: &str,
        purpose: Purpose,
        realtime_settings: Option<&Settings>,
    ) -> Result<(), String> {
        {
            let mut inner = self.lock();
            if inner.state != RecordingState::Ready {
                return Err(format!("Cannot start recording while {:?}", inner.state));
            }
            log::info!(
                "Starting recording (microphone: '{}', purpose: {:?}, realtime: {})",
                microphone,
                purpose,
                realtime_settings.is_some()
            );

            let realtime = if let Some(settings) = realtime_settings {
                let target_hwnd = paste::foreground_window();
                let (audio_tx, audio_rx) = mpsc::channel::<Vec<f32>>();
                inner.microphone.start_with_tap(microphone, Some(audio_tx))?;
                let stop_flag = Arc::new(AtomicBool::new(false));
                let cancel_flag = Arc::new(AtomicBool::new(false));
                let worker_stop = Arc::clone(&stop_flag);
                let worker_cancel = Arc::clone(&cancel_flag);
                let worker_app = app.clone();
                let local_model = settings.local_model.clone();
                let language_hint = settings.language_hint().map(str::to_string);
                let tiny_auto_detect = settings.tiny_auto_detect;
                let worker = std::thread::Builder::new()
                    .name("tinyasr-realtime".to_string())
                    .spawn(move || {
                        run_tiny_realtime(
                            worker_app,
                            local_model,
                            language_hint,
                            tiny_auto_detect,
                            target_hwnd,
                            audio_rx,
                            worker_stop,
                            worker_cancel,
                        )
                    })
                    .map_err(|e| {
                        let _ = inner.microphone.stop();
                        format!("Failed to start TinyASR realtime thread: {}", e)
                    })?;
                Some(RealtimeHandle {
                    stop_flag,
                    cancel_flag,
                    worker,
                })
            } else {
                inner.microphone.start(microphone)?;
                None
            };

            inner.state = RecordingState::Recording;
            inner.purpose = purpose;
            inner.realtime = realtime;
            inner.selection_generation = if purpose == Purpose::SelectEdit {
                selection::begin_capture()
            } else {
                0
            };
        }
        sounds::play(Sound::Start);
        publish_state(app, RecordingState::Recording);
        log::info!("State: Ready → Recording");
        Ok(())
    }

    /// Stops an unfinished recording and throws the audio away. Returns
    /// whether there was one.
    pub fn cancel(&self, app: &AppHandle) -> bool {
        let realtime = {
            let mut inner = self.lock();
            if inner.state != RecordingState::Recording {
                return false;
            }
            let _ = inner.microphone.stop();
            inner.state = RecordingState::Ready;
            inner.purpose = Purpose::Dictation;
            inner.selection_generation = 0;
            inner.realtime.take()
        };
        if let Some(rt) = realtime {
            rt.cancel_flag.store(true, Ordering::Release);
            rt.stop_flag.store(true, Ordering::Release);
        }
        // A capture still waiting for the keys to come up must not reach a
        // later recording
        selection::forget();
        sounds::play(Sound::Cancel);
        publish_state(app, RecordingState::Ready);
        log::info!("Recording cancelled, audio discarded");
        true
    }

    /// Stops the recording, transcribes it and pastes the result, or answers
    /// it when it is a quick ask question.
    /// The recorder always returns to `Ready`, whether this succeeds or fails.
    pub async fn stop_and_transcribe(&self, app: &AppHandle, settings: &Settings) -> Result<Outcome, String> {
        let (captured, purpose, selection_generation, realtime) = {
            let mut inner = self.lock();
            if inner.state != RecordingState::Recording {
                return Err("Not currently recording".to_string());
            }
            inner.state = RecordingState::Transcribing;
            let purpose = inner.purpose;
            let selection_generation = inner.selection_generation;
            let realtime = inner.realtime.take();
            inner.purpose = Purpose::Dictation;
            inner.selection_generation = 0;
            (inner.microphone.stop(), purpose, selection_generation, realtime)
        };
        sounds::play(Sound::Stop);
        publish_state(app, RecordingState::Transcribing);
        log::info!("State: Recording → Transcribing");

        let started = Instant::now();
        let result = if let Some(rt) = realtime {
            process_realtime(app, settings, captured, purpose, rt).await
        } else {
            match captured {
                Ok(captured) => process(app, settings, captured, purpose, selection_generation).await,
                Err(e) => Err(e),
            }
        };

        self.lock().state = RecordingState::Ready;
        publish_state(app, RecordingState::Ready);
        transcribe_local::dictation_ended(app, settings);

        let elapsed = started.elapsed().as_millis();
        match &result {
            Ok(Outcome::Pasted(text)) => {
                log::info!("Dictation finished in {} ms ({} characters)", elapsed, text.chars().count())
            }
            Ok(Outcome::Asked) => log::info!("Quick ask question sent in {} ms", elapsed),
            Err(e) => {
                log::error!("Dictation failed after {} ms: {}", elapsed, e);
                notify_error(app, e);
            }
        }
        log::info!("State: Transcribing → Ready");
        result
    }
}

/// What happens to a finished recording: it is transcribed, then answered
/// as a question or (post-processed and) pasted.
async fn process(
    app: &AppHandle,
    settings: &Settings,
    captured: CapturedAudio,
    purpose: Purpose,
    selection_generation: u64,
) -> Result<Outcome, String> {
    if captured.duration_secs < MIN_RECORDING_SECS {
        log::info!(
            "Recording too short ({:.2} s), nothing to transcribe",
            captured.duration_secs
        );
        return Err("Nothing to transcribe!".to_string());
    }
    if captured.peak <= 0.0 {
        return Err(
            "The microphone recorded pure silence. Check that the right input device is selected and not muted."
                .to_string(),
        );
    }

    log::info!("Transcribing with engine '{}'", settings.engine);
    let duration = captured.duration_secs;
    // The recording itself, for playback in History (a question is dropped)
    let history_audio = (purpose != Purpose::SelectEdit)
        .then(|| audio::encode_wav(&captured.samples).ok())
        .flatten()
        .map(|bytes| history::Audio { bytes, extension: "wav".to_string() });
    let raw_text = if settings.engine == Engine::Local {
        transcribe_local::transcribe(app, settings, &settings.local_model, captured.samples).await?
    } else {
        transcribe_cloud(app, settings, captured.samples).await?
    };
    log::debug!("Raw transcription: {:?}", raw_text);

    let mut text = cleanup_text(&raw_text);
    // What recognition heard, before post-processing touches it
    let transcribed = text.clone();

    // Select&Edit: the speech tells the model what to do with the selected
    // text; the reply replaces the selection. No quick ask, no
    // post-processing, and every recording stands alone.
    if purpose == Purpose::SelectEdit {
        if text.is_empty() {
            return Err("Nothing was understood: say what to do with the selected text".to_string());
        }
        let Some(selected) = selection::take(selection_generation, SELECTION_WAIT).await else {
            return Err(
                "Select&Edit needs selected text, and nothing was selected in the window in front".to_string(),
            );
        };
        log::info!(
            "Select&Edit: {:?} ({} selected characters)",
            text,
            selected.chars().count()
        );
        let instruction = for_assistant(settings, text).await;
        let edited = postprocess::edit_selection(settings, &instruction, &selected).await?;
        paste::paste_text(&edited)?;
        log::info!("Select&Edit pasted the result in place of the selection");
        return Ok(Outcome::Pasted(edited));
    }

    if text.is_empty() {
        log::warn!("Transcription is empty, nothing to paste");
        return Ok(Outcome::Pasted(text));
    }
    log::info!("Transcribed text: {}", text);

    // Something was selected, or the quick ask window is open: the
    // speech is a question for the model, not text to paste. A dictation
    // from the post-processing hotkey is never a question
    if purpose == Purpose::Dictation {
        if let Some(question) = ask::claim(settings).await {
            let question_text = for_assistant(settings, text).await;
            ask::ask(app, settings, question, &question_text).await?;
            return Ok(Outcome::Asked);
        }
    }

    // The dictation hotkey sends its text to the model only in Always mode;
    // the post-processing hotkey always does. A dictation already in the
    // language it would be translated into isn't translated.
    let (processed, post_process_error, step) = run_post_process(settings, purpose, &mut text).await;

    // History keeps both texts when post-processing ran, even if it changed
    // nothing; the entry stays even if the paste fails. With the limit 0
    // (Off) the dictation isn't kept at all, its recording is dropped here
    if settings.history_limit() > 0 {
        history::add(
            app,
            history::Entry::dictation(duration, transcribed, processed, history::model_label(settings)),
            history_audio,
            settings.history_limit(),
        );
    }

    // So the next dictation doesn't stick to this one
    if settings.append_space {
        text.push(' ');
    }

    paste::paste_text(&text)?;
    log::info!("Text pasted into the active window");

    if let Some(e) = post_process_error {
        notify_error(app, &format!("{} failed, the text was pasted as transcribed: {}", step, e));
    }

    Ok(Outcome::Pasted(text))
}

/// Runs optional post-processing and/or translation on `text`, returning
/// `(processed_text, error_message, step_label)`.
async fn run_post_process(
    settings: &Settings,
    purpose: Purpose,
    text: &mut String,
) -> (Option<String>, Option<String>, &'static str) {
    let config = &settings.post_process;
    let sends_to_model = config.automatic() || purpose == Purpose::PostProcess;
    let translate_to = (sends_to_model && config.translate)
        .then_some(config.translate_to)
        .filter(|&language| {
            let already = translate::is_written_in(text, language);
            if already {
                log::info!("The text is already in {}, not translating it", language.name());
            }
            !already
        });

    let mut post_process_error = None;
    let mut processed = None;
    let step = if config.enabled { "Post-processing" } else { "Translation" };
    if sends_to_model && (config.enabled || translate_to.is_some()) {
        match postprocess::process(settings, text, translate_to).await {
            Ok(edited) => {
                log::info!("{} result: {}", step, edited);
                processed = Some(edited.clone());
                *text = edited;
            }
            Err(e) => {
                log::error!("{} failed, keeping the text as transcribed: {}", step, e);
                post_process_error = Some(e);
            }
        }
    }
    (processed, post_process_error, step)
}

#[allow(clippy::too_many_arguments)]
fn run_tiny_realtime(
    app: AppHandle,
    local_model: String,
    language_hint: Option<String>,
    tiny_auto_detect: bool,
    target_hwnd: isize,
    audio_rx: mpsc::Receiver<Vec<f32>>,
    stop_flag: Arc<AtomicBool>,
    cancel_flag: Arc<AtomicBool>,
) -> RealtimeFinished {
    let mut typer = LiveTyper::new(target_hwnd);
    let mut tracker = RealtimeTracker::default();
    let local_engine = app.local_engine();

    let initial = match local_engine.pick_tiny_eager(&local_model, language_hint.as_deref(), tiny_auto_detect) {
        Ok(choice) => choice,
        Err(e) => {
            return RealtimeFinished {
                raw_text: String::new(),
                typer,
                error: Some(e),
            };
        }
    };

    let mut pre_roll = Vec::new();
    let chosen = match initial {
        Some(pair) => pair,
        None => {
            let mut next_lid_at = LID_MIN_SAMPLES;
            let mut channel_closed = false;
            loop {
                if cancel_flag.load(Ordering::Acquire) {
                    typer.rollback(&stop_flag);
                    return RealtimeFinished {
                        raw_text: String::new(),
                        typer,
                        error: None,
                    };
                }
                match audio_rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(chunk) => pre_roll.extend_from_slice(&chunk),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => channel_closed = true,
                }
                while let Ok(chunk) = audio_rx.try_recv() {
                    pre_roll.extend_from_slice(&chunk);
                }

                let stopping = channel_closed || stop_flag.load(Ordering::Acquire);
                if !stopping && pre_roll.len() < next_lid_at {
                    continue;
                }
                if pre_roll.is_empty() && stopping {
                    return RealtimeFinished {
                        raw_text: String::new(),
                        typer,
                        error: None,
                    };
                }
                let allow_fallback = stopping || pre_roll.len() >= LID_MAX_SAMPLES;
                match local_engine.load_tiny_for_realtime(
                    &local_model,
                    language_hint.as_deref(),
                    tiny_auto_detect,
                    &pre_roll,
                    allow_fallback,
                ) {
                    Ok(Some(pair)) => break pair,
                    Ok(None) => {
                        next_lid_at = pre_roll.len() + LID_RETRY_STEP;
                    }
                    Err(e) => {
                        return RealtimeFinished {
                            raw_text: String::new(),
                            typer,
                            error: Some(e),
                        };
                    }
                }
            }
        }
    };

    let (loaded, lang) = chosen;
    let mut session = match tinyasr::Session::new(&loaded.models, &lang, tinyasr::Options::default()) {
        Ok(session) => session,
        Err(e) => {
            return RealtimeFinished {
                raw_text: String::new(),
                typer,
                error: Some(format!("Failed to start TinyASR realtime session: {}", e)),
            };
        }
    };
    log::info!(
        "TinyASR realtime started (pack: '{}', lang: {})",
        loaded.spec.id,
        lang
    );

    if !pre_roll.is_empty() && !cancel_flag.load(Ordering::Acquire) {
        tracker.apply_events(session.push(&pre_roll));
        if !stop_flag.load(Ordering::Acquire) {
            if let Err(e) = typer.apply(&tracker.live_text(), false, &stop_flag) {
                log::warn!("Live typing failed: {}", e);
            }
        }
    }

    let mut batch = Vec::new();
    let mut channel_closed = false;
    loop {
        if cancel_flag.load(Ordering::Acquire) {
            typer.rollback(&stop_flag);
            return RealtimeFinished {
                raw_text: String::new(),
                typer,
                error: None,
            };
        }
        batch.clear();
        match audio_rx.recv_timeout(Duration::from_millis(25)) {
            Ok(chunk) => batch.extend_from_slice(&chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => channel_closed = true,
        }
        while let Ok(chunk) = audio_rx.try_recv() {
            batch.extend_from_slice(&chunk);
        }

        if !batch.is_empty() {
            tracker.apply_events(session.push(&batch));
            if !cancel_flag.load(Ordering::Acquire) && !stop_flag.load(Ordering::Acquire) {
                let live = tracker.live_text();
                if let Err(e) = typer.apply(&live, false, &stop_flag) {
                    log::warn!("Live typing failed: {}", e);
                }
            }
        }
        if channel_closed || stop_flag.load(Ordering::Acquire) {
            batch.clear();
            while let Ok(chunk) = audio_rx.try_recv() {
                batch.extend_from_slice(&chunk);
            }
            if !batch.is_empty() {
                tracker.apply_events(session.push(&batch));
            }
            break;
        }
    }

    if cancel_flag.load(Ordering::Acquire) {
        typer.rollback(&stop_flag);
        return RealtimeFinished {
            raw_text: String::new(),
            typer,
            error: None,
        };
    }

    tracker.apply_events(session.finish());
    RealtimeFinished {
        raw_text: tracker.final_text(),
        typer,
        error: None,
    }
}

async fn process_realtime(
    app: &AppHandle,
    settings: &Settings,
    captured: Result<CapturedAudio, String>,
    purpose: Purpose,
    rt: RealtimeHandle,
) -> Result<Outcome, String> {
    rt.stop_flag.store(true, Ordering::Release);
    let stop_flag = rt.stop_flag;
    let worker = rt.worker;
    let finished = app::spawn_blocking(move || worker.join())
        .await
        .map_err(|e| format!("TinyASR realtime stopped unexpectedly: {}", e))?
        .map_err(|_| "TinyASR realtime worker panicked".to_string())?;

    if let Some(error) = finished.error {
        let mut typer = finished.typer;
        let sf = Arc::clone(&stop_flag);
        let _ = app::spawn_blocking(move || typer.rollback(&sf)).await;
        return Err(error);
    }

    if finished.raw_text.trim().is_empty() {
        let mut typer = finished.typer;
        let sf = Arc::clone(&stop_flag);
        match captured {
            Err(e) => {
                let _ = app::spawn_blocking(move || typer.rollback(&sf)).await;
                return Err(e);
            }
            Ok(captured) if captured.duration_secs < MIN_RECORDING_SECS => {
                let _ = app::spawn_blocking(move || typer.rollback(&sf)).await;
                return Err("Nothing to transcribe!".to_string());
            }
            Ok(captured) if captured.peak <= 0.0 => {
                let _ = app::spawn_blocking(move || typer.rollback(&sf)).await;
                return Err(
                    "The microphone recorded pure silence. Check that the right input device is selected and not muted."
                        .to_string(),
                );
            }
            Ok(_) => {
                let _ = app::spawn_blocking(move || typer.rollback(&sf)).await;
                return Ok(Outcome::Pasted(String::new()));
            }
        }
    }

    let duration = captured.as_ref().map_or(0.0, |c| c.duration_secs);
    let history_audio = captured
        .ok()
        .and_then(|c| audio::encode_wav(&c.samples).ok())
        .map(|bytes| history::Audio { bytes, extension: "wav".to_string() });

    log::debug!("Realtime raw transcription: {:?}", finished.raw_text);
    let mut text = cleanup_text(&finished.raw_text);
    let transcribed = text.clone();
    if text.is_empty() {
        let mut typer = finished.typer;
        let sf = Arc::clone(&stop_flag);
        let _ = app::spawn_blocking(move || typer.rollback(&sf)).await;
        return Ok(Outcome::Pasted(text));
    }
    log::info!("Transcribed text (realtime): {}", text);

    let (processed, post_process_error, step) = run_post_process(settings, purpose, &mut text).await;

    if settings.history_limit() > 0 {
        history::add(
            app,
            history::Entry::dictation(duration, transcribed, processed, history::model_label(settings)),
            history_audio,
            settings.history_limit(),
        );
    }

    if settings.append_space {
        text.push(' ');
    }

    let mut typer = finished.typer;
    let final_text = text.clone();
    let applied = app::spawn_blocking(move || typer.apply(&final_text, true, &stop_flag))
        .await
        .map_err(|e| format!("Failed to update text in place: {}", e))??;
    if !applied {
        let _ = paste::copy_text(&text);
        notify_error(
            app,
            "Active window changed before finishing; the final text was copied to the clipboard",
        );
    } else {
        log::info!("Realtime text finalized in place");
    }

    if let Some(e) = post_process_error {
        notify_error(app, &format!("{} failed, the text was kept as transcribed: {}", step, e));
    }

    Ok(Outcome::Pasted(text))
}

/// What Quick Ask and Select&Edit get while "Post-Processing for assistants"
/// is on: the speech through the Post-processing style (never translated).
/// A failure leaves the text as transcribed.
async fn for_assistant(settings: &Settings, text: String) -> String {
    if !settings.post_process_assistants || !settings.post_process.enabled {
        return text;
    }
    match postprocess::process(settings, &text, None).await {
        Ok(edited) if !edited.trim().is_empty() => {
            log::info!("Post-processing for the assistant: {}", edited);
            edited
        }
        Ok(_) => {
            log::warn!("Post-processing for the assistant returned nothing, using the text as transcribed");
            text
        }
        Err(e) => {
            log::warn!("Post-processing for the assistant failed, using the text as transcribed: {}", e);
            text
        }
    }
}

/// Sends the recording to the cloud engine. If that fails for any reason
/// and a local model is downloaded (and the fallback is on), the local model
/// transcribes it instead; the next dictation tries the cloud again.
async fn transcribe_cloud(app: &AppHandle, settings: &Settings, samples: Vec<f32>) -> Result<String, String> {
    let format = upload_format(settings);
    let (samples, encoded) = app::spawn_blocking(move || {
        let encoded = audio::encode(&samples, format);
        (samples, encoded)
    })
    .await
    .map_err(|e| format!("Audio encoding stopped unexpectedly: {}", e))?;

    let error = match transcribe(settings, &encoded?).await {
        Ok(text) => return Ok(text),
        Err(error) => error,
    };
    if !settings.fallback_local {
        return Err(error);
    }
    let Some(model) = transcribe_local::fallback_model(app, settings) else {
        return Err(error);
    };

    log::warn!(
        "{} failed ({}); transcribing with the local model {} instead",
        settings.engine.label(),
        error,
        model
    );
    match transcribe_local::transcribe(app, settings, &model, samples).await {
        Ok(text) => {
            let notice = FallbackNotice {
                engine: settings.engine.label().to_string(),
                error,
            };
            app.emit(AppEvent::TranscriptionFallback(notice));
            Ok(text)
        }
        Err(local_error) => Err(format!(
            "{}. The local model failed too: {}",
            error.trim_end_matches('.'),
            local_error
        )),
    }
}

/// Transcribes an uploaded file with the engine chosen in Engine settings:
/// the local model and Polza read WAV (the window converts MP3/Opus first),
/// the other cloud engines take the file as it is.
/// Returns the text and, when it is known, the length in seconds.
pub async fn transcribe_file(
    app: &AppHandle,
    settings: &Settings,
    name: &str,
    bytes: &[u8],
) -> Result<(String, f32), String> {
    let Some(format) = audio::format_for_file(name) else {
        return Err(format!(
            "'{}' isn't an audio file Typr can transcribe (.wav, .flac, .mp3, .m4a, .ogg, .opus, .webm)",
            name
        ));
    };
    if bytes.len() > MAX_FILE_BYTES {
        return Err(format!(
            "The file is too big ({} MB, the limit is {} MB)",
            bytes.len() / (1024 * 1024),
            MAX_FILE_BYTES / (1024 * 1024)
        ));
    }

    if settings.engine == Engine::Local {
        if format != AudioFormat::Wav {
            return Err(
                "The local model reads WAV files only: choose a cloud engine in Engine for other formats"
                    .to_string(),
            );
        }
        let samples = audio::decode_wav(bytes)?;
        if samples.is_empty() {
            return Err("The file holds no audio".to_string());
        }
        let duration = samples.len() as f32 / audio::TARGET_SAMPLE_RATE as f32;
        log::info!(
            "Uploaded file '{}': {:.1} s, transcribing locally with {}",
            name,
            duration,
            settings.local_model
        );
        let text = transcribe_local::transcribe(app, settings, &settings.local_model, samples).await?;
        transcribe_local::dictation_ended(app, settings);
        return Ok((text, duration));
    }

    if settings.engine == Engine::Polza && format != AudioFormat::Wav {
        return Err("Polza takes WAV files only".to_string());
    }
    log::info!(
        "Uploaded file '{}': transcribing with {} ({} KB {:?})",
        name,
        settings.engine.label(),
        bytes.len() / 1024,
        format
    );
    let encoded = EncodedAudio { bytes: bytes.to_vec(), format };
    let text = transcribe(settings, &encoded).await?;
    transcribe_local::dictation_ended(app, settings);
    Ok((text, 0.0))
}

/// Sends the packed recording to the chosen cloud engine.
async fn transcribe(settings: &Settings, audio: &EncodedAudio) -> Result<String, String> {
    let language = settings.language_hint();
    let keys = &settings.api_keys;
    match settings.engine {
        Engine::Groq => transcribe_groq::transcribe(&keys.groq, &settings.groq_model, language, audio).await,
        Engine::AssemblyAi => {
            transcribe_assemblyai::transcribe(&keys.assemblyai, &settings.assemblyai_model, language, audio).await
        }
        Engine::Polza => {
            transcribe_polza::transcribe(&keys.polza, &settings.polza_model, &settings.polza_provider, language, audio)
                .await
        }
        Engine::Local => Err("The local engine takes the samples, not a file".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Recorder, RecordingState};

    #[test]
    fn a_new_recorder_is_ready() {
        assert_eq!(Recorder::default().state(), RecordingState::Ready);
    }
}
