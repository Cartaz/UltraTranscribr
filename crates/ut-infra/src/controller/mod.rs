//! Application controller: owns every long-running activity and their mutual exclusion.

mod archive;
mod dictation;
mod file;
mod live;
mod meeting;
mod meeting_batch;
mod models;
#[cfg(test)]
mod test_support;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use suite_platform::LogBuffer;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;
use ut_core::constants::AsrModel;
use ut_core::settings::Settings;

use crate::asr::{AsrBackend, AsrError, AsrUser, LaunchRequest};
use crate::asr_models::AsrModelManager;
use crate::audio::{
    AudioInventory, cleanup_stale_routes, query_audio_inventory, run_audio_diagnostics,
};
use crate::gpu_guard::IntelArcGpuGuard;
use crate::history_store::TranscriptHistoryStore;
use crate::meeting_store::MeetingStore;
use crate::paths::AppPaths;
use crate::player::NativeAudioPlayer;
use crate::settings_store::{DictationMetricsStore, DictationPortalStateStore, SettingsStore};

pub use dictation::{DictationEvent, DictationEvents};
pub use file::{FileJob, FileRequest, FileSnapshot};
pub use live::LiveSessionSnapshot;
pub use meeting::{MeetingRuntimeSnapshot, MeetingSourceSpec, validate_speakers};
pub use meeting_batch::{MeetingBatchEntry, MeetingBatchJob};
pub use models::ModelOperation;

pub(crate) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct AppController {
    pub paths: AppPaths,
    pub project_root: PathBuf,
    pub settings_store: SettingsStore,
    pub portal_state_store: DictationPortalStateStore,
    pub metrics_store: DictationMetricsStore,
    pub history: Arc<TranscriptHistoryStore>,
    pub meetings: Arc<MeetingStore>,
    pub asr_models: Arc<AsrModelManager>,
    pub asr: Arc<AsrBackend>,
    pub gpu_guard: IntelArcGpuGuard,
    pub player: Arc<NativeAudioPlayer>,
    pub log_buffer: LogBuffer,

    settings: Mutex<Settings>,
    backend_status: Mutex<String>,
    /// Held while the CrispASR server starts.
    backend_start: tokio::sync::Mutex<()>,
    /// Held while Nano is loaded in the background, which any other activity interrupts.
    preload: tokio::sync::Mutex<()>,
    nano_load: Mutex<Option<CancellationToken>>,
    notifications: Mutex<VecDeque<String>>,
    shutting_down: AtomicBool,
    live: Mutex<Vec<Arc<live::LiveSession>>>,
    file: Mutex<file::FileState>,
    meeting: Mutex<meeting::MeetingState>,
    meeting_batch: Mutex<Vec<MeetingBatchJob>>,
    models: Mutex<models::ModelsState>,
    dictation: Mutex<Option<dictation::DictationHandle>>,
    /// Open until the startup cleanup of stale virtual sinks has run.
    stale_routes: StartupGate,
}

/// Lets work wait for a one-off startup step that runs on a background thread.
#[derive(Default)]
struct StartupGate {
    done: Mutex<bool>,
    changed: Condvar,
}

impl StartupGate {
    fn open(&self) {
        *locked(&self.done) = true;
        self.changed.notify_all();
    }

    /// Returns whether the step finished within `timeout`; gives up early once `cancel` fires.
    fn wait(&self, timeout: Duration, cancel: &CancellationToken) -> bool {
        let deadline = Instant::now() + timeout;
        let mut done = locked(&self.done);
        while !*done && !cancel.is_cancelled() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            done = self
                .changed
                .wait_timeout(done, left.min(Duration::from_millis(50)))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        *done
    }
}

/// Opens a [`StartupGate`] when dropped, including during a panic unwind.
struct GateOpener<'a>(&'a StartupGate);

