//! Live sessions: capture → segments → ordered text, without losing audio on stop or failure.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;
use ut_core::audio_math::{pcm_f32_to_i16_le, rms_f32};
use ut_core::constants::{ProcessDefaults, SyclDefaults};
use ut_core::inference_scheduler::InferencePriority;
use ut_core::settings::Settings;
use ut_core::text_dedup::{deduplicate_text, remove_chunk_overlap};

use super::{AppController, locked};
use crate::audio::{AudioInventory, PulseCaptureHandle, StreamRouteLease, resolve_source};
use crate::buffer_manager::BufferManager;
use crate::recorder::MicrophoneRecorder;
use crate::whisper::{TranscribeRequest, encode_pcm16_to_wav, wav_header};

const MAX_ATTEMPTS: usize = 3;
const CONTEXT_CHARS: usize = 1200;
const PROMPT_CHARS: usize = 500;
const OVERLAP_WORDS: usize = 40;
pub(super) const CAPTURE_RATE: u32 = 48_000;

#[derive(Debug, Clone, Default)]
pub struct LiveSessionSnapshot {
    pub id: String,
    pub title: String,
    pub source: String,
    pub source_path: String,
    pub model: String,
    pub language: String,
    pub status: String,
    pub terminal: bool,
    pub text: String,
    pub buffer_level: u32,
    pub pending_audio_s: f64,
    pub spooled_chunks: usize,
    pub queue_wait_ms: u32,
    pub queue_peak_ms: u32,
    pub record_audio: bool,
    pub error: String,
}

#[derive(Default)]
struct Inputs {
    capture: Option<PulseCaptureHandle>,
    route: Option<StreamRouteLease>,
    recorder: Option<Arc<MicrophoneRecorder>>,
}

pub(super) struct LiveSession {
    id: String,
    settings: Settings,
    snapshot: Mutex<LiveSessionSnapshot>,
    buffer: BufferManager,
    inputs: Mutex<Inputs>,
    /// Set by any stop request: startup must not open the inputs afterwards.
    stopping: CancellationToken,
    /// Set by a stop without draining: the in-flight request is dropped, audio goes to recovery.
    abort: CancellationToken,
}

impl LiveSession {
    fn set(&self, update: impl FnOnce(&mut LiveSessionSnapshot)) {
        update(&mut locked(&self.snapshot));
    }

    fn is_terminal(&self) -> bool {
        locked(&self.snapshot).terminal
    }

    fn snapshot(&self) -> LiveSessionSnapshot {
        let mut snap = locked(&self.snapshot).clone();
        snap.buffer_level = self.buffer.buffer_level();
        snap.pending_audio_s = self.buffer.pending_seconds();
        snap.spooled_chunks = self.buffer.spooled_chunks();
        snap
    }

    /// Stops the capture first, then restores the routing and closes the recording. Idempotent;
    /// the lock makes every caller wait until the last captured sample is in the FIFO.
    fn close_inputs(&self) -> Result<(), String> {
        let mut inputs = locked(&self.inputs);
        if let Some(capture) = inputs.capture.take() {
            capture.stop();
        }
        if let Some(route) = inputs.route.take() {
            route.close();
        }
        self.buffer.close_input();
        match inputs.recorder.take() {
            Some(recorder) => recorder.finalize().map(|_| ()),
            None => Ok(()),
        }
    }
}

/// Groups captured samples into FIFO chunks; the tail is delivered when the capture ends.
struct ChunkFeeder {
    session: Arc<LiveSession>,
    pending: Vec<f32>,
    chunk: usize,
}

impl ChunkFeeder {
    fn new(session: Arc<LiveSession>) -> Self {
        Self {
            chunk: session.settings.chunk_samples().max(1),
            pending: Vec::new(),
            session,
        }
    }

