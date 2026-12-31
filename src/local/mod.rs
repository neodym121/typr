//! Local speech recognition with transcribe.cpp: models run on this
//! computer (on the GPU through Vulkan, or on the CPU), nothing is sent
//! anywhere.
//!
//! - `catalog`: the models and the runtime that can be downloaded
//! - `hardware`: whether this computer can use Vulkan
//! - `download` / `runtime`: verified downloads and the files on disk
//! - `ffi`: transcribe.dll, loaded at run time from the runtime folder
//!
//! [`LocalEngine`] keeps at most one model in memory. It loads it when a
//! dictation starts (while the user is still speaking) and frees it after
//! the delay chosen in Engine → Local. The runtime itself stays loaded once
//! used.

pub mod catalog;
pub mod download;
pub mod ffi;
pub mod hardware;
pub mod runtime;
pub mod tiny_catalog;
pub mod tiny_engine;
pub mod worker;

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use crate::app::{self, AppEvent, AppHandle, WeakAppHandle};

use catalog::{Backend, ModelSpec, MODELS, RUNTIME};
use download::{DownloadError, Expected};
use hardware::Hardware;
use runtime::Paths;
use tiny_catalog::{TinyHelperSpec, TinyPackSpec};
use tiny_engine::LoadedTiny;
use worker::{Worker, WorkerError};

use crate::settings::Engine;

/// Download progress, payload [`DownloadProgress`]
pub const DOWNLOAD_EVENT: &str = "local-download";
/// Something changed (installed, deleted, loaded, unloaded); the UI re-reads
/// `local_status`
pub const CHANGED_EVENT: &str = "local-changed";

const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// The components' download (models are "model:<id>")
const RUNTIME_KEY: &str = "runtime";
/// Maximum simultaneous TinyASR pack downloads
const MAX_TINY_CONCURRENT: usize = 3;

/// Local recognition works with the Windows x64 runtime only
pub fn is_supported() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
}

