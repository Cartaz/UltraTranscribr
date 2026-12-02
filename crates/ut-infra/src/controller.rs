//! Central `AppController` coordinating Live sessions, File batch (+ Quality Audit + 12 s
//! recovery pass + isolated Demucs), Meeting workflows (realtime & file + Qwen/Community-1),
//! Wayland Dictation, History, Settings, Audio Playback, and Logs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use suite_platform::LogBuffer;
use tokio_util::sync::CancellationToken;
use ut_core::audio_math::{mix_tracks_aligned, pcm_f32_to_i16_le, rms_f32};
use ut_core::constants::{ProcessDefaults, SyclDefaults};
use ut_core::meeting_alignment::{
    DiarizationTurn, align_speakers, preserve_review_edits, stabilize_speaker_ids,
};
use ut_core::models::{ReviewDraftEdit, TranscriptSession, TranscriptSessionSummary};
use ut_core::settings::Settings;
use ut_core::text_dedup::{deduplicate_text, remove_chunk_overlap};
use ut_core::transcript_export::{TranscriptSegment, normalize_chunk_segments};
use ut_core::transcript_postprocess::process_text;
use ut_core::transcript_quality::{quality_issues, should_accept_recovery};
use ut_core::word_timing::WordTiming;

use crate::audio::{
    AudioInventory, NativeAudioPlayer, PulseCaptureHandle, StreamRouteLease, cleanup_stale_routes,
    decode_media_to_pcm16_16k, normalize_media_to_flac, query_audio_inventory,
    run_audio_diagnostics,
};
use crate::buffer_manager::BufferManager;
use crate::gpu_guard::IntelArcGpuGuard;
use crate::history_store::{RecoveryAudioEntry, TranscriptHistoryStore};
use crate::meeting_store::{LoadedMeeting, MeetingStore};
use crate::paths::AppPaths;
use crate::recorder::{MicrophoneRecorder, decode_flac_f32, encode_i32_mono_flac};
use crate::settings_store::{DictationMetricsStore, DictationPortalStateStore, SettingsStore};
use crate::whisper::{WhisperBackend, WhisperModelInfo, WhisperModelManager, encode_pcm16_to_wav};
use crate::xpu_worker::{QwenModelsStatus, inspect_qwen_models_status, run_xpu_worker_stage};

#[derive(Debug, Clone)]
pub struct LiveSessionSnapshot {
    pub id: String,
    pub source: String,
    pub source_path: String,
    pub model: String,
    pub language: String,
    pub status: String,
    pub terminal: bool,
    pub text: String,
    pub buffer_level: u32,
    pub queue_wait_ms: u32,
    pub queue_peak_ms: u32,
    pub record_audio: bool,
}

#[derive(Debug, Clone)]
pub struct FileQueueItem {
    pub path: PathBuf,
    pub language: String,
    pub song_mode: bool,
    pub isolate_vocals: bool,
    pub status: String,
    pub progress: u32,
    pub session_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MeetingSourceSpec {
    pub source: String,
    pub selected_input: String,
}

#[derive(Debug, Clone)]
pub struct MeetingRuntimeSnapshot {
    pub id: String,
    pub mode: String,
    pub status: String,
    pub processing_stage: String,
    pub model: String,
    pub language: String,
    pub sources_count: usize,
    pub progress: u32,
    pub diarization_progress: u32,
    pub duration_s: f64,
    pub error: String,
}

impl Default for MeetingRuntimeSnapshot {
    fn default() -> Self {
        Self {
            id: String::new(),
            mode: "realtime".to_string(),
            status: "idle".to_string(),
            processing_stage: String::new(),
            model: String::new(),
            language: String::new(),
            sources_count: 0,
            progress: 0,
            diarization_progress: 0,
            duration_s: 0.0,
            error: String::new(),
        }
    }
}

struct ActiveLiveHandle {
    cancel: CancellationToken,
    buffer: Arc<BufferManager>,
    capture: Option<PulseCaptureHandle>,
    route_lease: Option<StreamRouteLease>,
    recorder: Option<Arc<MicrophoneRecorder>>,
}

type ActiveMeetingTrack = (
    MeetingSourceSpec,
    Arc<MicrophoneRecorder>,
    PulseCaptureHandle,
    Option<StreamRouteLease>,
    Arc<Mutex<Option<Instant>>>,
);

struct ActiveMeetingCapture {
    session_id: String,
    started_at: Instant,
    language: String,
    num_speakers: u32,
    tracks: Vec<ActiveMeetingTrack>,
}

pub struct AppController {
    pub paths: AppPaths,
    pub project_root: PathBuf,
    pub settings_store: SettingsStore,
    pub portal_state_store: DictationPortalStateStore,
    pub metrics_store: DictationMetricsStore,
    pub history: Arc<TranscriptHistoryStore>,
    pub meetings: Arc<MeetingStore>,
    pub whisper_models: Arc<WhisperModelManager>,
    pub whisper: Arc<WhisperBackend>,
    pub gpu_guard: IntelArcGpuGuard,
    pub player: Arc<NativeAudioPlayer>,
    pub log_buffer: LogBuffer,