    fn push(&mut self, samples: &[f32]) {
        self.pending.extend_from_slice(samples);
        if self.pending.len() >= self.chunk {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if let Err(e) = self.session.buffer.put(std::mem::take(&mut self.pending)) {
            tracing::error!("Coda audio Live non scrivibile: {e}");
            self.session
                .set(|s| s.error = format!("coda audio non scrivibile: {e}"));
        }
    }
}

impl Drop for ChunkFeeder {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Where a Live or Meeting source reads from; holds the routing of isolated applications.
pub(super) struct ResolvedInput {
    pub source: Option<String>,
    pub route: Option<StreamRouteLease>,
    pub label: String,
}

/// Opens the selected input (blocking: PulseAudio queries and stream routing).
pub(super) fn open_input(
    inventory: &AudioInventory,
    settings: &Settings,
    routes_path: PathBuf,
    source: &str,
    selected: &str,
) -> Result<ResolvedInput, String> {
    if source == "application" {
        let stream_id: u32 = selected
            .trim()
            .parse()
            .map_err(|_| "Seleziona uno stream applicazione".to_string())?;
        let route = StreamRouteLease::isolate(stream_id, routes_path)?;
        return Ok(ResolvedInput {
            source: Some(route.monitor_name.clone()),
            label: route.selected.display_name(),
            route: Some(route),
        });
    }
    let name = resolve_source(
        inventory,
        source,
        selected,
        settings.sink_name.as_deref(),
        &settings.sink_search_keyword,
    )?;
    let devices = if source == "system" {
        &inventory.monitors
    } else {
        &inventory.microphones
    };
    let label = name
        .as_ref()
        .map(|n| {
            devices
                .iter()
                .find(|d| &d.name == n)
                .map(|d| d.description.clone())
                .unwrap_or_else(|| n.clone())
        })
        .unwrap_or_else(|| "Microfono predefinito".to_string());
    Ok(ResolvedInput {
        source: name,
        route: None,
        label,
    })
}

impl AppController {
    pub fn active_live_count(&self) -> usize {
        locked(&self.live)
            .iter()
            .filter(|s| !s.is_terminal())
            .count()
    }

    pub fn live_sessions_snapshot(&self) -> Vec<LiveSessionSnapshot> {
        locked(&self.live).iter().map(|s| s.snapshot()).collect()
    }

    pub(super) fn is_live_session_active(&self, id: &str) -> bool {
        locked(&self.live)
            .iter()
            .any(|s| s.id == id && !s.is_terminal())
    }

    pub fn remove_live_session(&self, id: &str) {
        locked(&self.live).retain(|s| s.id != id || !s.is_terminal());
    }

    pub(super) fn retitle_live_session(&self, id: &str, title: &str) {
        for session in locked(&self.live).iter().filter(|s| s.id == id) {
            session.set(|s| s.title = title.to_string());
        }
    }

    /// Creates one Live session; the backend and the inputs are prepared in background.
    pub fn start_live_session(
        self: &Arc<Self>,
        source: &str,
        selected_input: &str,
        language: &str,
        record_audio: bool,
    ) -> Result<String, String> {
        if self.is_shutting_down() {
            return Err("Chiusura in corso.".to_string());
        }
        if self.is_file_busy() || self.is_meeting_busy() || self.is_batch_busy() {
            return Err(
                "Attendi la fine della trascrizione File o Riunioni prima di avviare Live."
                    .to_string(),
            );
        }
        if source == "application" && selected_input.trim().parse::<u32>().is_err() {
            return Err("Seleziona uno stream applicazione".to_string());
        }
        let settings = self.settings();
        let id = self.history.create_session(
            "live",
            &settings.model_size,
            language,
            source,
            selected_input,
            "starting",
        )?;
        let record_audio = record_audio && source == "microphone";
        let session = Arc::new(LiveSession {
            snapshot: Mutex::new(LiveSessionSnapshot {
                id: id.clone(),
                source: source.to_string(),
                source_path: selected_input.to_string(),
                model: settings.model_size.clone(),
                language: language.to_string(),
                status: "starting".to_string(),
                record_audio,
                ..Default::default()
            }),
            buffer: BufferManager::new(
                settings.buffer_warn_threshold as usize,
                ProcessDefaults::BUFFER_MAX_MEMORY_CHUNKS,
            )?,
            id: id.clone(),
            settings,
            inputs: Mutex::new(Inputs::default()),
            stopping: CancellationToken::new(),
            abort: CancellationToken::new(),
        });
        locked(&self.live).push(Arc::clone(&session));

        let ctrl = Arc::clone(self);
        let selected = selected_input.to_string();
        tokio::spawn(async move { ctrl.run_live(session, selected).await });
        Ok(id)
    }