impl Drop for GateOpener<'_> {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// Bounds how long a new stream route waits for the startup cleanup.
const STALE_ROUTES_WAIT: Duration = Duration::from_secs(5);
/// How long the engine stays idle before Nano replaces the full model.
const NANO_RESTORE_DELAY: Duration = Duration::from_secs(5);
const NANO_POLL: Duration = Duration::from_secs(1);
const NANO_RETRY_MIN: Duration = Duration::from_secs(30);
const NANO_RETRY_MAX: Duration = Duration::from_secs(600);
const IN_USE_RETRIES: u32 = 10;
const IN_USE_RETRY_DELAY: Duration = Duration::from_millis(200);

impl AppController {
    pub fn new(paths: AppPaths, project_root: PathBuf) -> Arc<Self> {
        let settings = SettingsStore::new(paths.settings_path.clone()).load();
        let asr = AsrBackend::new(
            project_root.clone(),
            paths.cache_dir.join("logs"),
            settings.clone(),
        );
        Self::with_backend(paths, project_root, asr)
    }

    /// Builds the controller around an explicit backend (integration tests use a fake server).
    pub fn with_backend(paths: AppPaths, project_root: PathBuf, asr: AsrBackend) -> Arc<Self> {
        let _ = paths.ensure_dirs();
        let settings_store = SettingsStore::new(paths.settings_path.clone());
        let settings = settings_store.load();
        let history = Arc::new(TranscriptHistoryStore::new(paths.transcripts_dir.clone()));
        let meetings = Arc::new(MeetingStore::new(
            Arc::clone(&history),
            paths.meetings_dir.clone(),
            paths.recordings_dir.clone(),
        ));
        let meeting_models = crate::xpu_worker::inspect_meeting_models_status(
            &project_root,
            &paths.meeting_models_dir,
        );
        let log_buffer = LogBuffer::new(400);
        log_buffer.info(format!(
            "Avvio UltraTranscribr {} (SYCL) — Nano precaricato={}, lang={}, source={}",
            ut_core::constants::AppMeta::VERSION,
            settings.preload_nano,
            settings.language,
            settings.audio_source
        ));

        let controller = Arc::new(Self {
            settings_store,
            portal_state_store: DictationPortalStateStore::new(
                paths.dictation_portal_state_path.clone(),
            ),
            metrics_store: DictationMetricsStore::new(paths.dictation_metrics_path.clone()),
            asr_models: Arc::new(AsrModelManager::new(paths.models_dir.clone())),
            asr: Arc::new(asr),
            gpu_guard: IntelArcGpuGuard::new(),
            player: Arc::new(NativeAudioPlayer::new()),
            settings: Mutex::new(settings),
            backend_status: Mutex::new(String::new()),
            backend_start: tokio::sync::Mutex::new(()),
            preload: tokio::sync::Mutex::new(()),
            nano_load: Mutex::new(None),
            notifications: Mutex::new(VecDeque::new()),
            shutting_down: AtomicBool::new(false),
            live: Mutex::new(Vec::new()),
            file: Mutex::new(file::FileState::default()),
            meeting: Mutex::new(meeting::MeetingState::default()),
            meeting_batch: Mutex::new(Vec::new()),
            models: Mutex::new(models::ModelsState::new(meeting_models)),
            dictation: Mutex::new(None),
            stale_routes: StartupGate::default(),
            history,
            meetings,
            log_buffer,
            paths,
            project_root,
        });
        controller.startup_hygiene();
        controller
    }

