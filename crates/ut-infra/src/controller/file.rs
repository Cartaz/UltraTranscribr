//! File queue: progressive 30 s chunks with quality audit, bounded recovery and vocal isolation.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use ut_core::constants::{AsrModel, ProcessDefaults, SyclDefaults};
use ut_core::inference_scheduler::InferencePriority;
use ut_core::settings::{Settings, normalize_language};
use ut_core::text_dedup::{deduplicate_text, remove_chunk_overlap};
use ut_core::transcript_export::{TranscriptSegment, normalize_chunk_segments};
use ut_core::transcript_quality::{QualityIssue, quality_issues, should_accept_recovery};
use ut_core::word_timing::{WordTiming, segment_interval_json};

use super::{AppController, locked};
use crate::asr::{TranscribeRequest, encode_pcm16_to_wav};
use crate::history_store::TranscriptHistoryStore;
use crate::media::{convert_media_to_wav, decode_media_to_pcm16_file};
use crate::xpu_worker::{XpuStage, run_xpu_stage};

const MAX_ATTEMPTS: usize = 3;
const OVERLAP_WORDS: usize = 40;
const ISOLATION_PROGRESS: u32 = 48;
const RATE: usize = ProcessDefaults::SAMPLE_RATE as usize;
const RECOVERY_WINDOW: usize = 12 * RATE;
const RECOVERY_CONTEXT: usize = RATE;

#[derive(Debug, Clone)]
pub struct FileRequest {
    pub paths: Vec<PathBuf>,
    pub language: String,
    pub song_mode: bool,
    pub isolate_vocals: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileJob {
    pub id: String,
    pub path: PathBuf,
    pub language: String,
    pub model: String,
    pub song_mode: bool,
    pub isolate_vocals: bool,
    /// Origin recorded in history: `batch` for the queue, `recovery` for recovered audio.
    pub origin: String,
    pub status: String,
    pub progress: u32,
    pub session_id: Option<String>,
    pub error: String,
}

impl FileJob {
    pub fn is_finished(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "error" | "cancelled")
    }
}

/// What the File page shows: the queue plus the transcript of the most recent job.
#[derive(Debug, Clone, Default)]
pub struct FileSnapshot {
    pub jobs: Vec<FileJob>,
    pub active: Option<FileJob>,
    pub text: String,
    pub session_id: Option<String>,
    pub busy: bool,
}

#[derive(Default)]
pub(super) struct FileState {
    jobs: Vec<FileJob>,
    pending: VecDeque<String>,
    active_id: Option<String>,
    cancel: Option<CancellationToken>,
    text: String,
    session_id: Option<String>,
}

impl AppController {
    pub fn is_file_busy(&self) -> bool {
        locked(&self.file).cancel.is_some()
    }

    pub(super) fn is_file_session_active(&self, session_id: &str) -> bool {
        let state = locked(&self.file);
        state.cancel.is_some() && state.session_id.as_deref() == Some(session_id)
    }

    pub fn file_snapshot(&self) -> FileSnapshot {
        let state = locked(&self.file);
        FileSnapshot {
            jobs: state.jobs.clone(),
            active: state
                .active_id
                .as_ref()
                .and_then(|id| state.jobs.iter().find(|j| &j.id == id))
                .cloned(),
            text: state.text.clone(),
            session_id: state.session_id.clone(),
            busy: state.cancel.is_some(),
        }
    }

    pub fn clear_finished_file_queue(&self) {
        locked(&self.file).jobs.retain(|j| !j.is_finished());
    }

    pub fn clear_file_text(&self) {
        let mut state = locked(&self.file);
        state.text.clear();
        if state.cancel.is_none() {
            state.session_id = None;
        }
    }