    /// Stops one session: draining transcribes what was already captured, otherwise that audio is
    /// kept as a recovery file.
    pub fn stop_live_session(self: &Arc<Self>, id: &str, drain: bool) {
        let Some(session) = locked(&self.live)
            .iter()
            .find(|s| s.id == id && !s.is_terminal())
            .cloned()
        else {
            return;
        };
        session.stopping.cancel();
        if !drain {
            session.abort.cancel();
        }
        self.set_live_status(&session, if drain { "draining" } else { "stopping" });
        // Joining the capture thread and encoding the recording must not block the UI.
        let ctrl = Arc::clone(self);
        std::thread::spawn(move || ctrl.close_live_inputs(&session));
    }

    pub fn stop_all_live(self: &Arc<Self>, drain: bool) {
        for session in self.running_live() {
            self.stop_live_session(&session.id, drain);
        }
    }

    /// Shutdown: returns once every recording is stored.
    pub(super) fn close_all_live(&self) {
        for session in self.running_live() {
            session.stopping.cancel();
            session.abort.cancel();
            self.close_live_inputs(&session);
        }
    }

    fn running_live(&self) -> Vec<Arc<LiveSession>> {
        locked(&self.live)
            .iter()
            .filter(|s| !s.is_terminal())
            .cloned()
            .collect()
    }

    fn close_live_inputs(&self, session: &LiveSession) {
        if let Err(e) = session.close_inputs() {
            self.notify_error(format!("Registrazione del microfono non finalizzata: {e}"));
        }
    }

    fn set_live_status(&self, session: &LiveSession, status: &str) {
        {
            let mut snap = locked(&session.snapshot);
            if snap.terminal {
                return;
            }
            snap.status = status.to_string();
        }
        if let Err(e) = self.history.set_status(&session.id, status, false) {
            self.notify_error(format!("Stato della sessione non salvato: {e}"));
        }
    }

    async fn run_live(self: Arc<Self>, session: Arc<LiveSession>, selected: String) {
        let outcome = match self.start_live_inputs(&session, selected).await {
            Ok(Some(user)) => {
                let outcome = self.live_loop(&session).await;
                drop(user);
                outcome
            }
            Ok(None) => Ok(LiveEnd::Stopped),
            Err(e) => Err(e),
        };
        let closing = {
            let (ctrl, session) = (Arc::clone(&self), Arc::clone(&session));
            tokio::task::spawn_blocking(move || ctrl.close_live_inputs(&session))
        };
        let _ = closing.await;

        let (status, error) = match outcome {
            Ok(LiveEnd::Drained) => ("completed", String::new()),
            Ok(LiveEnd::Stopped) => ("stopped", String::new()),
            Err(e) => ("error", e),
        };
        // A capture failure closes the input: what was heard is still transcribed, as an error.
        let capture_error = locked(&session.snapshot).error.clone();
        let (status, error) = if error.is_empty() && !capture_error.is_empty() {
            ("error", capture_error)
        } else {
            (status, error)
        };
        if let Err(e) = self.history.set_status(&session.id, status, true) {
            self.notify_error(format!("Chiusura della sessione non salvata: {e}"));
        }
        session.set(|s| {
            s.status = status.to_string();
            s.terminal = true;
            s.error = error.clone();
        });
        if error.is_empty() {
            self.info("Sessione Live terminata");
        } else {
            self.notify_error(format!("Sessione Live: {error}"));
        }
    }