    settings: Mutex<Settings>,
    live_sessions: Mutex<Vec<LiveSessionSnapshot>>,
    live_handles: Mutex<BTreeMap<String, ActiveLiveHandle>>,
    file_queue: Mutex<Vec<FileQueueItem>>,
    file_cancel: Mutex<Option<CancellationToken>>,
    file_text: Mutex<String>,
    file_session_id: Mutex<Option<String>>,
    file_status: Mutex<String>,
    file_progress: Mutex<u32>,
    meeting_runtime: Mutex<MeetingRuntimeSnapshot>,
    meeting_capture: Mutex<Option<ActiveMeetingCapture>>,
    meeting_cancel: Mutex<Option<CancellationToken>>,
    qwen_status: Mutex<QwenModelsStatus>,
}

impl AppController {
    pub fn new(paths: AppPaths, project_root: PathBuf) -> Arc<Self> {
        let _ = paths.ensure_dirs();
        let settings_store = SettingsStore::new(paths.settings_path.clone());
        let settings = settings_store.load();
        let portal_state_store =
            DictationPortalStateStore::new(paths.dictation_portal_state_path.clone());
        let metrics_store = DictationMetricsStore::new(paths.dictation_metrics_path.clone());
        let history = Arc::new(TranscriptHistoryStore::new(paths.transcripts_dir.clone()));
        let meetings = Arc::new(MeetingStore::new(
            Arc::clone(&history),
            paths.meetings_dir.clone(),
            paths.recordings_dir.clone(),
        ));
        let whisper_models = Arc::new(WhisperModelManager::new(paths.models_dir.clone()));
        let whisper = Arc::new(WhisperBackend::new(
            project_root.clone(),
            paths.cache_dir.join("logs"),
            settings.clone(),
        ));
        let qwen_status = inspect_qwen_models_status(&project_root, &paths.english_models_dir);
        let log_buffer = LogBuffer::new(400);

        log_buffer.info(format!(
            "Avvio UltraTranscribr {} (SYCL) — model={}, lang={}, source={}",
            ut_core::constants::AppMeta::VERSION,
            settings.model_size,
            settings.language,
            settings.audio_source
        ));

        // Startup hygiene: legacy session names, orphaned journals, stale routes, retention
        let legacy_names = paths.data_dir.join("session-names.json");
        let _ = history.migrate_legacy_session_names(&legacy_names);
        let recovered = MicrophoneRecorder::recover_orphaned(&paths.recordings_dir);
        if !recovered.is_empty() {
            log_buffer.info(format!(
                "Recuperate {} registrazioni orfane",
                recovered.len()
            ));
        }
        let cleaned_routes = cleanup_stale_routes(&paths.audio_routes_path);
        if cleaned_routes > 0 {
            log_buffer.info(format!("Ripuliti {cleaned_routes} sink virtuali obsoleti"));
        }
        let _ = history.prune_older_than(settings.history_retention_days);
        let _ = meetings.prune_audio(settings.meeting_audio_retention_days);

        Arc::new(Self {
            paths,
            project_root,
            settings_store,
            portal_state_store,
            metrics_store,
            history,
            meetings,
            whisper_models,
            whisper,
            gpu_guard: IntelArcGpuGuard::new(),
            player: Arc::new(NativeAudioPlayer::new()),
            log_buffer,
            settings: Mutex::new(settings),
            live_sessions: Mutex::new(Vec::new()),
            live_handles: Mutex::new(BTreeMap::new()),
            file_queue: Mutex::new(Vec::new()),
            file_cancel: Mutex::new(None),
            file_text: Mutex::new(String::new()),
            file_session_id: Mutex::new(None),
            file_status: Mutex::new("idle".to_string()),
            file_progress: Mutex::new(0),
            meeting_runtime: Mutex::new(MeetingRuntimeSnapshot::default()),
            meeting_capture: Mutex::new(None),
            meeting_cancel: Mutex::new(None),
            qwen_status: Mutex::new(qwen_status),
        })
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn save_settings(&self, new_settings: Settings) -> Result<Settings, String> {
        let validated = new_settings.validate().map_err(|e| e.0)?;
        let old = self.settings();
        if self.is_busy() {
            return Err(
                "Termina le attività in corso prima di salvare le impostazioni.".to_string(),
            );
        }
        self.settings_store.save(&validated)?;
        if old.backend_restart_required(&validated) {
            self.whisper.stop();
            let _ = self.whisper.reconfigure(validated.clone());
        }
        if let Ok(mut g) = self.settings.lock() {
            *g = validated.clone();
        }
        self.log_buffer.info("Impostazioni salvate");
        Ok(validated)
    }

    pub fn is_busy(&self) -> bool {
        self.active_live_count() > 0 || self.is_file_busy() || self.is_meeting_busy()
    }

    pub fn active_live_count(&self) -> usize {
        self.live_sessions
            .lock()
            .map(|v| v.iter().filter(|s| !s.terminal).count())
            .unwrap_or(0)
    }

    pub fn is_file_busy(&self) -> bool {
        self.file_cancel.lock().ok().is_some_and(|g| g.is_some())
    }

    pub fn is_meeting_busy(&self) -> bool {
        self.meeting_runtime
            .lock()
            .map(|r| {
                !matches!(
                    r.status.as_str(),
                    "" | "idle" | "completed" | "error" | "cancelled" | "interrupted"
                )
            })
            .unwrap_or(false)
    }

    pub fn backend_status_label(&self) -> &'static str {
        if self.whisper.is_running() {
            "SYCL attivo"
        } else if self.is_meeting_busy() {
            "XPU attivo"
        } else {
            "Standby"
        }
    }

    pub fn live_sessions_snapshot(&self) -> Vec<LiveSessionSnapshot> {
        self.live_sessions
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default()
    }

    pub fn push_fixture_live_session(&self, snap: LiveSessionSnapshot) {
        if let Ok(mut v) = self.live_sessions.lock() {
            v.push(snap);
        }
    }

    pub fn remove_live_session(&self, id: &str) {
        if let Ok(mut v) = self.live_sessions.lock() {
            v.retain(|s| s.id != id || !s.terminal);
        }
    }

    pub fn query_audio_inventory(&self) -> AudioInventory {
        query_audio_inventory().unwrap_or_default()
    }

    pub fn run_diagnostics(&self) -> String {
        run_audio_diagnostics()
    }

    pub fn list_whisper_models(&self) -> Vec<WhisperModelInfo> {
        self.whisper_models.list_ui_models()
    }

    pub fn qwen_status(&self) -> QwenModelsStatus {
        self.qwen_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| {
                inspect_qwen_models_status(&self.project_root, &self.paths.english_models_dir)
            })
    }

    pub fn list_history(&self, query: &str, limit: usize) -> Vec<TranscriptSessionSummary> {
        self.history.search(query, limit)
    }

    pub fn get_history_session(&self, id: &str) -> Option<TranscriptSession> {
        self.history.get_session(id)
    }

    pub fn list_recovery_wavs(&self) -> Vec<RecoveryAudioEntry> {
        TranscriptHistoryStore::list_recovery_wavs(&self.paths.cache_dir)
    }

    pub fn list_meetings(&self, limit: usize) -> Vec<TranscriptSessionSummary> {
        self.meetings.list_recent(limit)
    }

    pub fn get_meeting(&self, id: &str) -> Option<LoadedMeeting> {
        self.meetings.get(id)
    }