    /// Validates every file before touching the queue, then appends and starts it.
    pub fn start_file_batch(self: &Arc<Self>, request: FileRequest) -> Result<(), String> {
        let cfg = self.settings();
        let language = if request.language.trim().is_empty() {
            cfg.language.clone()
        } else {
            request.language.clone()
        };
        let language = normalize_language(&language).map_err(|e| e.0)?;
        if request.paths.is_empty() {
            return Err("Seleziona almeno un file audio o video.".to_string());
        }
        if let Some(missing) = request.paths.iter().find(|p| !p.is_file()) {
            return Err(format!("File non trovato: {}", missing.display()));
        }
        let jobs = request
            .paths
            .into_iter()
            .map(|path| FileJob {
                id: uuid::Uuid::new_v4().simple().to_string(),
                path,
                language: language.clone(),
                model: AsrModel::Full.id().to_string(),
                song_mode: request.song_mode,
                isolate_vocals: request.song_mode && request.isolate_vocals,
                origin: "batch".to_string(),
                status: "queued".to_string(),
                progress: 0,
                session_id: None,
                error: String::new(),
            })
            .collect();
        self.enqueue_file_jobs(jobs)
    }

    /// Transcribes one audio saved after an interrupted Live session.
    pub fn transcribe_recovery(
        self: &Arc<Self>,
        path: &Path,
        language: &str,
    ) -> Result<(), String> {
        let audio = TranscriptHistoryStore::resolve_recovery_audio(path, &self.paths.cache_dir)?;
        if self.is_file_busy() {
            return Err("Attendi la fine della trascrizione file in corso.".to_string());
        }
        let cfg = self.settings();
        let language = normalize_language(if language.is_empty() {
            &cfg.language
        } else {
            language
        })
        .map_err(|e| e.0)?;
        self.enqueue_file_jobs(vec![FileJob {
            id: uuid::Uuid::new_v4().simple().to_string(),
            path: audio,
            language,
            model: AsrModel::Full.id().to_string(),
            song_mode: false,
            isolate_vocals: false,
            origin: "recovery".to_string(),
            status: "queued".to_string(),
            progress: 0,
            session_id: None,
            error: String::new(),
        }])
    }