    /// `None` when the session was stopped before the inputs were opened.
    async fn start_live_inputs(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        selected: String,
    ) -> Result<Option<crate::whisper::WhisperUser>, String> {
        self.set_live_status(session, "preparing_backend");
        let cfg = &session.settings;
        let user = match self
            .ensure_backend(
                cfg,
                cfg.vad_filter,
                self.is_dictating(),
                true,
                &session.stopping,
            )
            .await
        {
            Ok(user) => user,
            Err(_) if session.stopping.is_cancelled() => return Ok(None),
            Err(e) => return Err(e),
        };
        if session.stopping.is_cancelled() {
            return Ok(None);
        }
        let source = locked(&session.snapshot).source.clone();
        if source == "application" {
            self.set_live_status(session, "isolating");
        }
        let (ctrl, opened) = (Arc::clone(self), Arc::clone(session));
        let started =
            tokio::task::spawn_blocking(move || ctrl.open_live_inputs(&opened, &source, &selected))
                .await
                .map_err(|e| e.to_string())??;
        if started {
            self.set_live_status(session, "running");
            Ok(Some(user))
        } else {
            Ok(None)
        }
    }

    fn open_live_inputs(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        source: &str,
        selected: &str,
    ) -> Result<bool, String> {
        let input = open_input(
            &self.query_audio_inventory(),
            &session.settings,
            self.paths.audio_routes_path.clone(),
            source,
            selected,
        )?;
        session.set(|s| s.source_path = input.label.clone());
        let recorder = if locked(&session.snapshot).record_audio {
            let recorder = Arc::new(MicrophoneRecorder::new(
                session.id.clone(),
                self.paths.recordings_dir.clone(),
                ProcessDefaults::SAMPLE_RATE,
            ));
            recorder.start()?;
            Some(recorder)
        } else {
            None
        };

        // Holding the lock makes a concurrent stop either see the capture or prevent it.
        let mut inputs = locked(&session.inputs);
        if session.stopping.is_cancelled() {
            drop(inputs);
            if let Some(route) = input.route {
                route.close();
            }
            if let Some(recorder) = recorder {
                let _ = recorder.finalize();
            }
            return Ok(false);
        }
        let mut feeder = ChunkFeeder::new(Arc::clone(session));
        let capture_recorder = recorder.clone();
        let mut recorder_failed = false;
        let notifier = Arc::clone(self);
        let fatal_ctrl = Arc::clone(self);
        let fatal_session = Arc::clone(session);
        let capture = PulseCaptureHandle::spawn(
            input.source,
            CAPTURE_RATE,
            ProcessDefaults::SAMPLE_RATE,
            move |samples| {
                if let Some(recorder) = &capture_recorder
                    && !recorder_failed
                    && let Err(e) = recorder.write(samples)
                {
                    recorder_failed = true;
                    notifier.notify_error(format!("Registrazione del microfono interrotta: {e}"));
                }
                feeder.push(samples);
            },
            move |error| {
                fatal_session.set(|s| s.error = error.clone());
                // Never join the capture thread from itself.
                std::thread::spawn(move || {
                    fatal_session.stopping.cancel();
                    fatal_ctrl.close_live_inputs(&fatal_session);
                });
            },
        )?;
        *inputs = Inputs {
            capture: Some(capture),
            route: input.route,
            recorder,
        };
        Ok(true)
    }

