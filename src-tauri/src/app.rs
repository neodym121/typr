//! Application state, event broadcast, and Tokio runtime shared by the
//! backend and whichever UI drives it.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::history;
use crate::local::{DownloadProgress, LocalEngine};
use crate::logger::LogEntry;
use crate::recorder::{FallbackNotice, Recorder, RecordingState};
use crate::settings::{Engine, Settings};
use crate::updates::UpdateInfo;

/// Progress of an update being downloaded and installed.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateDownload {
    Downloading { downloaded: u64, total: Option<u64> },
    Installing,
    Failed(String),
}

/// Events emitted by the backend for the main window, tray, and listeners.
#[derive(Debug, Clone)]
pub enum AppEvent {
    RecordingState(RecordingState),
    RecordingError(String),
    TranscriptionFallback(FallbackNotice),
    HotkeyEnabled(bool),
    EngineChanged(Engine),
    UpdateAvailable(Option<UpdateInfo>),
    UpdateDownload(Option<UpdateDownload>),
    HistoryChanged(Vec<history::Entry>),
    LocalDownload(DownloadProgress),
    LocalChanged,
    LogEntry(LogEntry),
    /// Settings affecting the tray menu (language or engine) or last dictation changed.
    TrayChanged,
}

/// The text of the last dictation and the window it was pasted into, for
/// "Paste last dictation" in the tray. Kept in memory only.
#[derive(Debug, Clone)]
pub struct LastDictation {
    pub text: String,
    pub window: isize,
}

type Listener = Arc<dyn Fn(&AppEvent) + Send + Sync>;

struct AppInner {
    settings: Mutex<Settings>,
    config_dir: PathBuf,
    recorder: Recorder,
    local_engine: LocalEngine,
    ptt_held: AtomicBool,
    hotkey_enabled: AtomicBool,
    hotkeys_paused: AtomicBool,
    last_dictation: Mutex<Option<LastDictation>>,
    update: Mutex<Option<UpdateInfo>>,
    update_download: Mutex<Option<UpdateDownload>>,
    update_busy: AtomicBool,
    listeners: Mutex<Vec<(u64, Listener)>>,
    next_listener: AtomicU64,
}

/// Shared handle to Typr's core state and event bus.
#[derive(Clone)]
pub struct AppHandle {
    inner: Arc<AppInner>,
}

/// Non-owning handle stored in globals (`logger`, `LocalEngine`) so they don't
/// create reference cycles with `AppInner`.
#[derive(Clone)]
pub struct WeakAppHandle {
    inner: Weak<AppInner>,
}

impl WeakAppHandle {
    pub fn upgrade(&self) -> Option<AppHandle> {
        self.inner.upgrade().map(|inner| AppHandle { inner })
    }
}

/// Unsubscribes a listener when dropped.
pub struct EventSubscription {
    inner: Weak<AppInner>,
    id: u64,
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            let mut listeners = inner
                .listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            listeners.retain(|(id, _)| *id != self.id);
        }
    }
}

impl AppHandle {
    pub fn new(settings: Settings, config_dir: PathBuf, local_engine: LocalEngine) -> Self {
        Self {
            inner: Arc::new(AppInner {
                settings: Mutex::new(settings),
                config_dir,
                recorder: Recorder::default(),
                local_engine,
                ptt_held: AtomicBool::new(false),
                hotkey_enabled: AtomicBool::new(true),
                hotkeys_paused: AtomicBool::new(false),
                last_dictation: Mutex::new(None),
                update: Mutex::new(None),
                update_download: Mutex::new(None),
                update_busy: AtomicBool::new(false),
                listeners: Mutex::new(Vec::new()),
                next_listener: AtomicU64::new(1),
            }),
        }
    }

    pub fn downgrade(&self) -> WeakAppHandle {
        WeakAppHandle {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// A copy of the settings as they are now, to use without holding the lock.
    pub fn settings(&self) -> Settings {
        self.inner
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_settings(&self, settings: Settings) {
        *self
            .inner
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
    }

    pub fn config_dir(&self) -> &PathBuf {
        &self.inner.config_dir
    }

    pub fn recorder(&self) -> &Recorder {
        &self.inner.recorder
    }

    pub fn local_engine(&self) -> &LocalEngine {
        &self.inner.local_engine
    }

    pub fn is_ptt_held(&self) -> bool {
        self.inner.ptt_held.load(Ordering::SeqCst)
    }

    pub fn set_ptt_held(&self, held: bool) {
        self.inner.ptt_held.store(held, Ordering::SeqCst);
    }

    pub fn is_hotkey_enabled(&self) -> bool {
        self.inner.hotkey_enabled.load(Ordering::SeqCst)
    }

    pub fn set_hotkey_enabled_flag(&self, enabled: bool) {
        self.inner.hotkey_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn swap_hotkeys_paused(&self, paused: bool) -> bool {
        self.inner.hotkeys_paused.swap(paused, Ordering::SeqCst)
    }

    pub fn last_dictation(&self) -> Option<LastDictation> {
        self.inner
            .last_dictation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_last_dictation(&self, last: Option<LastDictation>) {
        *self
            .inner
            .last_dictation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = last;
    }

    pub fn update_info(&self) -> Option<UpdateInfo> {
        self.inner
            .update
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_update_info(&self, update: Option<UpdateInfo>) {
        *self
            .inner
            .update
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = update;
    }

    pub fn update_download(&self) -> Option<UpdateDownload> {
        self.inner
            .update_download
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_update_download(&self, state: Option<UpdateDownload>) {
        *self
            .inner
            .update_download
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
    }

    pub fn try_start_update(&self) -> bool {
        !self.inner.update_busy.swap(true, Ordering::SeqCst)
    }

    pub fn is_update_busy(&self) -> bool {
        self.inner.update_busy.load(Ordering::SeqCst)
    }

    pub fn finish_update(&self) {
        self.inner.update_busy.store(false, Ordering::SeqCst);
    }

    pub fn emit(&self, event: AppEvent) {
        let listeners: Vec<Listener> = {
            let guard = self
                .inner
                .listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.iter().map(|(_, cb)| cb.clone()).collect()
        };
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn subscribe(&self, listener: impl Fn(&AppEvent) + Send + Sync + 'static) -> EventSubscription {
        let id = self.inner.next_listener.fetch_add(1, Ordering::SeqCst);
        let mut guard = self
            .inner
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push((id, Arc::new(listener)));
        EventSubscription {
            inner: Arc::downgrade(&self.inner),
            id,
        }
    }
}

/// Shared multi-threaded Tokio runtime for background async work spawned from
/// sync Win32 hooks, timers, and UI callbacks.
static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

pub fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("typr-async")
            .build()
            .expect("failed to build Tokio runtime")
    })
}

pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(future)
    } else {
        runtime().spawn(future)
    }
}

pub fn spawn_blocking<F, R>(func: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(func)
    } else {
        runtime().spawn_blocking(func)
    }
}