    fn enqueue_file_jobs(self: &Arc<Self>, jobs: Vec<FileJob>) -> Result<(), String> {
        if self.is_shutting_down() {
            return Err("Chiusura in corso.".to_string());
        }
        if self.active_live_count() > 0 {
            return Err("Ferma le sessioni Live prima di trascrivere file.".to_string());
        }
        if self.is_meeting_busy() || self.is_batch_busy() {
            return Err("Attendi la fine della riunione prima di trascrivere file.".to_string());
        }
        let cancel = {
            let mut state = locked(&self.file);
            if state
                .cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err("Annullamento in corso: riprova tra un momento.".to_string());
            }
            for job in jobs {
                state.pending.push_back(job.id.clone());
                state.jobs.push(job);
            }
            if state.cancel.is_some() {
                return Ok(());
            }
            let cancel = CancellationToken::new();
            state.cancel = Some(cancel.clone());
            cancel
        };
        let ctrl = Arc::clone(self);
        tokio::spawn(async move { ctrl.run_file_queue(cancel).await });
        Ok(())
    }

    /// Cancels the active job and everything still queued.
    pub fn cancel_file_batch(&self) {
        let mut state = locked(&self.file);
        state.pending.clear();
        for job in state.jobs.iter_mut().filter(|j| j.status == "queued") {
            job.status = "cancelled".to_string();
        }
        if let Some(cancel) = &state.cancel {
            cancel.cancel();
        }
    }

    /// Removes one job that has not started yet.
    pub fn remove_queued_file(&self, job_id: &str) {
        let mut state = locked(&self.file);
        state.pending.retain(|id| id != job_id);
        state
            .jobs
            .retain(|j| j.id != job_id || (j.status != "queued" && !j.is_finished()));
    }

    fn update_file_job(&self, id: &str, update: impl FnOnce(&mut FileJob)) {
        if let Some(job) = locked(&self.file).jobs.iter_mut().find(|j| j.id == id) {
            update(job);
        }
    }

    async fn run_file_queue(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let next = {
                let mut state = locked(&self.file);
                let next = state
                    .pending
                    .pop_front()
                    .and_then(|id| state.jobs.iter().find(|j| j.id == id).cloned());
                state.active_id = next.as_ref().map(|j| j.id.clone());
                if next.is_none() && !cancel.is_cancelled() {
                    state.cancel = None;
                }
                next
            };
            let Some(job) = next else { break };
            self.update_file_job(&job.id, |j| j.status = "starting".to_string());
            {
                let mut state = locked(&self.file);
                state.text.clear();
                state.session_id = None;
            }
            let result = self.run_file_job(&job, &cancel).await;
            let (status, error) = match result {
                Ok(()) => ("completed", String::new()),
                Err(_) if cancel.is_cancelled() => ("cancelled", String::new()),
                Err(e) => ("error", e),
            };
            let session_id = locked(&self.file).session_id.clone();
            if let Some(id) = session_id
                && let Err(e) = self.history.set_status(&id, status, true)
            {
                self.notify_error(format!("Stato del file non salvato: {e}"));
            }
            self.update_file_job(&job.id, |j| {
                j.status = status.to_string();
                j.error = error.clone();
                if status == "completed" {
                    j.progress = 100;
                }
            });
            if !error.is_empty() {
                let name = job.path.file_name().unwrap_or_default().to_string_lossy();
                self.notify_error(format!("{name}: {error}"));
            }
        }
        // A cancelled request may still be running on the GPU: free it if nobody else is using it.
        if cancel.is_cancelled() {
            let ctrl = Arc::clone(&self);
            let stopped = tokio::task::spawn_blocking(move || ctrl.asr.stop_unused()).await;
            if let Ok(Err(e)) = stopped {
                self.notify_error(e);
            }
            locked(&self.file).cancel = None;
        }
    }

    async fn run_file_job(
        self: &Arc<Self>,
        job: &FileJob,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let cfg = Settings {
            language: job.language.clone(),
            ..self.settings()
        };
        let session_id = self.history.create_session(
            "file",
            &job.model,
            &job.language,
            &job.origin,
            &job.path.to_string_lossy(),
            "starting",
        )?;
        locked(&self.file).session_id = Some(session_id.clone());
        self.update_file_job(&job.id, |j| j.session_id = Some(session_id.clone()));

        // Inside the app cache: an hour of PCM does not belong in a tmpfs.
        let work = tempfile::Builder::new()
            .prefix("file-job-")
            .tempdir_in(&self.paths.cache_dir)
            .map_err(|e| e.to_string())?;
        let pcm_path = work.path().join("audio.pcm");
        let (total, start_progress) = if job.isolate_vocals {
            self.set_file_stage(&job.id, &session_id, "isolating_vocals");
            let total = self
                .isolate_vocals(job, work.path(), &pcm_path, cancel)
                .await?;
            (total, ISOLATION_PROGRESS)
        } else {
            self.set_file_stage(&job.id, &session_id, "preparing_file");
            (
                decode_pcm(job.path.clone(), pcm_path.clone(), cancel).await?,
                0,
            )
        };
        if cancel.is_cancelled() {
            return Err("Trascrizione annullata".to_string());
        }

        self.set_file_stage(&job.id, &session_id, "preparing_backend");
        let vad = cfg.vad_filter && !job.song_mode;
        let _user = self.file_backend(vad, cancel).await?;
        self.set_file_stage(&job.id, &session_id, "running");
        self.update_file_job(&job.id, |j| j.progress = start_progress);
        FileRun {
            ctrl: self,
            job,
            session_id: &session_id,
            cancel,
        }
        .transcribe(&pcm_path, total, start_progress)
        .await
    }

    /// Files need the full model. Dictation must not have its server restarted: next to it a File
    /// runs only if the full model is already loaded, whatever its VAD mode.
    async fn file_backend(
        &self,
        vad: bool,
        cancel: &CancellationToken,
    ) -> Result<crate::asr::AsrUser, String> {
        let dictating = self.is_dictating();
        if music_needs_engine_without_vad(dictating, vad, self.asr.server_vad_enabled()) {
            return Err(
                "Termina la dettatura: la modalità musica richiede il motore senza VAD".to_string(),
            );
        }
        self.ensure_backend(Some(AsrModel::Full), vad, dictating, true, cancel)
            .await
    }

    fn set_file_stage(&self, job_id: &str, session_id: &str, status: &str) {
        self.update_file_job(job_id, |j| j.status = status.to_string());
        if let Err(e) = self.history.set_status(session_id, status, false) {
            self.notify_error(format!("Stato del file non salvato: {e}"));
        }
    }

    /// HTDemucs on XPU only: there is no CPU fallback and no silent fallback to the full mix.
    async fn isolate_vocals(
        self: &Arc<Self>,
        job: &FileJob,
        work: &Path,
        pcm_path: &Path,
        cancel: &CancellationToken,
    ) -> Result<u64, String> {
        let mix = work.join("mix.wav");
        {
            let (input, output, token) = (job.path.clone(), mix.clone(), cancel.clone());
            tokio::task::spawn_blocking(move || convert_media_to_wav(&input, &output, &token))
                .await
                .map_err(|e| e.to_string())??;
        }
        let stage_dir = work.join("demucs");
        let gpu = self.acquire_engine().await?;
        let logs = self.paths.cache_dir.join("logs");
        run_xpu_stage(
            XpuStage {
                project_root: &self.project_root,
                stage: "demucs",
                source: &mix,
                work_dir: &stage_dir,
                models_dir: &self.paths.meeting_models_dir,
                diarization_models: None,
                speakers: 0,
                logs_dir: &logs,
            },
            &self.gpu_guard,
            cancel,
            |p| {
                self.update_file_job(&job.id, |j| {
                    j.progress = (p * ISOLATION_PROGRESS / 100).min(ISOLATION_PROGRESS);
                })
            },
        )
        .await?;
        drop(gpu);
        let vocals = std::fs::read_to_string(stage_dir.join("demucs.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                v.get("vocal_path")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
            })
            .filter(|p| p.is_file())
            .ok_or_else(|| "L'isolamento vocale non ha prodotto la traccia voce".to_string())?;
        decode_pcm(vocals, pcm_path.to_path_buf(), cancel).await
    }
}