    async fn live_loop(self: &Arc<Self>, session: &Arc<LiveSession>) -> Result<LiveEnd, String> {
        let mut segmenter = Segmenter::new(session.settings.chunk_ms);
        let result = self.transcribe_live(session, &mut segmenter).await;
        if !matches!(result, Ok(LiveEnd::Drained)) {
            // The capture must be closed before draining, or its tail would be lost.
            let (ctrl, closing) = (Arc::clone(self), Arc::clone(session));
            let _ = tokio::task::spawn_blocking(move || ctrl.close_live_inputs(&closing)).await;
            match persist_recovery(session, &segmenter, &self.paths.cache_dir) {
                Ok(Some(_)) => self.notify_error(
                    "Audio Live non trascritto salvato: lo trovi in Cronologia, sezione “Audio non trascritto”.",
                ),
                Ok(None) => {}
                Err(e) => self.notify_error(format!(
                    "Impossibile salvare l'audio residuo, verifica lo spazio su disco: {e}"
                )),
            }
        }
        result
    }

    async fn transcribe_live(
        &self,
        session: &Arc<LiveSession>,
        segmenter: &mut Segmenter,
    ) -> Result<LiveEnd, String> {
        loop {
            if session.abort.is_cancelled() {
                return Ok(LiveEnd::Stopped);
            }
            let reader = Arc::clone(session);
            let chunk = tokio::task::spawn_blocking(move || {
                reader.buffer.get(Some(Duration::from_millis(500)))
            })
            .await
            .map_err(|e| e.to_string())??;
            match chunk {
                Some(chunk) => {
                    if segmenter.push(chunk, session.buffer.pending_seconds())
                        && !self.flush_segment(session, segmenter, false).await?
                    {
                        return Ok(LiveEnd::Stopped);
                    }
                }
                None if session.buffer.is_input_closed() && session.buffer.qsize() == 0 => {
                    return Ok(if self.flush_segment(session, segmenter, true).await? {
                        LiveEnd::Drained
                    } else {
                        LiveEnd::Stopped
                    });
                }
                None => {}
            }
        }
    }

    /// `false` when the request was abandoned because of a stop without draining.
    async fn flush_segment(
        &self,
        session: &LiveSession,
        segmenter: &mut Segmenter,
        is_final: bool,
    ) -> Result<bool, String> {
        if segmenter.segment.is_empty() {
            return Ok(true);
        }
        let audio = segmenter.audio();
        if !is_silent(&audio) {
            let Some(text) = self
                .transcribe_live_segment(session, segmenter, &audio)
                .await?
            else {
                return Ok(false);
            };
            let fresh = deduplicate_text(
                &remove_chunk_overlap(&segmenter.context, &text, OVERLAP_WORDS),
                false,
            );
            if !fresh.is_empty() {
                self.history
                    .append_text(&session.id, &fresh)
                    .map_err(|e| format!("salvataggio del testo fallito: {e}"))?;
                session.set(|s| {
                    if !s.text.is_empty() {
                        s.text.push('\n');
                    }
                    s.text.push_str(&fresh);
                });
                segmenter.remember(&fresh);
            }
        }
        segmenter.commit(is_final);
        Ok(true)
    }