    pub fn generate_postprocess(&self, session_id: &str, profile: &str) -> Result<String, String> {
        let session = self
            .history
            .get_session(session_id)
            .ok_or_else(|| "sessione non trovata".to_string())?;
        let derived = process_text(&session.text, profile)?;
        self.history
            .save_derived_output(session_id, profile, &derived)?;
        Ok(derived)
    }

    pub fn save_meeting_drafts(
        &self,
        session_id: &str,
        edits: &BTreeMap<usize, ReviewDraftEdit>,
        owner: &str,
        revision: i64,
    ) -> Result<(), String> {
        self.meetings
            .save_review_drafts(session_id, edits, owner, revision)
    }

    pub fn file_queue_snapshot(&self) -> (String, u32, Vec<FileQueueItem>, String, Option<String>) {
        let status = self
            .file_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "idle".to_string());
        let progress = self.file_progress.lock().map(|g| *g).unwrap_or(0);
        let queue = self
            .file_queue
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let text = self.file_text.lock().map(|g| g.clone()).unwrap_or_default();
        let sid = self.file_session_id.lock().ok().and_then(|g| g.clone());
        (status, progress, queue, text, sid)
    }

    pub fn clear_finished_file_queue(&self) {
        if let Ok(mut q) = self.file_queue.lock() {
            q.retain(|item| !matches!(item.status.as_str(), "completed" | "error" | "cancelled"));
        }
    }

    pub fn clear_file_text(&self) {
        if let Ok(mut t) = self.file_text.lock() {
            t.clear();
        }
        if let Ok(mut sid) = self.file_session_id.lock() {
            *sid = None;
        }
    }

    pub fn meeting_runtime_snapshot(&self) -> MeetingRuntimeSnapshot {
        self.meeting_runtime
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Starts one Live transcription session (multi-session capable).
    pub async fn start_live_session(
        self: &Arc<Self>,
        source: String,
        selected_input: String,
        language: String,
        record_audio: bool,
    ) -> Result<String, String> {
        let cfg = self.settings();
        if self.is_meeting_busy() || self.is_file_busy() {
            return Err("Un'altra operazione è già attiva.".to_string());
        }

        // Ensure Whisper server is up
        self.ensure_whisper_started(CancellationToken::new())
            .await?;
        self.whisper.acquire_user();

        let (pulse_source, route_lease) = match source.as_str() {
            "application" => {
                let stream_id: u32 = selected_input
                    .trim()
                    .parse()
                    .map_err(|_| "Seleziona uno stream applicazione valido".to_string())?;
                let lease =
                    StreamRouteLease::isolate(stream_id, self.paths.audio_routes_path.clone())?;
                let mon = lease.monitor_name.clone();
                (Some(mon), Some(lease))
            }
            "system" => {
                if selected_input.is_empty() {
                    let inv = self.query_audio_inventory();
                    let mon = if inv.default_sink.is_empty() {
                        None
                    } else {
                        Some(format!("{}.monitor", inv.default_sink))
                    };
                    (mon, None)
                } else {
                    (Some(selected_input.clone()), None)
                }
            }
            _ => {
                if selected_input.is_empty() {
                    (None, None)
                } else {
                    (Some(selected_input.clone()), None)
                }
            }
        };

        let sid = self.history.create_session(
            "live",
            &cfg.model_size,
            &language,
            &source,
            &selected_input,
            "running",
        )?;

        let recorder = if record_audio && source == "microphone" {
            let rec = Arc::new(MicrophoneRecorder::new(
                sid.clone(),
                self.paths.recordings_dir.clone(),
                ProcessDefaults::SAMPLE_RATE,
            ));
            rec.start()?;
            Some(rec)
        } else {
            None
        };

        let buffer = Arc::new(BufferManager::new(
            cfg.buffer_warn_threshold as usize,
            ProcessDefaults::BUFFER_MAX_MEMORY_CHUNKS,
        )?);
        let buf_prod = Arc::clone(&buffer);
        let rec_prod = recorder.clone();
        let capture = PulseCaptureHandle::spawn(
            pulse_source,
            48_000,
            ProcessDefaults::SAMPLE_RATE,
            move |samples| {
                if let Some(ref rec) = rec_prod {
                    let _ = rec.write(&samples);
                }
                let _ = buf_prod.put(samples);
            },
        )?;

        let cancel = CancellationToken::new();
        let snap = LiveSessionSnapshot {
            id: sid.clone(),
            source: source.clone(),
            source_path: selected_input.clone(),
            model: cfg.model_size.clone(),
            language: language.clone(),
            status: "running".to_string(),
            terminal: false,
            text: String::new(),
            buffer_level: 0,
            queue_wait_ms: 0,
            queue_peak_ms: 0,
            record_audio,
        };
        if let Ok(mut v) = self.live_sessions.lock() {
            v.push(snap);
        }
        if let Ok(mut h) = self.live_handles.lock() {
            h.insert(
                sid.clone(),
                ActiveLiveHandle {
                    cancel: cancel.clone(),
                    buffer: Arc::clone(&buffer),
                    capture: Some(capture),
                    route_lease,
                    recorder,
                },
            );
        }

        // Spawn async transcription loop for this live session
        let ctrl = Arc::clone(self);
        let sid_t = sid.clone();
        let lang_t = language;
        tokio::spawn(async move {
            let mut acc: Vec<f32> = Vec::new();
            let mut prev_text = String::new();
            let seg_samples = (ProcessDefaults::SEGMENT_LENGTH_S * 16_000.0) as usize;
            let overlap_samples = (ProcessDefaults::OVERLAP_DURATION_S * 16_000.0) as usize;

            loop {
                if cancel.is_cancelled() && buffer.qsize() == 0 {
                    break;
                }
                let buf_clone = Arc::clone(&buffer);
                let chunk = tokio::task::spawn_blocking(move || {
                    buf_clone.get(Some(Duration::from_millis(250)))
                })
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten();

                if let Some(c) = chunk {
                    acc.extend_from_slice(&c);
                } else if buffer.is_input_closed() {
                    if acc.len() >= (ProcessDefaults::MIN_SEGMENT_S * 16_000.0) as usize {
                        // Drain tail
                    } else {
                        break;
                    }
                }

                let should_flush = acc.len() >= seg_samples
                    || (buffer.is_input_closed()
                        && acc.len() >= (ProcessDefaults::MIN_SEGMENT_S * 16_000.0) as usize);

                if should_flush {
                    if rms_f32(&acc) >= ProcessDefaults::SILENCE_RMS_THRESHOLD {
                        let mut pcm16 = Vec::with_capacity(acc.len() * 2);
                        pcm_f32_to_i16_le(&acc, &mut pcm16);
                        let wav = encode_pcm16_to_wav(&pcm16, ProcessDefaults::SAMPLE_RATE);
                        let t0 = Instant::now();
                        if let Ok(resp) = ctrl
                            .whisper
                            .transcribe_wav(
                                wav,
                                Some(&lang_t),
                                Some(&prev_text),
                                false,
                                Duration::from_secs_f64(SyclDefaults::LIVE_REQUEST_TIMEOUT_S),
                                cancel.clone(),
                            )
                            .await
                        {
                            let wait_ms = t0.elapsed().as_millis() as u32;
                            let raw_txt = resp.get("text").and_then(Value::as_str).unwrap_or("");
                            let dedup = deduplicate_text(raw_txt, false);
                            let fresh = remove_chunk_overlap(&prev_text, &dedup, 40);
                            if !fresh.is_empty() {
                                let _ = ctrl.history.append_text(&sid_t, &fresh);
                                if prev_text.is_empty() {
                                    prev_text = fresh.clone();
                                } else {
                                    prev_text.push(' ');
                                    prev_text.push_str(&fresh);
                                }
                                if let Ok(mut list) = ctrl.live_sessions.lock()
                                    && let Some(s) = list.iter_mut().find(|s| s.id == sid_t)
                                {
                                    s.text = prev_text.clone();
                                    s.buffer_level = buffer.buffer_level();
                                    s.queue_wait_ms = wait_ms;
                                    s.queue_peak_ms = s.queue_peak_ms.max(wait_ms);
                                }
                            }
                        }
                    }
                    if buffer.is_input_closed() {
                        acc.clear();
                        break;
                    }
                    let keep = overlap_samples.min(acc.len());
                    let start_keep = acc.len() - keep;
                    acc.drain(..start_keep);
                }
            }

            let _ = ctrl.history.set_status(&sid_t, "completed", true);
            if let Ok(mut list) = ctrl.live_sessions.lock()
                && let Some(s) = list.iter_mut().find(|s| s.id == sid_t)
            {
                s.status = "completed".to_string();
                s.terminal = true;
            }
            ctrl.whisper.release_user();
            ctrl.whisper.stop_if_unused();
        });

        Ok(sid)
    }

    pub fn stop_live_session(&self, id: &str, drain: bool) {
        if let Ok(mut handles) = self.live_handles.lock()
            && let Some(mut h) = handles.remove(id)
        {
            if let Some(cap) = h.capture.take() {
                cap.stop();
            }
            if let Some(lease) = h.route_lease.take() {
                lease.close();
            }
            if let Some(rec) = h.recorder.take() {
                let _ = rec.finalize();
            }
            h.buffer.close_input();
            if !drain {
                h.buffer.clear();
                h.cancel.cancel();
            }
        }
    }

    pub fn stop_all_live(&self, drain: bool) {
        let ids: Vec<String> = self
            .live_handles
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.stop_live_session(&id, drain);
        }
    }

    /// Enqueues files for sequential transcription with 30 s quality audit, single 12 s
    /// recovery pass, and optional isolated HTDemucs vocal isolation (§5.7 #8).
    pub fn start_file_batch(
        self: &Arc<Self>,
        paths: Vec<PathBuf>,
        language: String,
        song_mode: bool,
        isolate_vocals: bool,
    ) -> Result<(), String> {
        if paths.is_empty() {
            return Err("Seleziona almeno un file audio o video.".to_string());
        }
        if self.is_meeting_busy() || self.active_live_count() > 0 {
            return Err("Ferma le altre trascrizioni prima di avviare la coda file.".to_string());
        }
        let items: Vec<FileQueueItem> = paths
            .into_iter()
            .map(|p| FileQueueItem {
                path: p,
                language: language.clone(),
                song_mode,
                isolate_vocals: song_mode && isolate_vocals,
                status: "queued".to_string(),
                progress: 0,
                session_id: None,
                error: None,
            })
            .collect();
        if let Ok(mut q) = self.file_queue.lock() {
            q.extend(items);
        }
        if self.is_file_busy() {
            return Ok(());
        }

        let cancel = CancellationToken::new();
        if let Ok(mut c) = self.file_cancel.lock() {
            *c = Some(cancel.clone());
        }
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            ctrl.run_file_batch_loop(cancel).await;
        });
        Ok(())
    }

    pub fn cancel_file_batch(&self) {
        if let Ok(g) = self.file_cancel.lock()
            && let Some(tok) = g.as_ref()
        {
            tok.cancel();
        }
    }

    async fn run_file_batch_loop(self: Arc<Self>, cancel: CancellationToken) {
        let cfg = self.settings();
        self.whisper.acquire_user();
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let next_idx = {
                let Ok(mut q) = self.file_queue.lock() else {
                    break;
                };
                match q.iter().position(|i| i.status == "queued") {
                    Some(idx) => {
                        q[idx].status = "running".to_string();
                        Some((idx, q[idx].clone()))
                    }
                    None => None,
                }
            };
            let Some((idx, item)) = next_idx else {
                break;
            };

            let res = self.process_single_file(&item, &cfg, cancel.clone()).await;
            if let Ok(mut q) = self.file_queue.lock()
                && let Some(slot) = q.get_mut(idx)
            {
                match res {
                    Ok((sid, text)) => {
                        slot.status = "completed".to_string();
                        slot.progress = 100;
                        slot.session_id = Some(sid.clone());
                        if let Ok(mut t) = self.file_text.lock() {
                            *t = text;
                        }
                        if let Ok(mut s) = self.file_session_id.lock() {
                            *s = Some(sid);
                        }
                    }
                    Err(e) => {
                        slot.status = if cancel.is_cancelled() {
                            "cancelled".to_string()
                        } else {
                            "error".to_string()
                        };
                        slot.error = Some(e.clone());
                        self.log_buffer
                            .error(format!("File {}: {e}", item.path.display()));
                    }
                }
            }
        }

        if let Ok(mut c) = self.file_cancel.lock() {
            *c = None;
        }
        if let Ok(mut st) = self.file_status.lock() {
            *st = "idle".to_string();
        }
        // Invariant §5.7 #6: NEVER kill shared whisper-server if Dictation is active!
        self.whisper.release_user();
        self.whisper.stop_if_unused();
    }

    async fn process_single_file(
        &self,
        item: &FileQueueItem,
        cfg: &Settings,
        cancel: CancellationToken,
    ) -> Result<(String, String), String> {
        let mut audio_source = item.path.clone();

        // Optional HTDemucs vocal isolation in ephemeral XPU subprocess (NO CPU/original fallback!)
        if item.isolate_vocals {
            if let Ok(mut st) = self.file_status.lock() {
                *st = "isolating_vocals".to_string();
            }
            let work = tempfile::tempdir().map_err(|e| e.to_string())?;
            let result = run_xpu_worker_stage(
                &self.project_root,
                "demucs",
                &item.path,
                work.path(),
                &self.paths.english_models_dir,
                None,
                0,
                &item.language,
                &self.whisper,
                &self.gpu_guard,
                cancel.clone(),
                |p| {
                    if let Ok(mut pr) = self.file_progress.lock() {
                        *pr = p / 4;
                    }
                },
            )
            .await?;
            let vocal_path = result
                .get("vocal_path")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .ok_or_else(|| "Demucs XPU non ha prodotto la traccia vocale".to_string())?;
            audio_source = vocal_path;
        }

        if let Ok(mut st) = self.file_status.lock() {
            *st = "preparing_backend".to_string();
        }
        self.ensure_whisper_started(cancel.clone()).await?;

        if let Ok(mut st) = self.file_status.lock() {
            *st = "running".to_string();
        }
        let pcm16 = decode_media_to_pcm16_16k(&audio_source)?;
        let sid = self.history.create_session(
            "file",
            &cfg.model_size,
            &item.language,
            "file",
            &item.path.to_string_lossy(),
            "running",
        )?;

        let chunk_bytes = (ProcessDefaults::FILE_SEGMENT_LENGTH_S as usize) * 16_000 * 2;
        let overlap_bytes = (ProcessDefaults::FILE_OVERLAP_DURATION_S as usize) * 16_000 * 2;
        let step_bytes = chunk_bytes.saturating_sub(overlap_bytes).max(16_000 * 2);

        let mut offset = 0usize;
        let mut committed_before_s = 0.0f64;
        let mut full_text = String::new();

        while offset < pcm16.len() {
            if cancel.is_cancelled() {
                let _ = self.history.set_status(&sid, "cancelled", true);
                return Err("Trascrizione file annullata".to_string());
            }
            let end = (offset + chunk_bytes).min(pcm16.len());
            let slice = &pcm16[offset..end];
            let chunk_offset_s = offset as f64 / 32_000.0;
            let wav = encode_pcm16_to_wav(slice, 16_000);

            let prompt_tail: String = full_text
                .chars()
                .rev()
                .take(400)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let resp = self
                .whisper
                .transcribe_wav(
                    wav,
                    Some(&item.language),
                    if prompt_tail.is_empty() {
                        None
                    } else {
                        Some(&prompt_tail)
                    },
                    true,
                    Duration::from_secs_f64(SyclDefaults::FILE_CHUNK_REQUEST_TIMEOUT_S),
                    cancel.clone(),
                )
                .await?;

            let mut chunk_text = resp
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut raw_segs_val = resp
                .get("segments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            // Quality Audit + single 12 s recovery pass (skipped in song_mode per invariant §5.7 #8)
            if !item.song_mode {
                let issues = quality_issues(&chunk_text, &raw_segs_val, slice);
                if !issues.is_empty() {
                    let rec_window = 12 * 32_000;
                    let rec_ctx = 32_000;
                    let mut rec_texts = Vec::new();
                    let mut rec_segs = Vec::new();
                    let mut pos = 0usize;
                    let mut rec_ok = true;
                    while pos < slice.len() {
                        let win_start = pos.saturating_sub(rec_ctx);
                        let win_end = (pos + rec_window).min(slice.len());
                        let wwav = encode_pcm16_to_wav(&slice[win_start..win_end], 16_000);
                        match self
                            .whisper
                            .transcribe_wav(
                                wwav,
                                Some(&item.language),
                                None, // Clean prompt!
                                true,
                                Duration::from_secs_f64(SyclDefaults::FILE_CHUNK_REQUEST_TIMEOUT_S),
                                cancel.clone(),
                            )
                            .await
                        {
                            Ok(r) => {
                                let t = r.get("text").and_then(Value::as_str).unwrap_or("").trim();
                                if !t.is_empty() {
                                    rec_texts.push(t.to_string());
                                }
                                if let Some(arr) = r.get("segments").and_then(Value::as_array) {
                                    rec_segs.extend(arr.iter().cloned());
                                }
                            }
                            Err(_) => {
                                rec_ok = false;
                                break;
                            }
                        }
                        pos += rec_window;
                    }
                    if rec_ok {
                        let joined = rec_texts.join(" ");
                        let rec_issues = quality_issues(&joined, &rec_segs, slice);
                        if should_accept_recovery(&issues, &rec_issues, &joined) {
                            chunk_text = joined;
                            raw_segs_val = rec_segs;
                        } else {
                            let issue_vals: Vec<Value> =
                                issues.iter().map(|i| i.to_value()).collect();
                            let _ = self.history.append_quality_issues(&sid, &issue_vals);
                        }
                    }
                }
            }

            let parsed_segs = parse_whisper_segments(&raw_segs_val);
            let normalized =
                normalize_chunk_segments(&parsed_segs, chunk_offset_s, committed_before_s);
            let cleaned = deduplicate_text(&chunk_text, item.song_mode);
            let fresh = remove_chunk_overlap(&full_text, &cleaned, 40);
            if !fresh.is_empty() {
                let _ = self.history.append_text(&sid, &fresh);
                if !full_text.is_empty() {
                    full_text.push(' ');
                }
                full_text.push_str(&fresh);
            }
            if !normalized.is_empty() {
                let _ = self.history.append_segments(&sid, &normalized);
            }

            committed_before_s = end as f64 / 32_000.0;
            let pct = ((end as f64 / pcm16.len().max(1) as f64) * 100.0).round() as u32;
            if let Ok(mut pr) = self.file_progress.lock() {
                *pr = pct.min(99);
            }
            if end >= pcm16.len() {
                break;
            }
            offset += step_bytes;
        }

        let _ = self.history.set_status(&sid, "completed", true);
        if let Ok(mut pr) = self.file_progress.lock() {
            *pr = 100;
        }
        Ok((sid, full_text))
    }

    /// Starts a realtime multi-source Meeting capture (up to 8 synchronized 48 kHz sources).
    pub fn start_meeting_realtime(
        &self,
        sources: Vec<MeetingSourceSpec>,
        language: String,
        num_speakers: u32,
    ) -> Result<String, String> {
        if sources.is_empty() || sources.len() > 8 {
            return Err("Seleziona da 1 a 8 sorgenti per la riunione.".to_string());
        }
        if self.is_busy() {
            return Err("Un'altra attività è già in corso.".to_string());
        }
        let source_summary = sources
            .iter()
            .map(|s| {
                if s.selected_input.is_empty() {
                    s.source.clone()
                } else {
                    s.selected_input.clone()
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        let source_kind = if sources.len() == 1 {
            sources[0].source.as_str()
        } else {
            "multisource"
        };
        let sid = self.meetings.create(
            "Qwen3-ASR-1.7B",
            &language,
            source_kind,
            &source_summary,
            "realtime",
            num_speakers,
        )?;

        let mut tracks = Vec::with_capacity(sources.len());
        for (idx, spec) in sources.into_iter().enumerate() {
            let (pulse_src, lease) = match spec.source.as_str() {
                "application" => {
                    let stream_id: u32 = spec
                        .selected_input
                        .trim()
                        .parse()
                        .map_err(|_| "Stream applicazione non valido".to_string())?;
                    let l =
                        StreamRouteLease::isolate(stream_id, self.paths.audio_routes_path.clone())?;
                    let mon = l.monitor_name.clone();
                    (Some(mon), Some(l))
                }
                "system" => {
                    if spec.selected_input.is_empty() {
                        let inv = self.query_audio_inventory();
                        (
                            (!inv.default_sink.is_empty())
                                .then(|| format!("{}.monitor", inv.default_sink)),
                            None,
                        )
                    } else {
                        (Some(spec.selected_input.clone()), None)
                    }
                }
                _ => (
                    (!spec.selected_input.is_empty()).then(|| spec.selected_input.clone()),
                    None,
                ),
            };
            let rec = Arc::new(MicrophoneRecorder::new(
                format!("{sid}-source-{}", idx + 1),
                self.paths.recordings_dir.clone(),
                48_000,
            ));
            rec.start()?;
            let first_ts: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
            let rec_c = Arc::clone(&rec);
            let ts_c = Arc::clone(&first_ts);
            let cap = PulseCaptureHandle::spawn(pulse_src, 48_000, 48_000, move |samples| {
                if let Ok(mut t) = ts_c.lock()
                    && t.is_none()
                {
                    *t = Some(Instant::now());
                }
                let _ = rec_c.write(&samples);
            })?;
            tracks.push((spec, rec, cap, lease, first_ts));
        }

        let count = tracks.len();
        if let Ok(mut mc) = self.meeting_capture.lock() {
            *mc = Some(ActiveMeetingCapture {
                session_id: sid.clone(),
                started_at: Instant::now(),
                language: language.clone(),
                num_speakers,
                tracks,
            });
        }
        if let Ok(mut rt) = self.meeting_runtime.lock() {
            *rt = MeetingRuntimeSnapshot {
                id: sid.clone(),
                mode: "realtime".to_string(),
                status: "recording".to_string(),
                processing_stage: String::new(),
                model: "Qwen3-ASR-1.7B".to_string(),
                language,
                sources_count: count,
                progress: 0,
                diarization_progress: 0,
                duration_s: 0.0,
                error: String::new(),
            };
        }
        Ok(sid)
    }

    /// Stops realtime meeting capture, mixes time-aligned 48 kHz tracks into `{id}-original.flac`,
    /// normalizes to canonical 16 kHz `{id}.flac`, and runs the isolated Qwen + Community-1 stages.
    pub fn finish_meeting_realtime(self: &Arc<Self>) -> Result<(), String> {
        let active = self
            .meeting_capture
            .lock()
            .map_err(|_| "lock poisoned".to_string())?
            .take()
            .ok_or_else(|| "Nessuna registrazione riunione attiva".to_string())?;

        let cancel = CancellationToken::new();
        if let Ok(mut c) = self.meeting_cancel.lock() {
            *c = Some(cancel.clone());
        }
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            let sid = active.session_id.clone();
            let _ = ctrl.meetings.set_status(&sid, "finishing", false);
            if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                rt.status = "finishing".to_string();
                rt.duration_s = active.started_at.elapsed().as_secs_f64();
            }

            let mut finalized = Vec::new();
            for (_spec, rec, cap, lease, first_ts) in active.tracks {
                cap.stop();
                if let Some(l) = lease {
                    l.close();
                }
                if let Ok(Some(info)) = rec.finalize() {
                    let ts = first_ts.lock().ok().and_then(|g| *g);
                    finalized.push((info, ts));
                }
            }
            if finalized.is_empty() {
                let _ = ctrl.meetings.set_status(&sid, "error", true);
                if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                    rt.status = "error".to_string();
                    rt.error = "Registrazione riunione vuota".to_string();
                }
                return;
            }

            // Align tracks on earliest `first_sample_monotonic` (§5.7 #4)
            let anchor = finalized.iter().filter_map(|(_, ts)| *ts).min();
            let mut decoded_tracks: Vec<(Vec<f32>, f64)> = Vec::new();
            for (info, ts) in &finalized {
                if let Ok((samples, _sr)) = decode_flac_f32(Path::new(&info.path)) {
                    let offset = match (anchor, ts) {
                        (Some(a), Some(t)) => t.saturating_duration_since(a).as_secs_f64(),
                        _ => 0.0,
                    };
                    decoded_tracks.push((samples, offset));
                }
            }
            let refs: Vec<(&[f32], f64)> = decoded_tracks
                .iter()
                .map(|(v, o)| (v.as_slice(), *o))
                .collect();
            let mixed = mix_tracks_aligned(&refs, 48_000);
            let samples_i32: Vec<i32> = mixed
                .iter()
                .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32)
                .collect();
            let original_path = ctrl
                .paths
                .recordings_dir
                .join(format!("{sid}-original.flac"));
            let canonical_path = ctrl.paths.recordings_dir.join(format!("{sid}.flac"));

            if let Err(e) = encode_i32_mono_flac(&samples_i32, 48_000, &original_path)
                .and_then(|_| {
                    ctrl.meetings
                        .retain_original(&sid, &original_path)
                        .map(|_| ())
                })
                .and_then(|_| normalize_media_to_flac(&original_path, &canonical_path).map(|_| ()))
            {
                let _ = ctrl.meetings.set_status(&sid, "error", true);
                if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                    rt.status = "error".to_string();
                    rt.error = e;
                }
                return;
            }

            let _ = ctrl.meetings.set_recording(
                &sid,
                json!({
                    "path": canonical_path.to_string_lossy(),
                    "sample_rate": 16000,
                    "channels": 1,
                    "format": "flac",
                }),
            );

            ctrl.run_meeting_qwen_pipeline(
                sid,
                canonical_path,
                active.language,
                active.num_speakers,
                cancel,
            )
            .await;
        });
        Ok(())
    }

    pub fn start_meeting_from_file(
        self: &Arc<Self>,
        file_path: PathBuf,
        language: String,
        num_speakers: u32,
    ) -> Result<String, String> {
        if self.is_busy() {
            return Err("Un'altra attività è già in corso.".to_string());
        }
        let sid = self.meetings.create(
            "Qwen3-ASR-1.7B",
            &language,
            "file",
            &file_path.to_string_lossy(),
            "file",
            num_speakers,
        )?;
        let cancel = CancellationToken::new();
        if let Ok(mut c) = self.meeting_cancel.lock() {
            *c = Some(cancel.clone());
        }
        if let Ok(mut rt) = self.meeting_runtime.lock() {
            *rt = MeetingRuntimeSnapshot {
                id: sid.clone(),
                mode: "file".to_string(),
                status: "transcribing".to_string(),
                processing_stage: "Preparazione audio".to_string(),
                model: "Qwen3-ASR-1.7B".to_string(),
                language: language.clone(),
                sources_count: 1,
                progress: 0,
                diarization_progress: 0,
                duration_s: 0.0,
                error: String::new(),
            };
        }
        let ctrl = Arc::clone(self);
        let sid_t = sid.clone();
        tokio::spawn(async move {
            let canonical_path = ctrl.paths.recordings_dir.join(format!("{sid_t}.flac"));
            if let Err(e) = ctrl
                .meetings
                .retain_original(&sid_t, &file_path)
                .and_then(|_| normalize_media_to_flac(&file_path, &canonical_path))
            {
                let _ = ctrl.meetings.set_status(&sid_t, "error", true);
                if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                    rt.status = "error".to_string();
                    rt.error = e;
                }
                return;
            }
            let _ = ctrl.meetings.set_recording(
                &sid_t,
                json!({
                    "path": canonical_path.to_string_lossy(),
                    "sample_rate": 16000,
                    "channels": 1,
                    "format": "flac",
                }),
            );
            ctrl.run_meeting_qwen_pipeline(sid_t, canonical_path, language, num_speakers, cancel)
                .await;
        });
        Ok(sid)
    }

    async fn run_meeting_qwen_pipeline(
        self: Arc<Self>,
        sid: String,
        canonical_flac: PathBuf,
        language: String,
        num_speakers: u32,
        cancel: CancellationToken,
    ) {
        let work = match tempfile::tempdir_in(&self.paths.cache_dir) {
            Ok(w) => w,
            Err(e) => {
                let _ = self.meetings.set_status(&sid, "error", true);
                if let Ok(mut rt) = self.meeting_runtime.lock() {
                    rt.status = "error".to_string();
                    rt.error = e.to_string();
                }
                return;
            }
        };

        let stages: Vec<(&str, &str, bool)> = if language == "en" {
            vec![
                ("prepare", "Preparazione", false),
                ("asr", "Trascrizione Qwen3-ASR", false),
                ("ctc", "Allineamento CTC", false),
                ("qwen", "Allineamento Qwen", false),
                ("combine", "Combinazione tempi", false),
                ("diar", "Diarizzazione Community-1", true),
            ]
        } else {
            vec![
                ("prepare", "Preparazione", false),
                ("asr", "Trascrizione Qwen3-ASR", false),
                ("qwen", "Allineamento Qwen", false),
                ("combine", "Combinazione tempi", false),
                ("diar", "Diarizzazione Community-1", true),
            ]
        };

        let mut failed: Option<String> = None;
        for (stage, label, is_diar) in stages {
            let status_name = if is_diar { "diarizing" } else { "transcribing" };
            let _ = self.meetings.set_status(&sid, status_name, false);
            if let Ok(mut rt) = self.meeting_runtime.lock() {
                rt.status = status_name.to_string();
                rt.processing_stage = label.to_string();
            }
            let rt_ref = &self.meeting_runtime;
            let res = run_xpu_worker_stage(
                &self.project_root,
                stage,
                &canonical_flac,
                work.path(),
                &self.paths.english_models_dir,
                None,
                num_speakers,
                &language,
                &self.whisper,
                &self.gpu_guard,
                cancel.clone(),
                |p| {
                    if let Ok(mut rt) = rt_ref.lock() {
                        if is_diar {
                            rt.diarization_progress = p;
                        } else {
                            rt.progress = p;
                        }
                    }
                },
            )
            .await;
            if let Err(err) = res {
                failed = Some(err);
                break;
            }
        }

        if let Some(err) = failed {
            let term = if cancel.is_cancelled() {
                "cancelled"
            } else {
                "error"
            };
            let _ = self.meetings.set_status(&sid, term, true);
            if let Ok(mut rt) = self.meeting_runtime.lock() {
                rt.status = term.to_string();
                rt.error = err;
            }
            return;
        }

        // Load `final.json` & `diarization.json`, run Rust `align_speakers`!
        let final_json: Value = fs::read_to_string(work.path().join("final.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let diar_json: Value = fs::read_to_string(work.path().join("diarization.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let segs = parse_whisper_segments(
            final_json
                .get("segments")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        );
        let exclusive: Vec<DiarizationTurn> = diar_json
            .get("exclusive")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let regular: Vec<DiarizationTurn> = diar_json
            .get("regular")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        let raw_text: String = segs
            .iter()
            .map(|s| s.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let _ = self.history.append_text(&sid, &raw_text);
        let _ = self.history.append_segments(&sid, &segs);

        let review = align_speakers(&segs, &exclusive, &regular);
        let _ = self.meetings.set_diarization(
            &sid,
            exclusive,
            review,
            Some(regular),
            Some(num_speakers),
        );
        let _ = self.meetings.set_status(&sid, "completed", true);
        if let Ok(mut rt) = self.meeting_runtime.lock() {
            rt.status = "completed".to_string();
            rt.progress = 100;
            rt.diarization_progress = 100;
            rt.processing_stage.clear();
        }
    }

    /// Reruns diarization on an existing meeting, stabilizing 1-to-1 speaker IDs
    /// and preserving manual text edits / speaker overrides (§5.7 #5).
    pub fn rerun_meeting_diarization(
        self: &Arc<Self>,
        session_id: String,
        num_speakers: u32,
    ) -> Result<(), String> {
        if self.is_busy() {
            return Err("Attendi la fine dell'attività corrente.".to_string());
        }
        let loaded = self
            .meetings
            .get(&session_id)
            .ok_or_else(|| "Riunione non trovata".to_string())?;
        let audio_path = self
            .meetings
            .recording_path(&session_id)
            .ok_or_else(|| "Audio della riunione non disponibile".to_string())?;

        let cancel = CancellationToken::new();
        if let Ok(mut c) = self.meeting_cancel.lock() {
            *c = Some(cancel.clone());
        }
        if let Ok(mut rt) = self.meeting_runtime.lock() {
            rt.id = session_id.clone();
            rt.status = "diarizing".to_string();
            rt.diarization_progress = 0;
        }
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(work) = tempfile::tempdir_in(&ctrl.paths.cache_dir) else {
                return;
            };
            let prep = run_xpu_worker_stage(
                &ctrl.project_root,
                "prepare_diar",
                &audio_path,
                work.path(),
                &ctrl.paths.english_models_dir,
                None,
                num_speakers,
                &loaded.session.language,
                &ctrl.whisper,
                &ctrl.gpu_guard,
                cancel.clone(),
                |_| {},
            )
            .await;
            if prep.is_err() {
                if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                    rt.status = "error".to_string();
                }
                return;
            }
            let diar = run_xpu_worker_stage(
                &ctrl.project_root,
                "diar",
                &audio_path,
                work.path(),
                &ctrl.paths.english_models_dir,
                None,
                num_speakers,
                &loaded.session.language,
                &ctrl.whisper,
                &ctrl.gpu_guard,
                cancel.clone(),
                |p| {
                    if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                        rt.diarization_progress = p;
                    }
                },
            )
            .await;
            if let Err(e) = diar {
                if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                    rt.status = "error".to_string();
                    rt.error = e;
                }
                return;
            }
            let diar_json: Value = fs::read_to_string(work.path().join("diarization.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let raw_exc: Vec<DiarizationTurn> = diar_json
                .get("exclusive")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let raw_reg: Vec<DiarizationTurn> = diar_json
                .get("regular")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();

            let stable_exc = stabilize_speaker_ids(&loaded.metadata.diarization_segments, &raw_exc);
            let stable_reg = stabilize_speaker_ids(&loaded.metadata.diarization_segments, &raw_reg);
            let new_review = align_speakers(&loaded.session.segments, &stable_exc, &stable_reg);
            let preserved = preserve_review_edits(&loaded.metadata.review_segments, &new_review);

            let _ = ctrl.meetings.set_diarization(
                &session_id,
                stable_exc,
                preserved,
                Some(stable_reg),
                Some(num_speakers),
            );
            if let Ok(mut rt) = ctrl.meeting_runtime.lock() {
                rt.status = "completed".to_string();
                rt.diarization_progress = 100;
            }
        });
        Ok(())
    }

    pub fn cancel_meeting(&self) {
        if let Ok(mut mc) = self.meeting_capture.lock()
            && let Some(active) = mc.take()
        {
            for (_s, rec, cap, lease, _) in active.tracks {
                cap.stop();
                if let Some(l) = lease {
                    l.close();
                }
                rec.abandon();
            }
            let _ = self
                .meetings
                .set_status(&active.session_id, "cancelled", true);
        }
        if let Ok(c) = self.meeting_cancel.lock()
            && let Some(tok) = c.as_ref()
        {
            tok.cancel();
        }
        if let Ok(mut rt) = self.meeting_runtime.lock() {
            rt.status = "cancelled".to_string();
        }
    }

    pub async fn ensure_whisper_started(&self, cancel: CancellationToken) -> Result<(), String> {
        if self.whisper.is_running() {
            return Ok(());
        }
        let _guard = self
            .gpu_guard
            .acquire_for_whisper()
            .map_err(|e| e.to_string())?;
        let cfg = self.settings();
        let model_path = self
            .whisper_models
            .cached_model_path(&cfg.model_size)
            .ok_or_else(|| {
                format!(
                    "Modello Whisper {} non installato. Scaricalo in Impostazioni.",
                    cfg.model_size
                )
            })?;
        let vad_path = if cfg.vad_filter {
            self.whisper_models.cached_vad_path()
        } else {
            None
        };
        self.whisper
            .start(&model_path, vad_path.as_deref(), cancel)
            .await
    }

    pub fn shutdown(&self) {
        self.log_buffer.info("Arresto ordinato UltraTranscribr...");
        self.stop_all_live(false);
        self.cancel_file_batch();
        self.cancel_meeting();
        self.player.stop_worker();
        self.whisper.stop();
    }
}

fn parse_whisper_segments(raw: &[Value]) -> Vec<TranscriptSegment> {
    raw.iter()
        .filter_map(|v| {
            let obj = v.as_object()?;
            let text = obj.get("text").and_then(Value::as_str)?.trim().to_string();
            if text.is_empty() {
                return None;
            }
            let (start, end) = ut_core::word_timing::segment_interval_json(v)?;
            let words: Vec<WordTiming> = obj
                .get("words")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|w| serde_json::from_value::<WordTiming>(w.clone()).ok())
                        .collect()
                })
                .unwrap_or_default();
            Some(TranscriptSegment {
                start,
                end,
                text,
                words,
                quality_issues: obj.get("quality_issues").cloned(),
                quality_recovery: obj.get("quality_recovery").cloned(),
            })
        })
        .collect()
}