pub(super) async fn decode_pcm(
    input: PathBuf,
    output: PathBuf,
    cancel: &CancellationToken,
) -> Result<u64, String> {
    let token = cancel.clone();
    tokio::task::spawn_blocking(move || decode_media_to_pcm16_file(&input, &output, &token))
        .await
        .map_err(|e| e.to_string())?
}

struct FileRun<'a> {
    ctrl: &'a AppController,
    job: &'a FileJob,
    session_id: &'a str,
    cancel: &'a CancellationToken,
}

impl FileRun<'_> {
    async fn transcribe(
        &self,
        pcm_path: &Path,
        total: u64,
        start_progress: u32,
    ) -> Result<(), String> {
        let chunk = (ProcessDefaults::FILE_SEGMENT_LENGTH_S * RATE as f64) as u64;
        let step = chunk - (ProcessDefaults::FILE_OVERLAP_DURATION_S * RATE as f64) as u64;
        let mut file = File::open(pcm_path).map_err(|e| e.to_string())?;
        let mut previous = String::new();
        let mut last_end = 0.0f64;
        let mut offset = 0u64;
        loop {
            if self.cancel.is_cancelled() {
                return Err("Trascrizione annullata".to_string());
            }
            let mut pcm = vec![0u8; (chunk.min(total - offset) * 2) as usize];
            file.seek(SeekFrom::Start(offset * 2))
                .and_then(|_| file.read_exact(&mut pcm))
                .map_err(|e| format!("Lettura audio fallita: {e}"))?;
            let chunk_start_s = offset as f64 / RATE as f64;
            let (mut text, raw_segments) = self.checked_chunk(&pcm, chunk_start_s).await?;
            if self.job.song_mode {
                text = deduplicate_text(&text, true);
            }
            let segments = normalize_chunk_segments(
                &parse_asr_segments(&raw_segments),
                chunk_start_s,
                last_end,
            );
            let timed_text = raw_segments
                .iter()
                .filter_map(|s| s.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            let fresh = if !raw_segments.is_empty() && compact(&text) == compact(&timed_text) {
                // Timing, not a matching phrase, establishes the overlap: an authentic repeated
                // sentence in a later window must survive.
                segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                remove_chunk_overlap(&previous, &text, OVERLAP_WORDS)
            };
            let fresh = fresh.trim();
            if !fresh.is_empty() {
                self.ctrl.history.append_text(self.session_id, fresh)?;
                previous = format!("{previous} {fresh}").trim().to_string();
                let mut state = locked(&self.ctrl.file);
                if !state.text.is_empty() {
                    state.text.push('\n');
                }
                state.text.push_str(fresh);
            }
            if !segments.is_empty() {
                last_end = segments.iter().map(|s| s.end).fold(last_end, f64::max);
                self.ctrl
                    .history
                    .append_segments(self.session_id, &segments)?;
            }
            let consumed = (offset + chunk).min(total);
            let span = f64::from(100 - start_progress);
            let progress = start_progress + (consumed as f64 / total as f64 * span) as u32;
            self.ctrl
                .update_file_job(&self.job.id, |j| j.progress = progress.min(99));
            if consumed >= total {
                return Ok(());
            }
            offset += step;
        }
    }

    async fn request(&self, pcm: &[u8]) -> Result<(String, Vec<Value>), String> {
        let wav = encode_pcm16_to_wav(pcm, ProcessDefaults::SAMPLE_RATE);
        let mut last_error = String::new();
        for attempt in 0..MAX_ATTEMPTS {
            let reply = self
                .ctrl
                .asr
                .transcribe(
                    TranscribeRequest {
                        wav: wav.clone(),
                        language: &self.job.language,
                        verbose: true,
                        priority: InferencePriority::Batch,
                        timeout: Duration::from_secs_f64(
                            SyclDefaults::FILE_CHUNK_REQUEST_TIMEOUT_S,
                        ),
                    },
                    self.cancel,
                )
                .await;
            match reply {
                Ok(r) => return Ok((r.text().to_string(), r.segments())),
                Err(e) => last_error = e,
            }
            if self.cancel.is_cancelled() || !self.ctrl.asr.is_running() {
                break;
            }
            if attempt + 1 < MAX_ATTEMPTS {
                tokio::time::sleep(Duration::from_secs_f64(
                    ProcessDefaults::TRANSCRIBE_RETRY_DELAY_S,
                ))
                .await;
            }
        }
        Err(format!("tratto non trascritto: {last_error}"))
    }

    /// One chunk plus, when it looks wrong, a single bounded retry with short windows.
    async fn checked_chunk(
        &self,
        pcm: &[u8],
        chunk_start_s: f64,
    ) -> Result<(String, Vec<Value>), String> {
        let (text, segments) = self.request(pcm).await?;
        if self.job.song_mode {
            return Ok((text, segments));
        }
        let initial = quality_issues(&text, &segments, pcm);
        if initial.is_empty() {
            return Ok((text, segments));
        }
        let candidate = self.short_window_pass(pcm).await;
        if self.cancel.is_cancelled() {
            return Err("Trascrizione annullata".to_string());
        }
        let candidate_values: Vec<Value> = candidate
            .segments
            .iter()
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect();
        let candidate_text = candidate
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let remaining = quality_issues(&candidate_text, &candidate_values, pcm);
        let accepted = !candidate.segments.is_empty()
            && should_accept_recovery(&initial, &remaining, &candidate_text, candidate.complete);
        self.record_quality(&initial, &remaining, accepted, chunk_start_s, pcm.len())?;

        let evidence = json!({
            "attempted": true,
            "accepted": accepted,
            "chunk_start_s": chunk_start_s,
            "original": {"text": text, "segments": segments},
            "candidate": {
                "text": candidate_text,
                "responses": candidate.responses,
                "segments": candidate_values,
            },
        });
        let (text, mut segments, unresolved) = if accepted {
            (candidate_text, candidate_values, remaining)
        } else {
            (text, segments, initial)
        };
        if let Some(first) = segments.first_mut().and_then(Value::as_object_mut) {
            first.insert("quality_recovery".to_string(), evidence);
            if !unresolved.is_empty() {
                let issues = unresolved.iter().map(QualityIssue::to_value).collect();
                first.insert("quality_issues".to_string(), Value::Array(issues));
            }
        }
        Ok((text, segments))
    }

    fn record_quality(
        &self,
        initial: &[QualityIssue],
        remaining: &[QualityIssue],
        accepted: bool,
        chunk_start_s: f64,
        pcm_bytes: usize,
    ) -> Result<(), String> {
        let unresolved = if accepted { remaining } else { initial };
        let reported = if unresolved.is_empty() {
            initial
        } else {
            unresolved
        };
        let duration = pcm_bytes as f64 / (2 * RATE) as f64;
        let payload: Vec<Value> = reported
            .iter()
            .map(|issue| {
                QualityIssue {
                    start: Some(chunk_start_s + issue.start.unwrap_or(0.0)),
                    end: Some(chunk_start_s + issue.end.unwrap_or(duration)),
                    recovered: Some(unresolved.is_empty()),
                    ..issue.clone()
                }
                .to_value()
            })
            .collect();
        self.ctrl
            .history
            .append_quality_issues(self.session_id, &payload)
    }

    async fn short_window_pass(&self, pcm: &[u8]) -> ShortWindows {
        let mut result = ShortWindows {
            complete: true,
            ..Default::default()
        };
        let total = pcm.len() / 2;
        for position in (0..total).step_by(RECOVERY_WINDOW) {
            let start = position.saturating_sub(RECOVERY_CONTEXT);
            let end = (position + RECOVERY_WINDOW).min(total);
            match self.request(&pcm[start * 2..end * 2]).await {
                Ok((text, segments)) => {
                    let timed: String = segments
                        .iter()
                        .filter_map(|s| s.get("text").and_then(Value::as_str))
                        .collect();
                    if !segments.is_empty() && compact(&text) != compact(&timed) {
                        result.complete = false;
                    }
                    let committed = result.segments.iter().map(|s| s.end).fold(0.0, f64::max);
                    result.segments.extend(normalize_chunk_segments(
                        &parse_asr_segments(&segments),
                        start as f64 / RATE as f64,
                        committed,
                    ));
                    result.responses.push(text);
                }
                Err(e) => {
                    // The first usable response and the location to review must survive.
                    tracing::warn!("Recupero del tratto non riuscito: {e}");
                    result.complete = false;
                    break;
                }
            }
        }
        result
    }
}