/// How long an idle model stays in memory; `None` keeps it loaded.
pub fn unload_delay(policy: &str) -> Option<Duration> {
    match policy {
        "immediate" => Some(Duration::ZERO),
        "30s" => Some(Duration::from_secs(30)),
        "5m" => Some(Duration::from_secs(5 * 60)),
        "10m" => Some(Duration::from_secs(10 * 60)),
        "never" => None,
        _ => Some(Duration::from_secs(5 * 60)),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn megabytes(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

struct LoadedModel {
    spec: &'static ModelSpec,
    /// The backend that was asked for (the model may have fallen back to the CPU)
    requested: Backend,
    worker: Worker,
}

enum ActiveModel {
    Gguf(LoadedModel),
    Tiny(Arc<LoadedTiny>),
}

/// The model in memory, as the UI shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedView {
    pub model: String,
    pub name: String,
    /// The backend it actually runs on, e.g. "Vulkan" or "CPU"
    pub backend: String,
    pub device: String,
    /// Why the requested GPU backend wasn't used, when it fell back to the CPU
    pub fallback: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    /// "model:<id>" or "runtime"
    pub key: String,
    /// "downloading" | "installing" | "done" | "error" | "cancelled"
    pub state: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
}

struct DownloadJob {
    cancel: AtomicBool,
    progress: Mutex<DownloadProgress>,
    last_emit: Mutex<Option<Instant>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendStatus {
    pub id: Backend,
    /// This computer has the hardware and driver for it
    pub available: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub size: u64,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TinyPackStatus {
    pub id: String,
    pub size: u64,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalStatus {
    pub supported: bool,
    pub models: Vec<ModelStatus>,
    pub tiny_packs: Vec<TinyPackStatus>,
    pub tiny_vad_installed: bool,
    pub tiny_lid_installed: bool,
    pub tiny_para_installed: bool,
    pub backends: Vec<BackendStatus>,
    pub recommended: Backend,
    pub runtime: RuntimeStatus,
    pub loaded: Option<LoadedView>,
    pub downloads: Vec<DownloadProgress>,
    pub folder: String,
}

#[derive(Clone)]
pub struct LocalEngine {
    inner: Arc<Inner>,
}

struct Inner {
    paths: Paths,
    app: OnceLock<WeakAppHandle>,
    hardware: OnceLock<Hardware>,
    /// Started as the recognition process (Typr's own executable)
    worker_exe: PathBuf,
    /// The model in memory (either GGUF worker or TinyASR), locked for the
    /// whole of a load or a run
    model: Mutex<Option<ActiveModel>>,
    /// Cached spoken language identifier for TinyASR multi-pack / multi-lang detection
    tiny_lid: Mutex<Option<tinyasr::lid::Model>>,
    /// Copy of `model` for the UI, readable while a load runs
    view: Mutex<Option<LoadedView>>,
    /// Bumped at every dictation; a pending unload fires only if unchanged
    generation: AtomicU64,
    /// Why the GPU's recognition process crashed: the CPU is used until the
    /// acceleration setting changes
    gpu_crash: Mutex<Option<String>>,
    downloads: Mutex<HashMap<String, Arc<DownloadJob>>>,
    /// Queued TinyASR pack ids waiting for one of the concurrent download slots
    tiny_queue: Mutex<VecDeque<String>>,
}

impl LocalEngine {
    pub fn new(paths: Paths) -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        Self::with_worker_exe(paths, exe)
    }

    /// `exe` runs the recognition process (`exe --local-recognition`)
    pub fn with_worker_exe(paths: Paths, exe: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner {
                paths,
                app: OnceLock::new(),
                hardware: OnceLock::new(),
                worker_exe: exe,
                model: Mutex::new(None),
                tiny_lid: Mutex::new(None),
                view: Mutex::new(None),
                generation: AtomicU64::new(0),
                gpu_crash: Mutex::new(None),
                downloads: Mutex::new(HashMap::new()),
                tiny_queue: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Lets the engine send events to the main window
    pub fn attach(&self, app: AppHandle) {
        let _ = self.inner.app.set(app.downgrade());
    }

    fn notify_changed(&self) {
        if let Some(app) = self.inner.app.get().and_then(|weak| weak.upgrade()) {
            app.emit(AppEvent::LocalChanged);
        }
    }

    pub fn hardware(&self) -> &Hardware {
        self.inner.hardware.get_or_init(Hardware::detect)
    }

    fn paths(&self) -> &Paths {
        &self.inner.paths
    }

    // ── Status ───────────────────────────────────────────

    pub fn status(&self) -> LocalStatus {
        let hardware = self.hardware();
        let paths = self.paths();

        let models = MODELS
            .iter()
            .map(|m| ModelStatus {
                id: m.id.to_string(),
                name: m.name.to_string(),
                size: m.size,
                installed: runtime::is_model_installed(paths, m),
            })
            .collect();

        let tiny_packs = tiny_catalog::PACKS
            .iter()
            .map(|p| TinyPackStatus {
                id: p.id.to_string(),
                size: p.size,
                installed: runtime::is_tiny_pack_installed(paths, p),
            })
            .collect();

        let backends = Backend::ALL
            .into_iter()
            .map(|backend| BackendStatus {
                id: backend,
                available: hardware.is_available(backend),
            })
            .collect();

        let downloads = lock(&self.inner.downloads)
            .values()
            .map(|job| lock(&job.progress).clone())
            .collect();

        LocalStatus {
            supported: is_supported(),
            models,
            tiny_packs,
            tiny_vad_installed: runtime::is_tiny_helper_installed(paths, &tiny_catalog::SILERO_VAD),
            tiny_lid_installed: runtime::is_tiny_helper_installed(paths, &tiny_catalog::TINYLID),
            tiny_para_installed: runtime::is_tiny_helper_installed(paths, &tiny_catalog::TINYPAR),
            backends,
            recommended: hardware.recommended(),
            runtime: RuntimeStatus {
                size: RUNTIME.size,
                installed: runtime::is_runtime_installed(paths),
            },
            loaded: lock(&self.inner.view).clone(),
            downloads,
            folder: paths.models().display().to_string(),
        }
    }

    // ── Model ────────────────────────────────────────────

    /// Makes `spec` the model in memory, on `backend`: starts a recognition
    /// process with it. The process falls back to the CPU itself when the
    /// GPU can't take the model; if it crashes on the GPU, a CPU one starts.
    fn ensure_model(&self, slot: &mut Option<ActiveModel>, spec: &'static ModelSpec, backend: Backend) -> Result<(), String> {
        if let Some(ActiveModel::Gguf(current)) = slot.as_ref() {
            if current.spec.id == spec.id && current.requested == backend {
                return Ok(());
            }
        }
        self.free_model(slot, "another model or backend was chosen");

        if !is_supported() {
            return Err("Local recognition is available on 64-bit Windows only".to_string());
        }
        if !runtime::is_model_installed(self.paths(), spec) {
            return Err(format!(
                "{} isn't downloaded yet. Download it in Engine → Local",
                spec.name
            ));
        }
        if !runtime::is_runtime_installed(self.paths()) {
            // They come with the first model; fetch them again if they went missing
            if let Err(e) = self.download_runtime() {
                log::debug!("Components not downloaded: {}", e);
            }
            return Err(
                "The local recognition components are being downloaded. Try again in a moment"
                    .to_string(),
            );
        }

        let started = Instant::now();
        let crash = if backend == Backend::Cpu {
            None
        } else {
            lock(&self.inner.gpu_crash).clone()
        };
        let worker = match crash {
            Some(reason) => self.start_on_cpu(spec, reason)?,
            None => match self.start_worker(spec, backend) {
                Err(WorkerError::Crashed(reason)) if backend != Backend::Cpu => {
                    log::error!("Loading {} on {} crashed: {}", spec.name, backend.label(), reason);
                    let reason = format!("{} crashed ({})", backend.label(), reason);
                    *lock(&self.inner.gpu_crash) = Some(reason.clone());
                    self.start_on_cpu(spec, reason)?
                }
                other => other.map_err(|e| e.message().to_string())?,
            },
        };
        let placement = worker.placement().clone();
        log::info!(
            "{} loaded on {} ({}) in {} ms",
            spec.name,
            placement.backend,
            placement.device,
            started.elapsed().as_millis()
        );
        *lock(&self.inner.view) = Some(LoadedView {
            model: spec.id.to_string(),
            name: spec.name.to_string(),
            backend: placement.backend,
            device: placement.device,
            fallback: placement.fallback,
        });
        *slot = Some(ActiveModel::Gguf(LoadedModel {
            spec,
            requested: backend,
            worker,
        }));
        self.notify_changed();
        Ok(())
    }

    fn ensure_tiny_pack(
        &self,
        slot: &mut Option<ActiveModel>,
        spec: &'static TinyPackSpec,
    ) -> Result<(), String> {
        if let Some(ActiveModel::Tiny(current)) = slot.as_ref() {
            if current.spec.id == spec.id {
                return Ok(());
            }
        }
        self.free_model(slot, "another TinyASR pack was chosen");

        let paths = self.paths();
        if !runtime::is_tiny_pack_installed(paths, spec) {
            return Err(format!(
                "TinyASR pack '{}' isn't downloaded yet. Download it in Engine → Local → TinyASR",
                spec.id
            ));
        }
        let vad_path = paths.tiny_helper_file(&tiny_catalog::SILERO_VAD);
        if !runtime::is_tiny_helper_installed(paths, &tiny_catalog::SILERO_VAD) {
            self.fetch_missing_tiny_helpers(false);
            return Err(
                "Silero VAD for TinyASR is being downloaded. Try again in a moment".to_string(),
            );
        }
        let para_path = runtime::is_tiny_helper_installed(paths, &tiny_catalog::TINYPAR)
            .then(|| paths.tiny_helper_file(&tiny_catalog::TINYPAR));
        let started = Instant::now();
        let loaded = LoadedTiny::load(
            spec,
            &paths.tiny_pack_file(spec),
            &vad_path,
            para_path.as_deref(),
        )?;
        log::info!(
            "TinyASR '{}' loaded on CPU in {} ms",
            spec.id,
            started.elapsed().as_millis()
        );
        *lock(&self.inner.view) = Some(LoadedView {
            model: tiny_catalog::model_key(spec.id),
            name: format!("TinyASR · {}", spec.id),
            backend: Backend::Cpu.label().to_string(),
            device: "CPU".to_string(),
            fallback: None,
        });
        *slot = Some(ActiveModel::Tiny(Arc::new(loaded)));
        self.notify_changed();
        Ok(())
    }

    fn ensure_tiny_lid(&self) -> Result<(), String> {
        let mut guard = lock(&self.inner.tiny_lid);
        if guard.is_some() {
            return Ok(());
        }
        let paths = self.paths();
        if !runtime::is_tiny_helper_installed(paths, &tiny_catalog::TINYLID)
            || !runtime::is_tiny_helper_installed(paths, &tiny_catalog::SILERO_VAD)
        {
            return Err("tinylid or Silero VAD is not downloaded".to_string());
        }
        let lid = tiny_engine::load_lid(
            &paths.tiny_helper_file(&tiny_catalog::TINYLID),
            &paths.tiny_helper_file(&tiny_catalog::SILERO_VAD),
        )?;
        *guard = Some(lid);
        Ok(())
    }

    fn installed_tiny_specs(&self) -> Vec<&'static TinyPackSpec> {
        let paths = self.paths();
        tiny_catalog::PACKS
            .iter()
            .filter(|p| runtime::is_tiny_pack_installed(paths, p))
            .collect()
    }

    fn start_worker(&self, spec: &ModelSpec, backend: Backend) -> Result<Worker, WorkerError> {
        Worker::start(
            &self.inner.worker_exe,
            &self.paths().runtime_dir(),
            &self.paths().model_file(spec),
            backend,
        )
    }

    /// A CPU process in place of a GPU one that crashed; the reason shows
    /// in the UI
    fn start_on_cpu(&self, spec: &ModelSpec, reason: String) -> Result<Worker, String> {
        let mut worker = self
            .start_worker(spec, Backend::Cpu)
            .map_err(|e| e.message().to_string())?;
        worker.set_fallback(reason);
        Ok(worker)
    }

    /// Ends the recognition process or drops the TinyASR pack, freeing memory.
    fn free_model(&self, slot: &mut Option<ActiveModel>, reason: &str) {
        let Some(current) = slot.take() else {
            return;
        };
        let label = match current {
            ActiveModel::Gguf(model) => {
                let name = model.spec.name.to_string();
                drop(model.worker);
                name
            }
            ActiveModel::Tiny(tiny) => format!("TinyASR '{}'", tiny.spec.id),
        };
        *lock(&self.inner.tiny_lid) = None;
        *lock(&self.inner.view) = None;
        log::info!("{} unloaded from memory ({})", label, reason);
        self.notify_changed();
    }

    fn model_for(choice: &str) -> &'static ModelSpec {
        catalog::model(choice)
            .or_else(|| catalog::model(catalog::DEFAULT_MODEL))
            .expect("the default model is in the catalog")
    }

    /// Loads the chosen model if needed. Blocking.
    fn prepare(&self, model: &str, backend_choice: &str, tiny_auto_detect: bool) -> Result<(), String> {
        if let Some(pack_id) = tiny_catalog::strip_prefix(model) {
            let installed = self.installed_tiny_specs();
            let chosen = tiny_catalog::pack(pack_id)
                .filter(|p| runtime::is_tiny_pack_installed(self.paths(), p))
                .or_else(|| installed.first().copied())
                .ok_or_else(|| {
                    format!(
                        "TinyASR pack '{}' isn't downloaded yet. Download it in Engine → Local → TinyASR",
                        pack_id
                    )
                })?;
            if tiny_auto_detect
                && (installed.len() >= 2 || chosen.codes.len() > 1)
                && runtime::is_tiny_helper_installed(self.paths(), &tiny_catalog::TINYLID)
            {
                let _ = self.ensure_tiny_lid();
            }
            let mut slot = lock(&self.inner.model);
            return self.ensure_tiny_pack(&mut slot, chosen);
        }
        let backend = self.hardware().resolve(backend_choice);
        let spec = Self::model_for(model);
        let mut slot = lock(&self.inner.model);
        self.ensure_model(&mut slot, spec, backend)
    }

    /// Picks and loads the TinyASR pack and language immediately when `tinylid`
    /// is not needed (single pack with single language, auto-detect off,
    /// matching explicit language hint, or `tinylid` missing). Returns
    /// `Ok(None)` when `tinylid` should inspect the first moment of speech.
    pub fn pick_tiny_eager(
        &self,
        model: &str,
        language: Option<&str>,
        auto_detect: bool,
    ) -> Result<Option<(Arc<LoadedTiny>, String)>, String> {
        let pack_id = tiny_catalog::strip_prefix(model)
            .ok_or_else(|| "TinyASR realtime requires a TinyASR model".to_string())?;
        let installed = self.installed_tiny_specs();
        if installed.is_empty() {
            return Err(format!(
                "TinyASR pack '{}' isn't downloaded yet. Download it in Engine → Local → TinyASR",
                pack_id
            ));
        }
        let preferred = tiny_catalog::pack(pack_id)
            .filter(|p| runtime::is_tiny_pack_installed(self.paths(), p))
            .unwrap_or(installed[0]);

        let hint_match = language.and_then(|hint| {
            let h = hint.trim().to_ascii_lowercase();
            let h_base = h.split(['-', '_']).next().unwrap_or(&h);
            preferred.codes.iter().copied().find(|code| {
                let c = code.to_ascii_lowercase();
                let c_base = c.split(['-', '_']).next().unwrap_or(&c);
                c == h || c_base == h_base
            })
        });
        let needs_lid = auto_detect
            && hint_match.is_none()
            && (installed.len() >= 2 || preferred.codes.len() > 1);
        if needs_lid {
            if runtime::is_tiny_helper_installed(self.paths(), &tiny_catalog::TINYLID) {
                return Ok(None);
            }
            self.fetch_missing_tiny_helpers(true);
        }

        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        let mut slot = lock(&self.inner.model);
        self.ensure_tiny_pack(&mut slot, preferred)?;
        let Some(ActiveModel::Tiny(loaded)) = slot.as_ref().map(|m| m) else {
            return Err("TinyASR pack failed to stay loaded".to_string());
        };
        let loaded = Arc::clone(loaded);
        let lang = match hint_match {
            Some(code) => code.to_string(),
            None => tiny_engine::choose_lang_in_pack(&loaded, None, language, &[]),
        };
        Ok(Some((loaded, lang)))
    }

    /// Runs `tinylid` on `samples` (when needed and ready), loads the chosen
    /// TinyASR pack, and returns `(pack, lang)`. When `allow_fallback` is
    /// false and `tinylid` finds no speech yet, returns `Ok(None)` so the
    /// caller can buffer slightly longer.
    pub fn load_tiny_for_realtime(
        &self,
        model: &str,
        language: Option<&str>,
        auto_detect: bool,
        samples: &[f32],
        allow_fallback: bool,
    ) -> Result<Option<(Arc<LoadedTiny>, String)>, String> {
        let pack_id = tiny_catalog::strip_prefix(model)
            .ok_or_else(|| "TinyASR realtime requires a TinyASR model".to_string())?;
        let installed = self.installed_tiny_specs();
        if installed.is_empty() {
            return Err(format!(
                "TinyASR pack '{}' isn't downloaded yet. Download it in Engine → Local → TinyASR",
                pack_id
            ));
        }
        let preferred = tiny_catalog::pack(pack_id)
            .filter(|p| runtime::is_tiny_pack_installed(self.paths(), p))
            .unwrap_or(installed[0]);

        let needs_lid = auto_detect && (installed.len() >= 2 || preferred.codes.len() > 1);
        let lid_ready = needs_lid && self.ensure_tiny_lid().is_ok();

        let (chosen_spec, forced_lang) = if lid_ready && installed.len() >= 2 {
            let guard = lock(&self.inner.tiny_lid);
            match guard.as_ref().and_then(|lid| tiny_engine::detect_pack_and_lang(lid, samples, &installed)) {
                Some((spec, code)) => (spec, Some(code)),
                None if !allow_fallback => return Ok(None),
                None => (preferred, None),
            }
        } else {
            (preferred, None)
        };

        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        let mut slot = lock(&self.inner.model);
        self.ensure_tiny_pack(&mut slot, chosen_spec)?;
        let Some(ActiveModel::Tiny(loaded)) = slot.as_ref() else {
            return Err("TinyASR pack failed to stay loaded".to_string());
        };
        let loaded = Arc::clone(loaded);
        let lang = match forced_lang {
            Some(code) => code,
            None => {
                let lid_guard = lock(&self.inner.tiny_lid);
                if lid_ready && !allow_fallback && loaded.models.langs().len() > 1 {
                    if let Some(lid) = lid_guard.as_ref() {
                        if let Some((detected, prob)) = lid.detect(samples, &loaded.models.langs()) {
                            log::info!(
                                "tinylid picked '{}' (p={:.2}) inside pack '{}'",
                                detected,
                                prob,
                                loaded.spec.id
                            );
                            return Ok(Some((loaded, detected)));
                        }
                        return Ok(None);
                    }
                }
                tiny_engine::choose_lang_in_pack(&loaded, lid_guard.as_ref(), language, samples)
            }
        };
        Ok(Some((loaded, lang)))
    }

    fn transcribe_tiny_blocking(
        &self,
        pack_id: &str,
        language: Option<&str>,
        auto_detect: bool,
        samples: &[f32],
    ) -> Result<String, String> {
        let installed = self.installed_tiny_specs();
        if installed.is_empty() {
            return Err(format!(
                "TinyASR pack '{}' isn't downloaded yet. Download it in Engine → Local → TinyASR",
                pack_id
            ));
        }
        let preferred = tiny_catalog::pack(pack_id)
            .filter(|p| runtime::is_tiny_pack_installed(self.paths(), p))
            .unwrap_or(installed[0]);

        let needs_lid = auto_detect && (installed.len() >= 2 || preferred.codes.len() > 1);
        if needs_lid && !runtime::is_tiny_helper_installed(self.paths(), &tiny_catalog::TINYLID) {
            self.fetch_missing_tiny_helpers(true);
        }
        let lid_ready = needs_lid && self.ensure_tiny_lid().is_ok();

        let (chosen_spec, forced_lang) = if lid_ready && installed.len() >= 2 {
            let guard = lock(&self.inner.tiny_lid);
            if let Some(lid) = guard.as_ref() {
                if let Some((spec, code)) = tiny_engine::detect_pack_and_lang(lid, samples, &installed) {
                    (spec, Some(code))
                } else {
                    (preferred, None)
                }
            } else {
                (preferred, None)
            }
        } else {
            (preferred, None)
        };

        let mut slot = lock(&self.inner.model);
        self.ensure_tiny_pack(&mut slot, chosen_spec)?;
        let Some(ActiveModel::Tiny(loaded)) = slot.as_ref() else {
            return Err("TinyASR pack failed to stay loaded".to_string());
        };
        let lang = match forced_lang {
            Some(code) => code,
            None => {
                let lid_guard = lock(&self.inner.tiny_lid);
                tiny_engine::choose_lang_in_pack(loaded, lid_guard.as_ref(), language, samples)
            }
        };
        log::info!(
            "TinyASR transcribing with '{}' (lang: {})",
            loaded.spec.id,
            lang
        );
        loaded.transcribe(&lang, samples)
    }

    fn transcribe_blocking(
        &self,
        model: &str,
        backend_choice: &str,
        language: Option<&str>,
        tiny_auto_detect: bool,
        samples: &[f32],
    ) -> Result<String, String> {
        if let Some(pack_id) = tiny_catalog::strip_prefix(model) {
            return self.transcribe_tiny_blocking(pack_id, language, tiny_auto_detect, samples);
        }
        let backend = self.hardware().resolve(backend_choice);
        let spec = Self::model_for(model);
        let mut slot = lock(&self.inner.model);
        self.ensure_model(&mut slot, spec, backend)?;

        let Some(ActiveModel::Gguf(current)) = slot.as_mut() else {
            return Err("Local model failed to stay loaded".to_string());
        };
        let result = current.worker.transcribe(samples, language);
        let placement = current.worker.placement().clone();
        match result {
            Ok(text) => {
                // The process may have moved the model to the CPU
                if let Some(view) = lock(&self.inner.view).as_mut() {
                    if view.backend != placement.backend || view.fallback != placement.fallback {
                        view.backend = placement.backend;
                        view.device = placement.device;
                        view.fallback = placement.fallback;
                        self.notify_changed();
                    }
                }
                Ok(text)
            }
            Err(WorkerError::Failed(message)) => Err(message),
            Err(WorkerError::Crashed(reason)) => {
                self.free_model(&mut slot, "the recognition process stopped");
                if placement.backend == Backend::Cpu.label() {
                    return Err(format!("Local recognition stopped unexpectedly: {}", reason));
                }
                log::error!(
                    "{} crashed during transcription: {}; retrying on the CPU",
                    placement.backend,
                    reason
                );
                *lock(&self.inner.gpu_crash) = Some(format!("{} crashed ({})", placement.backend, reason));
                self.ensure_model(&mut slot, spec, backend)?;
                let Some(ActiveModel::Gguf(current)) = slot.as_mut() else {
                    return Err("Local model failed to restart on CPU".to_string());
                };
                current.worker.transcribe(samples, language).map_err(|e| e.message().to_string())
            }
        }
    }

    /// Transcribes 16 kHz mono samples with `model`. `language` is a hint
    /// such as "ru"; `None` detects it.
    pub async fn transcribe(
        &self,
        model: &str,
        backend: &str,
        language: Option<&str>,
        tiny_auto_detect: bool,
        samples: Vec<f32>,
    ) -> Result<String, String> {
        let engine = self.clone();
        let model = model.to_string();
        let backend = backend.to_string();
        let language = language.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            engine.transcribe_blocking(
                &model,
                &backend,
                language.as_deref(),
                tiny_auto_detect,
                &samples,
            )
        })
        .await
        .map_err(|e| format!("Local recognition stopped unexpectedly: {}", e))?
    }

    /// A downloaded model that can stand in when a cloud engine fails:
    /// `preferred` if it is downloaded, else the first downloaded one.
    /// `None` when nothing local can run.
    pub fn fallback_model(&self, preferred: &str) -> Option<String> {
        let paths = self.paths();
        if let Some(pack_id) = tiny_catalog::strip_prefix(preferred) {
            if runtime::is_tiny_helper_installed(paths, &tiny_catalog::SILERO_VAD) {
                if let Some(spec) = tiny_catalog::pack(pack_id) {
                    if runtime::is_tiny_pack_installed(paths, spec) {
                        return Some(tiny_catalog::model_key(spec.id));
                    }
                }
            }
        }
        if is_supported() && runtime::is_runtime_installed(paths) {
            if let Some(spec) = catalog::model(preferred)
                .into_iter()
                .chain(MODELS.iter())
                .find(|spec| runtime::is_model_installed(paths, spec))
            {
                return Some(spec.id.to_string());
            }
        }
        if runtime::is_tiny_helper_installed(paths, &tiny_catalog::SILERO_VAD) {
            if let Some(spec) = tiny_catalog::PACKS
                .iter()
                .find(|p| runtime::is_tiny_pack_installed(paths, p))
            {
                return Some(tiny_catalog::model_key(spec.id));
            }
        }
        None
    }

    /// Whether a model is in memory now.
    pub fn is_loaded(&self) -> bool {
        lock(&self.inner.view).is_some()
    }

    /// A dictation started: load the model while the user speaks, so the
    /// transcription doesn't wait for it. Errors surface at transcription.
    pub fn preload(&self, model: &str, backend: &str, tiny_auto_detect: bool) {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        let engine = self.clone();
        let model = model.to_string();
        let backend = backend.to_string();
        app::spawn_blocking(move || {
            if let Err(e) = engine.prepare(&model, &backend, tiny_auto_detect) {
                log::debug!("Model not preloaded: {}", e);
            }
        });
    }

    /// A dictation ended (pasted, failed or cancelled): unload the model
    /// after the delay of `policy`.
    pub fn schedule_unload(&self, policy: &str) {
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(delay) = unload_delay(policy) else {
            return;
        };
        let engine = self.clone();
        app::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if engine.inner.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            let _ = tokio::task::spawn_blocking(move || {
                let mut slot = lock(&engine.inner.model);
                // A dictation may have started while waiting for the lock
                if engine.inner.generation.load(Ordering::SeqCst) == generation {
                    engine.free_model(&mut slot, "idle");
                }
            })
            .await;
        });
    }

    /// Frees the model now (in the background; waits for a running dictation).
    pub fn unload(&self, reason: &'static str) {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        let engine = self.clone();
        app::spawn_blocking(move || {
            let mut slot = lock(&engine.inner.model);
            engine.free_model(&mut slot, reason);
        });
    }

    /// Settings were saved: drop a model that is no longer wanted and
    /// restart the unload timer under a new delay.
    pub fn settings_changed(&self, old: &crate::settings::Settings, new: &crate::settings::Settings) {
        let was_local = old.engine == Engine::Local;
        let is_local = new.engine == Engine::Local;
        if old.local_backend != new.local_backend {
            // A new choice gets a fresh try on the GPU
            *lock(&self.inner.gpu_crash) = None;
        }
        if was_local && !is_local {
            self.unload("another engine was chosen");
        } else if old.local_model != new.local_model || old.local_backend != new.local_backend {
            self.unload("another model or backend was chosen");
        } else if is_local && old.local_unload != new.local_unload {
            self.schedule_unload(&new.local_unload);
        }
        if !old.tiny_auto_detect && new.tiny_auto_detect && !self.installed_tiny_specs().is_empty() {
            self.fetch_missing_tiny_helpers(true);
        }
    }

    // ── Downloads ────────────────────────────────────────

    fn start_job(&self, key: &str) -> Result<Arc<DownloadJob>, String> {
        let mut downloads = lock(&self.inner.downloads);
        if downloads.contains_key(key) {
            return Err("This download is already running".to_string());
        }
        let job = Arc::new(DownloadJob {
            cancel: AtomicBool::new(false),
            progress: Mutex::new(DownloadProgress {
                key: key.to_string(),
                state: "downloading".to_string(),
                downloaded: 0,
                total: None,
                error: None,
            }),
            last_emit: Mutex::new(None),
        });
        downloads.insert(key.to_string(), job.clone());
        drop(downloads);
        self.emit_progress(&job, true);
        Ok(job)
    }

    fn emit_progress(&self, job: &DownloadJob, force: bool) {
        {
            let mut last = lock(&job.last_emit);
            if !force && last.map_or(false, |t| t.elapsed() < PROGRESS_INTERVAL) {
                return;
            }
            *last = Some(Instant::now());
        }
        let progress = lock(&job.progress).clone();
        if let Some(app) = self.inner.app.get().and_then(|weak| weak.upgrade()) {
            app.emit(AppEvent::LocalDownload(progress));
        }
    }

    fn report(&self, job: &DownloadJob, downloaded: u64, total: u64) {
        {
            let mut progress = lock(&job.progress);
            progress.downloaded = downloaded;
            progress.total = Some(total);
        }
        self.emit_progress(job, total == downloaded);
    }

    fn set_state(&self, job: &DownloadJob, state: &str, error: Option<String>) {
        {
            let mut progress = lock(&job.progress);
            progress.state = state.to_string();
            progress.error = error;
        }
        self.emit_progress(job, true);
    }

    fn finish_job(&self, key: &str, job: &DownloadJob, result: Result<(), DownloadError>) {
        match result {
            Ok(()) => {
                log::info!("Download '{}' finished", key);
                self.set_state(job, "done", None);
            }
            Err(DownloadError::Cancelled) => {
                log::info!("Download '{}' cancelled", key);
                self.set_state(job, "cancelled", None);
            }
            Err(DownloadError::Failed(e)) => {
                log::error!("Download '{}' failed: {}", key, e);
                self.set_state(job, "error", Some(e));
            }
        }
        lock(&self.inner.downloads).remove(key);
        self.notify_changed();
        if key.starts_with(tiny_catalog::TINY_PREFIX) {
            self.drain_tiny_queue();
        }
    }

    pub fn cancel_download(&self, key: &str) {
        if let Some(pack_id) = tiny_catalog::strip_prefix(key) {
            let mut queue = lock(&self.inner.tiny_queue);
            if let Some(pos) = queue.iter().position(|id| id == pack_id) {
                queue.remove(pos);
                drop(queue);
                lock(&self.inner.downloads).remove(key);
                self.notify_changed();
                return;
            }
        }
        if let Some(job) = lock(&self.inner.downloads).get(key) {
            job.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn cancel_all_tiny_downloads(&self) {
        let queued: Vec<String> = lock(&self.inner.tiny_queue).drain(..).collect();
        let mut downloads = lock(&self.inner.downloads);
        for id in queued {
            downloads.remove(&tiny_catalog::model_key(&id));
        }
        for (key, job) in downloads.iter() {
            if key.starts_with(tiny_catalog::TINY_PREFIX)
                || key.starts_with("tiny-helper:")
            {
                job.cancel.store(true, Ordering::SeqCst);
            }
        }
        drop(downloads);
        self.notify_changed();
    }

    pub fn download_model(&self, id: &str) -> Result<(), String> {
        let spec = catalog::model(id).ok_or_else(|| format!("Unknown model: {}", id))?;
        if runtime::is_model_installed(self.paths(), spec) {
            return Ok(());
        }
        let key = format!("model:{}", spec.id);
        let job = self.start_job(&key)?;
        log::info!("Downloading {} ({} MB)", spec.name, megabytes(spec.size));
        // The components come with the model: it can't run without them
        self.fetch_missing_runtime();
        let engine = self.clone();
        app::spawn(async move {
            let result = engine.fetch_model(&job, spec).await;
            engine.finish_job(&key, &job, result);
        });
        Ok(())
    }

    async fn fetch_model(&self, job: &DownloadJob, spec: &'static ModelSpec) -> Result<(), DownloadError> {
        let client = download::client()?;
        let target = self.paths().model_file(spec);
        let part = runtime::part_path(&target);
        let expected = Expected {
            size: spec.size,
            sha256: spec.sha256,
        };
        let result = download::fetch(&client, &spec.url(), &part, &expected, &job.cancel, |done, total| {
            self.report(job, done, total)
        })
        .await;
        if result == Err(DownloadError::Cancelled) {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result?;
        tokio::fs::rename(&part, &target)
            .await
            .map_err(|e| format!("Failed to save {}: {}", target.display(), e))?;
        Ok(())
    }

    /// Parakeet TDT 0.6B v3 is Parakeet Ultra now: removes the old model's
    /// download if it's there, silently. The caller then downloads the new
    /// model. Returns whether the old model was there.
    pub fn remove_retired_model(&self) -> bool {
        let path = self.paths().models().join(catalog::RETIRED_MODEL_FILE);
        if !path.exists() {
            return false;
        }
        if let Err(e) = std::fs::remove_file(&path) {
            log::warn!("The old model {} couldn't be removed: {}", path.display(), e);
            return false;
        }
        let _ = std::fs::remove_file(runtime::part_path(&path));
        log::info!("The old Parakeet model was removed; downloading Parakeet Ultra instead");
        self.notify_changed();
        true
    }

    /// At start: a downloaded model never stays without the components
    /// (they can't be deleted; a failed or cancelled download is retried).
    pub fn restore_runtime(&self) {
        if MODELS.iter().any(|m| runtime::is_model_installed(self.paths(), m)) {
            self.fetch_missing_runtime();
        }
        if !self.installed_tiny_specs().is_empty() {
            self.fetch_missing_tiny_helpers(false);
        }
    }

    /// Starts downloading any missing TinyASR helper (`silero_vad` always,
    /// `tinypar` always, `tinylid` when `include_lid` is true).
    pub fn fetch_missing_tiny_helpers(&self, include_lid: bool) {
        let helpers: Vec<&'static TinyHelperSpec> = if include_lid {
            vec![
                &tiny_catalog::SILERO_VAD,
                &tiny_catalog::TINYPAR,
                &tiny_catalog::TINYLID,
            ]
        } else {
            vec![&tiny_catalog::SILERO_VAD, &tiny_catalog::TINYPAR]
        };
        for spec in helpers {
            if runtime::is_tiny_helper_installed(self.paths(), spec) {
                continue;
            }
            let key = format!("tiny-helper:{}", spec.id);
            if lock(&self.inner.downloads).contains_key(&key) {
                continue;
            }
            if let Ok(job) = self.start_job(&key) {
                log::info!("Downloading TinyASR helper {}", spec.file);
                let engine = self.clone();
                app::spawn(async move {
                    let result = engine.fetch_tiny_helper(&job, spec).await;
                    engine.finish_job(&key, &job, result);
                });
            }
        }
    }

    async fn fetch_tiny_helper(
        &self,
        job: &DownloadJob,
        spec: &'static TinyHelperSpec,
    ) -> Result<(), DownloadError> {
        let client = download::client()?;
        let gz = self.paths().tiny_download_file(spec.file);
        let part = runtime::part_path(&gz);
        let expected = Expected {
            size: spec.size,
            sha256: spec.sha256,
        };
        let result = download::fetch(&client, &spec.url(), &part, &expected, &job.cancel, |done, total| {
            self.report(job, done, total)
        })
        .await;
        if result == Err(DownloadError::Cancelled) {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result?;
        tokio::fs::rename(&part, &gz)
            .await
            .map_err(|e| format!("Failed to save {}: {}", gz.display(), e))?;
        self.set_state(job, "installing", None);
        let dest = self.paths().tiny_helper_file(spec);
        let gz_clone = gz.clone();
        let unpacked = tokio::task::spawn_blocking(move || runtime::unpack_gz_atomic(&gz_clone, &dest))
            .await
            .map_err(|e| format!("Unpack stopped unexpectedly: {}", e))?;
        let _ = tokio::fs::remove_file(&gz).await;
        unpacked?;
        Ok(())
    }

    fn active_tiny_downloads(&self) -> usize {
        let queue_len = lock(&self.inner.tiny_queue).len();
        let total = lock(&self.inner.downloads)
            .keys()
            .filter(|k| k.starts_with(tiny_catalog::TINY_PREFIX))
            .count();
        total.saturating_sub(queue_len)
    }

    fn spawn_tiny_pack(&self, spec: &'static TinyPackSpec, job: Arc<DownloadJob>) {
        log::info!(
            "Downloading TinyASR pack '{}' ({:.1} MB)",
            spec.id,
            spec.size as f64 / (1024.0 * 1024.0)
        );
        let key = tiny_catalog::model_key(spec.id);
        let engine = self.clone();
        app::spawn(async move {
            let result = engine.fetch_tiny_pack(&job, spec).await;
            engine.finish_job(&key, &job, result);
        });
    }

    fn drain_tiny_queue(&self) {
        loop {
            if self.active_tiny_downloads() >= MAX_TINY_CONCURRENT {
                return;
            }
            let next_id = lock(&self.inner.tiny_queue).pop_front();
            let Some(id) = next_id else {
                return;
            };
            let Some(spec) = tiny_catalog::pack(&id) else {
                lock(&self.inner.downloads).remove(&tiny_catalog::model_key(&id));
                continue;
            };
            if runtime::is_tiny_pack_installed(self.paths(), spec) {
                lock(&self.inner.downloads).remove(&tiny_catalog::model_key(&id));
                self.notify_changed();
                continue;
            }
            let key = tiny_catalog::model_key(&id);
            let job = lock(&self.inner.downloads).get(&key).cloned();
            if let Some(job) = job {
                self.spawn_tiny_pack(spec, job);
            }
        }
    }

    pub fn download_tiny_pack(&self, id: &str, include_lid: bool) -> Result<(), String> {
        let spec = tiny_catalog::pack(id).ok_or_else(|| format!("Unknown TinyASR pack: {}", id))?;
        if runtime::is_tiny_pack_installed(self.paths(), spec) {
            return Ok(());
        }
        let key = tiny_catalog::model_key(spec.id);
        let job = self.start_job(&key)?;
        self.fetch_missing_tiny_helpers(include_lid);
        if self.active_tiny_downloads() <= MAX_TINY_CONCURRENT {
            self.spawn_tiny_pack(spec, job);
        } else {
            lock(&self.inner.tiny_queue).push_back(spec.id.to_string());
        }
        Ok(())
    }

    pub fn download_tiny_packs(&self, ids: &[String], include_lid: bool) {
        let mut added = false;
        for id in ids {
            let Some(spec) = tiny_catalog::pack(id) else {
                continue;
            };
            if runtime::is_tiny_pack_installed(self.paths(), spec) {
                continue;
            }
            let key = tiny_catalog::model_key(spec.id);
            let mut downloads = lock(&self.inner.downloads);
            if downloads.contains_key(&key) {
                continue;
            }
            let job = Arc::new(DownloadJob {
                cancel: AtomicBool::new(false),
                progress: Mutex::new(DownloadProgress {
                    key: key.clone(),
                    state: "downloading".to_string(),
                    downloaded: 0,
                    total: Some(spec.size),
                    error: None,
                }),
                last_emit: Mutex::new(None),
            });
            downloads.insert(key, job.clone());
            drop(downloads);
            lock(&self.inner.tiny_queue).push_back(spec.id.to_string());
            self.emit_progress(&job, true);
            added = true;
        }
        if added {
            self.fetch_missing_tiny_helpers(include_lid);
            self.drain_tiny_queue();
        }
    }

    async fn fetch_tiny_pack(
        &self,
        job: &DownloadJob,
        spec: &'static TinyPackSpec,
    ) -> Result<(), DownloadError> {
        let client = download::client()?;
        let gz = self.paths().tiny_download_file(spec.file);
        let part = runtime::part_path(&gz);
        let expected = Expected {
            size: spec.size,
            sha256: spec.sha256,
        };
        let result = download::fetch(&client, &spec.url(), &part, &expected, &job.cancel, |done, total| {
            self.report(job, done, total)
        })
        .await;
        if result == Err(DownloadError::Cancelled) {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result?;
        tokio::fs::rename(&part, &gz)
            .await
            .map_err(|e| format!("Failed to save {}: {}", gz.display(), e))?;
        self.set_state(job, "installing", None);
        let dest = self.paths().tiny_pack_file(spec);
        let gz_clone = gz.clone();
        let unpacked = tokio::task::spawn_blocking(move || runtime::unpack_gz_atomic(&gz_clone, &dest))
            .await
            .map_err(|e| format!("Unpack stopped unexpectedly: {}", e))?;
        let _ = tokio::fs::remove_file(&gz).await;
        unpacked?;
        Ok(())
    }

    pub fn delete_tiny_pack(&self, id: &str) -> Result<(), String> {
        let spec = tiny_catalog::pack(id).ok_or_else(|| format!("Unknown TinyASR pack: {}", id))?;
        {
            let mut slot = lock(&self.inner.model);
            if matches!(slot.as_ref(), Some(ActiveModel::Tiny(t)) if t.spec.id == spec.id) {
                self.free_model(&mut slot, "the TinyASR pack was deleted");
            }
        }
        let path = self.paths().tiny_pack_file(spec);
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("Failed to delete {}: {}", path.display(), e))?;
        }
        let gz = self.paths().tiny_download_file(spec.file);
        let _ = std::fs::remove_file(&gz);
        let _ = std::fs::remove_file(runtime::part_path(&gz));
        log::info!("TinyASR pack '{}' deleted", spec.id);
        self.notify_changed();
        Ok(())
    }

    pub fn delete_tiny_packs(&self, ids: &[String]) -> Result<(), String> {
        for id in ids {
            self.delete_tiny_pack(id)?;
        }
        Ok(())
    }

    /// Starts downloading the components unless they are there or on the way.
    fn fetch_missing_runtime(&self) {
        if !is_supported()
            || runtime::is_runtime_installed(self.paths())
            || lock(&self.inner.downloads).contains_key(RUNTIME_KEY)
        {
            return;
        }
        if let Err(e) = self.download_runtime() {
            log::warn!("The local recognition components didn't start downloading: {}", e);
        }
    }

    pub fn download_runtime(&self) -> Result<(), String> {
        if !is_supported() {
            return Err("Local recognition is available on 64-bit Windows only".to_string());
        }
        if runtime::is_runtime_installed(self.paths()) {
            return Ok(());
        }
        let key = RUNTIME_KEY;
        let job = self.start_job(key)?;
        log::info!("Downloading the transcribe.cpp runtime ({} MB)", megabytes(RUNTIME.size));
        let engine = self.clone();
        app::spawn(async move {
            let result = engine.fetch_runtime(&job).await;
            engine.finish_job(key, &job, result);
        });
        Ok(())
    }

    async fn fetch_runtime(&self, job: &DownloadJob) -> Result<(), DownloadError> {
        let client = download::client()?;
        let target = self.paths().runtime_download();
        let part = runtime::part_path(&target);
        let expected = Expected {
            size: RUNTIME.size,
            sha256: RUNTIME.sha256,
        };
        let result = download::fetch(&client, RUNTIME.url, &part, &expected, &job.cancel, |done, total| {
            self.report(job, done, total)
        })
        .await;
        if result == Err(DownloadError::Cancelled) {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result?;
        tokio::fs::rename(&part, &target)
            .await
            .map_err(|e| format!("Failed to save {}: {}", target.display(), e))?;

        self.set_state(job, "installing", None);
        let paths = self.paths().clone();
        let archive = target.clone();
        let installed = tokio::task::spawn_blocking(move || runtime::install_runtime(&paths, &archive))
            .await
            .map_err(|e| format!("Install stopped unexpectedly: {}", e))?;
        let _ = tokio::fs::remove_file(&target).await;
        installed?;
        Ok(())
    }

    pub fn delete_model(&self, id: &str) -> Result<(), String> {
        let spec = catalog::model(id).ok_or_else(|| format!("Unknown model: {}", id))?;
        {
            let mut slot = lock(&self.inner.model);
            if matches!(slot.as_ref(), Some(ActiveModel::Gguf(m)) if m.spec.id == spec.id) {
                self.free_model(&mut slot, "the model was deleted");
            }
        }
        let path = self.paths().model_file(spec);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("Failed to delete {}: {}", path.display(), e))?;
        }
        let _ = std::fs::remove_file(runtime::part_path(&path));
        log::info!("{} deleted", spec.name);
        self.notify_changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unload_delay() {
        assert_eq!(unload_delay("immediate"), Some(Duration::ZERO));
        assert_eq!(unload_delay("30s"), Some(Duration::from_secs(30)));
        assert_eq!(unload_delay("10m"), Some(Duration::from_secs(600)));
        assert_eq!(unload_delay("never"), None);
        assert_eq!(unload_delay("unknown"), Some(Duration::from_secs(300)));
    }

    #[test]
    fn test_retired_model_is_removed_once() {
        let root = std::env::temp_dir().join("typr_test_retired_model");
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::new(root.clone());
        std::fs::create_dir_all(paths.models()).unwrap();
        let old = paths.models().join(catalog::RETIRED_MODEL_FILE);
        std::fs::write(&old, b"old model").unwrap();
        std::fs::write(runtime::part_path(&old), b"partial").unwrap();
        let engine = LocalEngine::new(Paths::new(root.clone()));
        assert!(engine.remove_retired_model());
        assert!(!old.exists());
        assert!(!runtime::part_path(&old).exists());
        assert!(!engine.remove_retired_model());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_status_of_an_empty_install() {
        let root = std::env::temp_dir().join("typr_test_local_status");
        let _ = std::fs::remove_dir_all(&root);
        let engine = LocalEngine::new(Paths::new(root.clone()));
        let status = engine.status();
        assert_eq!(status.models.len(), MODELS.len());
        assert!(status.models.iter().all(|m| !m.installed));
        assert!(!status.runtime.installed);
        assert_eq!(status.runtime.size, RUNTIME.size);
        assert!(status.loaded.is_none());
        assert_eq!(status.backends.len(), 2);
        let cpu = status.backends.iter().find(|b| b.id == Backend::Cpu).unwrap();
        assert!(cpu.available);
    }

    #[test]
    fn test_no_fallback_without_a_downloaded_model() {
        let root = std::env::temp_dir().join("typr_test_local_fallback");
        let _ = std::fs::remove_dir_all(&root);
        let engine = LocalEngine::new(Paths::new(root));
        assert_eq!(engine.fallback_model(catalog::DEFAULT_MODEL), None);
        assert!(!engine.is_loaded());
    }

    #[test]
    fn test_transcribing_without_downloads_explains_what_is_missing() {
        let root = std::env::temp_dir().join("typr_test_local_missing");
        let _ = std::fs::remove_dir_all(&root);
        let engine = LocalEngine::new(Paths::new(root));
        let error = engine
            .transcribe_blocking(catalog::DEFAULT_MODEL, "cpu", None, true, &[0.0; 16000])
            .unwrap_err();
        if is_supported() {
            assert!(error.contains("isn't downloaded yet"), "{}", error);
        }
    }

    #[test]
    fn test_tiny_status_and_missing_error() {
        let root = std::env::temp_dir().join("typr_test_tiny_status");
        let _ = std::fs::remove_dir_all(&root);
        let engine = LocalEngine::new(Paths::new(root.clone()));
        let status = engine.status();
        assert_eq!(status.tiny_packs.len(), 38);
        assert!(status.tiny_packs.iter().all(|p| !p.installed));
        let err = engine
            .transcribe_blocking("tiny:en-ru-uk", "cpu", None, true, &[0.0; 16000])
            .unwrap_err();
        assert!(err.contains("isn't downloaded yet"), "{}", err);
        let _ = std::fs::remove_dir_all(&root);
    }
}