    async fn transcribe_live_segment(
        &self,
        session: &LiveSession,
        segmenter: &Segmenter,
        audio: &[f32],
    ) -> Result<Option<String>, String> {
        let mut pcm = Vec::with_capacity(audio.len() * 2);
        pcm_f32_to_i16_le(audio, &mut pcm);
        let wav = encode_pcm16_to_wav(&pcm, ProcessDefaults::SAMPLE_RATE);
        let prompt = tail_chars(&segmenter.context, PROMPT_CHARS);
        let language = locked(&session.snapshot).language.clone();
        let mut last_error = String::new();
        for attempt in 0..MAX_ATTEMPTS {
            let result = self
                .whisper
                .transcribe(
                    TranscribeRequest {
                        wav: wav.clone(),
                        language: &language,
                        prompt: (!prompt.is_empty()).then_some(prompt.as_str()),
                        verbose: false,
                        priority: InferencePriority::Live,
                        timeout: Duration::from_secs_f64(SyclDefaults::LIVE_REQUEST_TIMEOUT_S),
                    },
                    &session.abort,
                )
                .await;
            if session.abort.is_cancelled() {
                return Ok(None);
            }
            match result {
                Ok(reply) => {
                    let wait = reply.queue_wait_ms.max(0.0) as u32;
                    session.set(|s| {
                        s.queue_wait_ms = wait;
                        s.queue_peak_ms = s.queue_peak_ms.max(wait);
                    });
                    return Ok(Some(reply.text().to_string()));
                }
                Err(e) => {
                    tracing::warn!("Segmento Live, tentativo {}: {e}", attempt + 1);
                    last_error = e;
                }
            }
            if attempt + 1 < MAX_ATTEMPTS {
                tokio::select! {
                    () = session.abort.cancelled() => return Ok(None),
                    () = tokio::time::sleep(Duration::from_secs_f64(
                        ProcessDefaults::TRANSCRIBE_RETRY_DELAY_S,
                    )) => {}
                }
            }
        }
        Err(format!(
            "segmento non trascritto dopo {MAX_ATTEMPTS} tentativi: {last_error}"
        ))
    }
}

enum LiveEnd {
    Drained,
    Stopped,
}

/// Accumulates captured audio into segments that carry 2 s of already transcribed context.
struct Segmenter {
    overlap: Vec<f32>,
    segment: Vec<f32>,
    target: usize,
    catch_up: usize,
    context: String,
}

impl Segmenter {
    fn new(chunk_ms: u32) -> Self {
        let rate = f64::from(ProcessDefaults::SAMPLE_RATE);
        let catch_up = (ProcessDefaults::FILE_SEGMENT_LENGTH_S
            - ProcessDefaults::OVERLAP_DURATION_S
            - f64::from(chunk_ms) / 1000.0)
            .max(ProcessDefaults::SEGMENT_LENGTH_S);
        Self {
            overlap: Vec::new(),
            segment: Vec::new(),
            target: Self::default_target(),
            catch_up: (catch_up * rate) as usize,
            context: String::new(),
        }
    }

    fn default_target() -> usize {
        (ProcessDefaults::SEGMENT_LENGTH_S * f64::from(ProcessDefaults::SAMPLE_RATE)) as usize
    }

    /// Adds a chunk; true when the segment is long enough to transcribe. A backlog is caught up
    /// with longer segments instead of making normal capture wait.
    fn push(&mut self, chunk: Vec<f32>, pending_s: f64) -> bool {
        if self.segment.is_empty() {
            let queued = (pending_s * f64::from(ProcessDefaults::SAMPLE_RATE)) as usize;
            self.target = Self::default_target().max(self.catch_up.min(queued + chunk.len()));
        }
        self.segment.extend_from_slice(&chunk);
        self.segment.len() >= self.target
    }

    fn audio(&self) -> Vec<f32> {
        let mut audio = Vec::with_capacity(self.overlap.len() + self.segment.len());
        audio.extend_from_slice(&self.overlap);
        audio.extend_from_slice(&self.segment);
        audio
    }

    fn commit(&mut self, is_final: bool) {
        let keep = (ProcessDefaults::OVERLAP_DURATION_S * f64::from(ProcessDefaults::SAMPLE_RATE))
            as usize;
        self.overlap = if !is_final && self.segment.len() > keep {
            self.segment[self.segment.len() - keep..].to_vec()
        } else {
            Vec::new()
        };
        self.segment.clear();
    }