    /// Cleanup that must not delay the first window. The caller holds the single-instance lock.
    fn startup_hygiene(self: &Arc<Self>) {
        let _ = self
            .history
            .migrate_legacy_session_names(&self.paths.data_dir.join("session-names.json"));
        // Unloads every sink of ours, so new routes wait for it (`open_source`).
        let controller = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("ut-audio-cleanup".to_string())
            .spawn(move || {
                // Opens the gate even if the cleanup panics, or every route would time out.
                let gate = GateOpener(&controller.stale_routes);
                let cleaned = cleanup_stale_routes(&controller.paths.audio_routes_path);
                drop(gate);
                if cleaned > 0 {
                    controller
                        .log_buffer
                        .info(format!("Ripuliti {cleaned} sink virtuali obsoleti"));
                }
            });
        if let Err(e) = spawned {
            self.stale_routes.open();
            tracing::error!("Pulizia dei sink virtuali non eseguita: {e}");
        }
        let controller = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("ut-startup-recovery".to_string())
            .spawn(move || {
                controller.recover_orphaned_recordings();
                controller.prune_archives();
                // The meeting page shows a missing 2B before the first manual refresh.
                controller.refresh_meeting_models_status();
            });
        if let Err(e) = spawned {
            tracing::error!("Recupero all'avvio non eseguito: {e}");
        }
    }

    // ---- Settings ----

    pub fn settings(&self) -> Settings {
        locked(&self.settings).clone()
    }

    pub fn save_settings(&self, new_settings: Settings) -> Result<Settings, String> {
        let mut candidate = new_settings.validate().map_err(|e| e.0)?;
        let old = self.settings();
        let backend_changed = old.backend_restart_required(&candidate);
        if backend_changed {
            if self.active_live_count() > 0 || self.is_file_busy() || self.is_dictating() {
                return Err(
                    "Ferma le trascrizioni attive prima di modificare il backend.".to_string(),
                );
            }
            // A server still loading would come up with the old settings.
            if !self.asr.stop_unused()? {
                return Err(
                    "Attendi il caricamento del modello prima di modificare il backend."
                        .to_string(),
                );
            }
            self.asr.reconfigure(candidate.clone())?;
        }
        {
            let mut current = locked(&self.settings);
            // Geometry is saved on its own as the window moves, also while the engine was
            // stopping: never roll it back from a stale draft.
            candidate.window_x = current.window_x;
            candidate.window_y = current.window_y;
            candidate.window_width = current.window_width;
            candidate.window_height = current.window_height;
            if let Err(e) = self.settings_store.save(&candidate) {
                if backend_changed {
                    let _ = self.asr.reconfigure(old);
                }
                return Err(e);
            }
            *current = candidate.clone();
        }
        if old.history_retention_days != candidate.history_retention_days
            || old.meeting_audio_retention_days != candidate.meeting_audio_retention_days
        {
            self.prune_archives();
        }
        self.info("Impostazioni salvate");
        Ok(candidate)
    }

    pub fn save_window_size(&self, width: u32, height: u32) {
        let mut settings = locked(&self.settings);
        if settings.window_width == width && settings.window_height == height {
            return;
        }
        settings.window_width = width;
        settings.window_height = height;
        if let Err(e) = self.settings_store.save(&settings) {
            tracing::warn!("Salvataggio dimensione finestra fallito: {e}");
        }
    }

    // ---- Activity ----

    pub fn is_busy(&self) -> bool {
        self.active_live_count() > 0
            || self.is_file_busy()
            || self.is_meeting_busy()
            || self.is_batch_busy()
            || self.is_dictating()
            || self.is_model_busy()
    }