#[derive(Default)]
struct ShortWindows {
    segments: Vec<TranscriptSegment>,
    responses: Vec<String>,
    complete: bool,
}

fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

pub(super) fn parse_asr_segments(raw: &[Value]) -> Vec<TranscriptSegment> {
    raw.iter()
        .filter_map(|value| {
            let text = value.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            let (start, end) = segment_interval_json(value)?;
            let words = value
                .get("words")
                .and_then(Value::as_array)
                .map(|words| {
                    words
                        .iter()
                        .filter_map(|w| serde_json::from_value::<WordTiming>(w.clone()).ok())
                        .collect()
                })
                .unwrap_or_default();
            Some(TranscriptSegment {
                start,
                end,
                text: text.to_string(),
                words,
                quality_issues: value.get("quality_issues").cloned(),
                quality_recovery: value.get("quality_recovery").cloned(),
            })
        })
        .collect()
}

/// During a dictation the running engine keeps its mode: a VAD would cut the music out.
fn music_needs_engine_without_vad(dictating: bool, vad: bool, server_vad: bool) -> bool {
    dictating && !vad && server_vad
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::test_support::{Fixture, fixture, segments_reply, text_reply, tone};
    use ut_core::audio_math::pcm_f32_to_i16_le;

    fn wav(f: &Fixture, name: &str, seconds: f64) -> PathBuf {
        let mut pcm = Vec::new();
        pcm_f32_to_i16_le(&tone(seconds), &mut pcm);
        let path = f.ctrl.paths.data_dir.join(name);
        std::fs::write(&path, encode_pcm16_to_wav(&pcm, 16_000)).unwrap();
        path
    }

    fn request(paths: Vec<PathBuf>) -> FileRequest {
        FileRequest {
            paths,
            language: "it".to_string(),
            song_mode: false,
            isolate_vocals: false,
        }
    }

    async fn finished(f: &Fixture) -> Vec<FileJob> {
        for _ in 0..400 {
            if !f.ctrl.is_file_busy() {
                return f.ctrl.file_snapshot().jobs;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("coda file non terminata");
    }

    #[tokio::test]
    async fn chunks_join_on_timing_and_keep_real_repetitions() {
        let f = fixture(vec![
            segments_reply(&[(0.0, 15.0, "ciao a tutti"), (15.0, 29.5, " allora")]),
            // Second window starts at 28 s: its first segment was already committed.
            segments_reply(&[(0.0, 1.5, "allora"), (2.0, 12.0, " ciao a tutti")]),
        ])
        .await;
        let path = wav(&f, "a.wav", 40.0);
        f.ctrl.start_file_batch(request(vec![path])).unwrap();
        let jobs = finished(&f).await;
        assert_eq!(jobs[0].status, "completed", "{}", jobs[0].error);
        assert_eq!(jobs[0].progress, 100);
        let session = f
            .ctrl
            .history
            .get_session(jobs[0].session_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(session.status, "completed");
        assert_eq!(session.segments.len(), 3);
        assert_eq!(session.segments[2].start, 30.0);
        assert_eq!(
            session
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            "ciao a tutti allora ciao a tutti"
        );
    }

    #[tokio::test]
    async fn a_failing_file_does_not_stop_the_queue() {
        let f = fixture(vec![segments_reply(&[(0.0, 4.0, "bene")])]).await;
        let broken = f.ctrl.paths.data_dir.join("rotto.wav");
        std::fs::write(&broken, b"non audio").unwrap();
        let good = wav(&f, "buono.wav", 4.0);
        f.ctrl
            .start_file_batch(request(vec![broken, good]))
            .unwrap();
        let jobs = finished(&f).await;
        assert_eq!(jobs[0].status, "error");
        assert!(!jobs[0].error.is_empty());
        assert_eq!(jobs[1].status, "completed");
        assert_eq!(f.ctrl.file_snapshot().text, "bene");
        f.ctrl.clear_finished_file_queue();
        assert!(f.ctrl.file_snapshot().jobs.is_empty());
    }

    #[tokio::test]
    async fn missing_files_are_refused_before_queueing() {
        let f = fixture(vec![text_reply("")]).await;
        let good = wav(&f, "buono.wav", 1.0);
        let missing = f.ctrl.paths.data_dir.join("assente.wav");
        assert!(
            f.ctrl
                .start_file_batch(request(vec![good, missing]))
                .is_err()
        );
        assert!(f.ctrl.file_snapshot().jobs.is_empty());
    }

    #[tokio::test]
    async fn uncovered_audio_triggers_one_recovery_and_keeps_the_evidence() {
        let f = fixture(vec![
            segments_reply(&[(0.0, 2.0, "solo l'inizio")]),
            segments_reply(&[(0.0, 10.0, "tutto il discorso")]),
        ])
        .await;
        let path = wav(&f, "a.wav", 10.0);
        f.ctrl.start_file_batch(request(vec![path])).unwrap();
        let jobs = finished(&f).await;
        let id = jobs[0].session_id.clone().unwrap();
        let session = f.ctrl.history.get_session(&id).unwrap();
        assert_eq!(session.text.trim(), "tutto il discorso");
        let evidence = session.segments[0].quality_recovery.as_ref().unwrap();
        assert_eq!(evidence["accepted"], json!(true));
        assert_eq!(evidence["original"]["text"], json!("solo l'inizio"));
        let issues = f.ctrl.history.read_quality_issues(&id);
        assert_eq!(issues[0]["recovered"], json!(true));
        assert!(!f.requests.lock().unwrap()[1].contains("name=\"prompt\""));
    }

    #[tokio::test]
    async fn a_failed_recovery_keeps_the_first_response() {
        let f = fixture(vec![
            segments_reply(&[(0.0, 2.0, "solo l'inizio")]),
            segments_reply(&[(0.0, 2.0, "peggio")]),
        ])
        .await;
        let path = wav(&f, "a.wav", 10.0);
        f.ctrl.start_file_batch(request(vec![path])).unwrap();
        let jobs = finished(&f).await;
        let id = jobs[0].session_id.clone().unwrap();
        let session = f.ctrl.history.get_session(&id).unwrap();
        assert_eq!(session.text.trim(), "solo l'inizio");
        assert!(session.segments[0].quality_issues.is_some());
        assert_eq!(
            f.ctrl.history.read_quality_issues(&id)[0]["recovered"],
            json!(false)
        );
    }

    #[tokio::test]
    async fn cancelling_ends_the_active_job_and_the_queue() {
        let f = fixture(vec![None]).await;
        let (a, b) = (wav(&f, "a.wav", 4.0), wav(&f, "b.wav", 4.0));
        f.ctrl.start_file_batch(request(vec![a, b])).unwrap();
        for _ in 0..200 {
            if !f.requests.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        f.ctrl.cancel_file_batch();
        let jobs = finished(&f).await;
        assert!(jobs.iter().all(|j| j.status == "cancelled"), "{jobs:?}");
        assert_eq!(f.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn recovered_audio_must_come_from_the_cache() {
        let f = fixture(vec![segments_reply(&[(0.0, 4.0, "recuperato")])]).await;
        let outside = wav(&f, "recovery-x.wav", 4.0);
        assert!(f.ctrl.transcribe_recovery(&outside, "it").is_err());
        assert!(f.ctrl.delete_recovery(&outside).is_err());
        let inside = f.ctrl.paths.cache_dir.join("recovery-live-x.wav");
        std::fs::rename(&outside, &inside).unwrap();
        f.ctrl.transcribe_recovery(&inside, "it").unwrap();
        assert!(f.ctrl.delete_recovery(&inside).is_err(), "in use");
        let jobs = finished(&f).await;
        assert_eq!(jobs[0].status, "completed");
        let id = jobs[0].session_id.as_ref().unwrap();
        assert_eq!(f.ctrl.history.get_session(id).unwrap().source, "recovery");
        f.ctrl.delete_recovery(&inside).unwrap();
    }

    #[test]
    fn music_waits_for_a_dictation_that_holds_a_vad_engine() {
        assert!(music_needs_engine_without_vad(true, false, true));
        assert!(!music_needs_engine_without_vad(true, false, false));
        assert!(!music_needs_engine_without_vad(true, true, true));
        assert!(!music_needs_engine_without_vad(false, false, true));
    }
}