    fn remember(&mut self, text: &str) {
        let joined = format!("{} {text}", self.context);
        self.context = tail_chars(joined.trim(), CONTEXT_CHARS);
    }
}

pub(super) fn tail_chars(text: &str, count: usize) -> String {
    let skip = text.chars().count().saturating_sub(count);
    text.chars().skip(skip).collect()
}

/// Quiet microphones must not be cut: silence is judged on the loudest half second.
fn is_silent(audio: &[f32]) -> bool {
    audio
        .chunks(ProcessDefaults::SAMPLE_RATE as usize / 2)
        .map(rms_f32)
        .fold(0.0, f32::max)
        < ProcessDefaults::SILENCE_RMS_THRESHOLD
}

/// Saves what was captured but not transcribed, preceded by its context.
fn persist_recovery(
    session: &LiveSession,
    segmenter: &Segmenter,
    cache_dir: &std::path::Path,
) -> Result<Option<PathBuf>, String> {
    let mut parts: VecDeque<Vec<f32>> = VecDeque::new();
    if !segmenter.segment.is_empty() {
        parts.push_back(segmenter.segment.clone());
    }
    let mut next = || -> Result<Option<Vec<f32>>, String> {
        match parts.pop_front() {
            Some(part) => Ok(Some(part)),
            None => session.buffer.get(Some(Duration::ZERO)),
        }
    };
    let Some(first) = next()? else {
        return Ok(None);
    };
    fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let target = cache_dir.join(format!("recovery-live-{}-{stamp}.wav", session.id));
    let temporary = target.with_extension("wav.tmp");
    let written = (|| -> Result<(), String> {
        let io = |e: std::io::Error| e.to_string();
        let mut file = File::create(&temporary).map_err(io)?;
        file.write_all(&wav_header(0, ProcessDefaults::SAMPLE_RATE))
            .map_err(io)?;
        let mut bytes = 0u32;
        let mut part = Some(segmenter.overlap.clone());
        let mut following = Some(first);
        while let Some(samples) = part {
            let mut pcm = Vec::with_capacity(samples.len() * 2);
            pcm_f32_to_i16_le(&samples, &mut pcm);
            file.write_all(&pcm).map_err(io)?;
            bytes = bytes.saturating_add(pcm.len() as u32);
            part = match following.take() {
                Some(p) => Some(p),
                None => next()?,
            };
        }
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        file.write_all(&wav_header(bytes, ProcessDefaults::SAMPLE_RATE))
            .map_err(io)?;
        file.sync_all().map_err(io)
    })();
    let result = written.and_then(|()| fs::rename(&temporary, &target).map_err(|e| e.to_string()));
    if let Err(e) = result {
        let _ = fs::remove_file(&temporary);
        return Err(e);
    }
    Ok(Some(target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::test_support::{Fixture, fixture, text_reply, tone};

    fn session(f: &Fixture) -> Arc<LiveSession> {
        let settings = Settings::default();
        let id = f
            .ctrl
            .history
            .create_session("live", "large-v3", "it", "microphone", "", "running")
            .unwrap();
        Arc::new(LiveSession {
            snapshot: Mutex::new(LiveSessionSnapshot {
                id: id.clone(),
                language: "it".to_string(),
                ..Default::default()
            }),
            buffer: BufferManager::new(20, 2).unwrap(),
            id,
            settings,
            inputs: Mutex::new(Inputs::default()),
            stopping: CancellationToken::new(),
            abort: CancellationToken::new(),
        })
    }

    fn recovery_seconds(f: &Fixture) -> Vec<f64> {
        f.ctrl
            .list_recovery_wavs()
            .iter()
            .map(|e| (e.size_bytes - 44) as f64 / 32_000.0)
            .collect()
    }

    #[tokio::test]
    async fn draining_transcribes_everything_in_order() {
        let f = fixture(vec![
            text_reply("prima parte"),
            text_reply("prima parte seconda parte"),
        ])
        .await;
        let s = session(&f);
        for _ in 0..12 {
            s.buffer.put(tone(3.0)).unwrap();
        }
        s.buffer.close_input();
        assert!(matches!(f.ctrl.live_loop(&s).await, Ok(LiveEnd::Drained)));
        let text = f.ctrl.history.get_session(&s.id).unwrap().text;
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>().join(" "),
            "prima parte seconda parte",
            "the overlap is not repeated"
        );
        let requests = f.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "one 27 s catch-up block, then the rest");
        assert!(requests[1].contains("prima parte"), "context is the prompt");
        assert!(f.ctrl.list_recovery_wavs().is_empty());
    }

    #[tokio::test]
    async fn one_failed_request_is_retried() {
        let f = fixture(vec![None, text_reply("ce l'ho fatta")]).await;
        let s = session(&f);
        s.buffer.put(tone(3.0)).unwrap();
        s.buffer.close_input();
        assert!(matches!(f.ctrl.live_loop(&s).await, Ok(LiveEnd::Drained)));
        assert_eq!(f.requests.lock().unwrap().len(), 2);
        assert_eq!(locked(&s.snapshot).text, "ce l'ho fatta");
    }

    #[tokio::test]
    async fn a_dead_server_leaves_all_the_audio_to_recover() {
        let f = fixture(vec![None]).await;
        let s = session(&f);
        s.buffer.put(tone(11.0)).unwrap();
        s.buffer.put(tone(4.0)).unwrap();
        assert!(f.ctrl.live_loop(&s).await.is_err());
        assert_eq!(recovery_seconds(&f), [15.0]);
        assert_eq!(f.ctrl.take_notifications().len(), 1);
    }

    #[tokio::test]
    async fn stopping_without_draining_keeps_the_audio() {
        let f = fixture(vec![text_reply("mai usato")]).await;
        let s = session(&f);
        s.buffer.put(tone(5.0)).unwrap();
        s.abort.cancel();
        assert!(matches!(f.ctrl.live_loop(&s).await, Ok(LiveEnd::Stopped)));
        assert_eq!(recovery_seconds(&f), [5.0]);
        assert!(f.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn silence_is_never_sent() {
        let f = fixture(vec![text_reply("allucinazione")]).await;
        let s = session(&f);
        s.buffer.put(vec![0.0; 16_000 * 12]).unwrap();
        s.buffer.close_input();
        assert!(matches!(f.ctrl.live_loop(&s).await, Ok(LiveEnd::Drained)));
        assert!(f.requests.lock().unwrap().is_empty());
        assert!(f.ctrl.list_recovery_wavs().is_empty());
    }

    #[test]
    fn segments_grow_to_catch_up_with_a_backlog() {
        let mut live = Segmenter::new(3_000);
        assert!(!live.push(vec![0.1; 48_000], 0.0));
        assert!(!live.push(vec![0.1; 96_000], 0.0));
        assert!(live.push(vec![0.1; 16_000], 0.0), "10 s with no backlog");

        let mut late = Segmenter::new(3_000);
        assert!(!late.push(vec![0.1; 48_000], 60.0));
        assert!(!late.push(vec![0.1; 48_000 * 7], 60.0));
        assert!(late.push(vec![0.1; 16_000], 60.0), "25 s catch-up block");
    }

    #[test]
    fn overlap_follows_the_committed_segment() {
        let mut s = Segmenter::new(3_000);
        s.push((0..160_000).map(|i| i as f32).collect(), 0.0);
        s.commit(false);
        assert_eq!(s.overlap.len(), 32_000);
        assert_eq!(s.overlap[0], 128_000.0);
        s.push(vec![0.0; 10], 0.0);
        assert_eq!(s.audio().len(), 32_010);
        s.commit(true);
        assert!(s.overlap.is_empty());
    }

    #[test]
    fn one_spoken_half_second_is_not_silence() {
        let mut audio = vec![0.0f32; 160_000];
        assert!(is_silent(&audio));
        for v in &mut audio[40_000..48_000] {
            *v = 0.02;
        }
        assert!(!is_silent(&audio));
    }
}