    /// Short description of what closing the application would interrupt.
    pub fn busy_summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        match self.active_live_count() {
            0 => {}
            1 => parts.push("una sessione Live".to_string()),
            n => parts.push(format!("{n} sessioni Live")),
        }
        if self.is_file_busy() {
            parts.push("la coda File".to_string());
        }
        if self.is_meeting_busy() || self.is_batch_busy() {
            parts.push("una riunione".to_string());
        }
        if self.is_dictating() {
            parts.push("la dettatura".to_string());
        }
        if self.is_model_busy() {
            parts.push("il download di un modello".to_string());
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn backend_status_label(&self) -> String {
        let detail = locked(&self.backend_status).clone();
        if !detail.is_empty() {
            detail
        } else if self.is_meeting_engine_running() {
            "XPU attivo".to_string()
        } else if self.asr.is_running() {
            "SYCL attivo".to_string()
        } else {
            "Standby".to_string()
        }
    }

    fn set_backend_status(&self, status: &str) {
        *locked(&self.backend_status) = status.to_string();
    }

    // ---- Notifications & log ----

    /// Errors raised by background work, drained by the UI.
    pub fn take_notifications(&self) -> Vec<String> {
        locked(&self.notifications).drain(..).collect()
    }

    fn notify_error(&self, message: impl Into<String>) {
        let message = message.into();
        self.error(&message);
        let mut queue = locked(&self.notifications);
        if queue.len() >= 16 {
            queue.pop_front();
        }
        queue.push_back(message);
    }

    pub fn info(&self, message: &str) {
        self.log_buffer.info(message);
        tracing::info!("{message}");
    }

    pub fn error(&self, message: &str) {
        self.log_buffer.error(message);
        tracing::error!("{message}");
    }

    // ---- Audio ----

    pub fn query_audio_inventory(&self) -> AudioInventory {
        query_audio_inventory().unwrap_or_default()
    }

    /// Opens a capture input; an isolated application route waits for the startup cleanup,
    /// which would otherwise unload its sink. `None` when `cancel` fired while waiting.
    fn open_source(
        &self,
        settings: &Settings,
        source: &str,
        selected: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<live::ResolvedInput>, String> {
        if source == "application" && !self.stale_routes.wait(STALE_ROUTES_WAIT, cancel) {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            // The cleanup still running would unload the new sink.
            return Err(
                "Pulizia dei sink virtuali ancora in corso: riprova tra qualche secondo"
                    .to_string(),
            );
        }
        live::open_input(
            &self.query_audio_inventory(),
            settings,
            self.paths.audio_routes_path.clone(),
            source,
            selected,
        )
        .map(Some)
    }

    pub fn run_diagnostics(&self) -> String {
        run_audio_diagnostics()
    }

    // ---- Transcription engine ----

    /// Makes the CrispASR server available for a caller and returns its usage lease.
    ///
    /// `model: None` takes whatever model is loaded (dictation), otherwise Nano. Asking for a
    /// model other than the loaded one restarts the server, unless someone else is using it.
    /// `preserve_running_mode` accepts a server already up with another VAD mode: dictation must
    /// not restart it under a Live session.
    pub(crate) async fn ensure_backend(
        &self,
        model: Option<AsrModel>,
        vad: bool,
        preserve_running_mode: bool,
        warm_up: bool,
        cancel: &CancellationToken,
    ) -> Result<AsrUser, String> {
        // Leases waiting for the same model never block each other's switch to it.
        let user = match model.and_then(|m| self.asr_models.model_path(m.id())) {
            Some(path) => self.asr.acquire_user_for(path),
            None => self.asr.acquire_user(),
        };
        if model.is_some_and(|m| m != AsrModel::Nano) {
            // A Nano reload in progress would only delay the switch.
            if let Some(load) = locked(&self.nano_load).as_ref() {
                load.cancel();
            }
        }
        if self.asr.is_external()
            || (preserve_running_mode
                && self.asr.is_running()
                && model.is_none_or(|m| self.loaded_asr_model() == Some(m)))
        {
            return Ok(user);
        }
        // Dictation keeps its model: refuse before downloading or loading anything.
        if let Some(wanted) = model
            && self.is_dictating()
            && self.asr.is_running()
            && self.loaded_asr_model() != Some(wanted)
        {
            return Err(dictation_holds_engine(wanted));
        }
        let result = self
            .prepare_backend(model, vad, preserve_running_mode, warm_up, cancel)
            .await;
        self.set_backend_status("");
        result.map(|()| user)
    }

    /// Which of the two models the running server holds.
    pub fn loaded_asr_model(&self) -> Option<AsrModel> {
        let loaded = self.asr.loaded_model()?;
        AsrModel::ALL
            .into_iter()
            .find(|m| loaded.file_name() == self.asr_models.model_file_name(m.id()))
    }

    async fn prepare_backend(
        &self,
        model: Option<AsrModel>,
        vad: bool,
        preserve_running_mode: bool,
        warm_up: bool,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let vad_model_path = if vad {
            self.set_backend_status("Preparazione VAD");
            Some(self.asr_models.ensure_vad_model(cancel.clone()).await?)
        } else {
            None
        };
        // Without a preference, an installed model beats a download.
        let wanted = model.unwrap_or_else(|| {
            AsrModel::ALL
                .into_iter()
                .find(|m| self.asr_models.cached_model_path(m.id()).is_some())
                .unwrap_or(AsrModel::Nano)
        });
        let model_path = match self.asr_models.cached_model_path(wanted.id()) {
            Some(path) => path,
            None => {
                self.set_backend_status("Download modello");
                self.download_asr_model(wanted.id(), cancel.clone()).await?
            }
        };
        self.set_backend_status("Avvio motore");
        // Who finds another caller loading the model waits for it: the GPU is ours already.
        let _starting = tokio::select! {
            guard = self.backend_start.lock() => guard,
            () = cancel.cancelled() => {
                return Err("Avvio del motore di trascrizione annullato".to_string());
            }
        };
        if self.is_shutting_down() {
            return Err("Chiusura in corso.".to_string());
        }
        if model.is_none() && preserve_running_mode && self.asr.is_running() {
            return Ok(()); // Loaded by the caller we waited for.
        }
        let _gpu = self.gpu_guard.acquire_for_asr().await.map_err(|e| {
            format!("Attendi la fine della riunione prima di caricare il modello: {e}")
        })?;
        let started = Instant::now();
        let request = LaunchRequest {
            model_path,
            vad_model_path,
            preserve_running_mode,
            warm_up,
        };
        let mut attempts = 0;
        loop {
            match self
                .asr
                .ensure_running(request.clone(), cancel.clone())
                .await
            {
                Ok(()) => break,
                // A Nano load that just ended may still hold its lease for a moment.
                Err(AsrError::InUse) if attempts < IN_USE_RETRIES && !self.is_dictating() => {
                    attempts += 1;
                    tokio::select! {
                        () = tokio::time::sleep(IN_USE_RETRY_DELAY) => {}
                        () = cancel.cancelled() => {
                            return Err("Avvio del motore di trascrizione annullato".to_string());
                        }
                    }
                }
                Err(AsrError::InUse) if self.is_dictating() => {
                    return Err(dictation_holds_engine(wanted));
                }
                Err(AsrError::InUse) => {
                    return Err(format!(
                        "Il motore di trascrizione è in uso: impossibile caricare {}. Riprova \
                         tra qualche secondo.",
                        wanted.label()
                    ));
                }
                Err(AsrError::Failed(e)) => return Err(e),
            }
        }
        self.info(&format!(
            "{} pronto in {:.1} s",
            wanted.label(),
            started.elapsed().as_secs_f64()
        ));
        Ok(())
    }

    /// Keeps Nano loaded whenever nothing else needs the engine, when `preload_nano` asks for
    /// it: at startup and again after Live, File and Meetings. Never downloads.
    pub async fn keep_nano_ready(self: Arc<Self>) {
        let mut idle_since: Option<Instant> = None;
        let mut startup = true;
        // A failing load is retried less and less often, not every few seconds.
        let mut backoff = NANO_RETRY_MIN;
        let mut retry_at = Instant::now();
        while !self.is_shutting_down() {
            if self.nano_wanted() && Instant::now() >= retry_at {
                let since = *idle_since.get_or_insert_with(Instant::now);
                // A short pause keeps consecutive jobs from reloading Nano in between.
                if startup || since.elapsed() >= NANO_RESTORE_DELAY {
                    if self.load_nano().await {
                        backoff = NANO_RETRY_MIN;
                    } else {
                        retry_at = Instant::now() + backoff;
                        backoff = (backoff * 2).min(NANO_RETRY_MAX);
                    }
                    idle_since = None;
                }
            } else {
                idle_since = None;
            }
            startup = false;
            tokio::time::sleep(NANO_POLL).await;
        }
    }

    fn nano_wanted(&self) -> bool {
        self.settings().preload_nano
            && !self.asr.is_external()
            && self.asr.active_users() == 0
            && !self.is_busy()
            && !self.is_meeting_engine_running()
            && self
                .asr_models
                .cached_model_path(AsrModel::Nano.id())
                .is_some()
            && !(self.asr.is_running() && self.loaded_asr_model() == Some(AsrModel::Nano))
    }

    /// `false` only when the load failed on its own (not given way to another activity).
    async fn load_nano(&self) -> bool {
        let _loading = self.preload.lock().await;
        let cancel = CancellationToken::new();
        *locked(&self.nano_load) = Some(cancel.clone());
        let mut loaded = true;
        if self.nano_wanted() {
            let cfg = self.settings();
            if let Err(e) = self
                .ensure_backend(Some(AsrModel::Nano), cfg.vad_filter, false, true, &cancel)
                .await
                && !cancel.is_cancelled()
                // Giving way to a dictation that started meanwhile is not a failure.
                && !self.is_dictating()
            {
                loaded = false;
                self.error(&format!(
                    "Caricamento di Cohere Transcribe 2 Nano fallito: {e}"
                ));
            }
        }
        *locked(&self.nano_load) = None;
        loaded
    }

    /// Takes the GPU for the XPU workers. A Nano load gives way: the server it starts would be
    /// stopped at once.
    async fn acquire_engine(&self) -> Result<OwnedMutexGuard<()>, String> {
        if let Some(load) = locked(&self.nano_load).as_ref() {
            load.cancel();
        }
        let _load_ended = self.preload.lock().await;
        crate::xpu_worker::acquire_engine(&self.asr, &self.gpu_guard)
    }

    // ---- Shutdown ----

    /// Orderly stop: finalizes every recording and reaps every process before returning.
    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.info("Arresto ordinato UltraTranscribr");
        self.cancel_model_operations();
        if let Some(load) = locked(&self.nano_load).as_ref() {
            load.cancel();
        }
        self.abort_dictation();
        self.close_meeting_batch();
        self.cancel_file_batch();
        self.close_all_live();
        self.shutdown_meeting();
        let deadline = Instant::now() + Duration::from_secs(10);
        while (self.active_live_count() > 0 || self.is_file_busy() || self.is_meeting_busy())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.player.stop_worker();
        if let Err(e) = self.asr.stop() {
            self.error(&e);
        }
    }
}

fn dictation_holds_engine(wanted: AsrModel) -> String {
    format!(
        "Il motore di trascrizione è in uso dalla dettatura: attendine la fine per caricare {}",
        wanted.label()
    )
}

#[cfg(test)]
mod startup_gate_tests {
    use super::*;

    #[test]
    fn a_route_waits_for_the_startup_cleanup() {
        let gate = Arc::new(StartupGate::default());
        let never = CancellationToken::new();
        assert!(!gate.wait(Duration::from_millis(10), &never));
        let opener = Arc::clone(&gate);
        let cleanup = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            opener.open();
        });
        assert!(gate.wait(Duration::from_secs(5), &never));
        cleanup.join().unwrap();
        assert!(gate.wait(Duration::ZERO, &never));
    }

    #[test]
    fn a_cleanup_that_panics_still_opens_the_gate() {
        let gate = Arc::new(StartupGate::default());
        let held = Arc::clone(&gate);
        let cleanup = std::thread::spawn(move || {
            let _open = GateOpener(&held);
            panic!("cleanup failed");
        });
        assert!(cleanup.join().is_err());
        assert!(gate.wait(Duration::ZERO, &CancellationToken::new()));
    }

    #[test]
    fn a_stopped_capture_does_not_wait_for_the_cleanup() {
        let gate = StartupGate::default();
        let stop = CancellationToken::new();
        stop.cancel();
        let started = Instant::now();
        assert!(!gate.wait(Duration::from_secs(5), &stop));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
