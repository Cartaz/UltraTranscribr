//! Dictation: growing-window requests that type only words two hypotheses agree on.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use ut_core::audio_math::{pcm_f32_to_i16_le, rms_f32};
use ut_core::constants::{AsrModel, DictationDefaults, ProcessDefaults};
use ut_core::dictation_metrics::DictationMetricsTracker;
use ut_core::dictation_stability::{StablePrefixCommitter, StablePrefixUpdate};
use ut_core::inference_scheduler::InferencePriority;
use ut_core::settings::Settings;

use super::live::CAPTURE_RATE;
use super::{AppController, locked};
use crate::asr::{TranscribeRequest, encode_pcm16_to_wav};
use crate::audio::PulseCaptureHandle;
use crate::buffer_manager::BufferManager;

const RATE: usize = ProcessDefaults::SAMPLE_RATE as usize;
const WINDOW: usize = samples(DictationDefaults::WINDOW_MS);
const HARD_CAP: usize = samples(DictationDefaults::WINDOW_HARD_CAP_MS);
const STEP: usize = samples(DictationDefaults::STEP_MS);
const MIN_AUDIO: usize = samples(DictationDefaults::MIN_AUDIO_MS);
const FRAME: usize = RATE / 10;
const SPEECH_MARGIN: usize = RATE * 3 / 10;
/// Silence kept on each side of a shortened pause.
const PAUSE_KEPT: usize = RATE;

const fn samples(ms: u32) -> usize {
    RATE * ms as usize / 1000
}

#[derive(Debug, Clone, PartialEq)]
pub enum DictationEvent {
    Starting,
    Listening,
    Finalizing,
    Idle,
    /// Words both of the last two hypotheses agree on.
    Committed(String),
    /// Words still subject to change.
    Pending(String),
    Final(String),
    Error(String),
}

pub type DictationEvents = mpsc::UnboundedSender<DictationEvent>;

pub(super) struct DictationHandle {
    session: Arc<DictationSession>,
    /// The shortcut was pressed again while the previous dictation was finalizing.
    restart: bool,
}

struct DictationSession {
    settings: Settings,
    events: DictationEvents,
    buffer: BufferManager,
    capture: Mutex<Option<PulseCaptureHandle>>,
    stopping: CancellationToken,
    abort: CancellationToken,
    failed: AtomicBool,
    loud_blocks: AtomicUsize,
    started: Instant,
    metrics: Mutex<DictationMetricsTracker>,
}

impl DictationSession {
    fn emit(&self, event: DictationEvent) {
        let status = match &event {
            DictationEvent::Listening => Some("listening"),
            DictationEvent::Finalizing => Some("finalizing"),
            DictationEvent::Committed(text) => {
                locked(&self.metrics).on_text_committed(text, self.now());
                None
            }
            _ => None,
        };
        if let Some(status) = status {
            let _ = locked(&self.metrics).on_session_status(status, self.now());
        }
        let _ = self.events.send(event);
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// One loud block alone is more likely the click of a key.
    fn heard_something(&self) -> bool {
        self.loud_blocks.load(Ordering::SeqCst) > 1
    }

    fn stop(&self) {
        let mut capture = locked(&self.capture);
        self.stopping.cancel();
        if let Some(capture) = capture.take() {
            capture.stop();
        }
        self.buffer.close_input();
    }
}

impl AppController {
    pub fn is_dictating(&self) -> bool {
        locked(&self.dictation).is_some()
    }

    pub fn start_dictation(self: &Arc<Self>, events: DictationEvents) -> Result<(), String> {
        if self.is_shutting_down() {
            return Err("Chiusura in corso.".to_string());
        }
        if self.is_meeting_busy() || self.is_batch_busy() {
            return Err("Dettatura non disponibile durante una riunione.".to_string());
        }
        let mut slot = locked(&self.dictation);
        if let Some(handle) = slot.as_mut() {
            handle.restart = handle.session.stopping.is_cancelled();
            return Ok(());
        }
        let session = self.new_dictation_session(events)?;
        *slot = Some(DictationHandle {
            session: Arc::clone(&session),
            restart: false,
        });
        let ctrl = Arc::clone(self);
        tokio::spawn(async move { ctrl.run_dictation(session).await });
        Ok(())
    }

    fn new_dictation_session(
        &self,
        events: DictationEvents,
    ) -> Result<Arc<DictationSession>, String> {
        let settings = Settings {
            chunk_ms: DictationDefaults::CAPTURE_CHUNK_MS,
            sink_name: None,
            ..self.settings()
        };
        let mut metrics = DictationMetricsTracker::new();
        metrics.on_activated(0.0);
        Ok(Arc::new(DictationSession {
            buffer: BufferManager::new(
                settings.buffer_warn_threshold.max(4) as usize,
                ProcessDefaults::BUFFER_MAX_MEMORY_CHUNKS,
            )?,
            settings,
            events,
            capture: Mutex::new(None),
            stopping: CancellationToken::new(),
            abort: CancellationToken::new(),
            failed: AtomicBool::new(false),
            loud_blocks: AtomicUsize::new(0),
            started: Instant::now(),
            metrics: Mutex::new(metrics),
        }))
    }

    /// Ends the capture; what was said is still transcribed and typed.
    pub fn finish_dictation(&self) {
        let session = {
            let mut slot = locked(&self.dictation);
            let Some(handle) = slot.as_mut() else {
                return;
            };
            handle.restart = false;
            Arc::clone(&handle.session)
        };
        if session.stopping.is_cancelled() {
            return;
        }
        session.stopping.cancel();
        session.emit(DictationEvent::Finalizing);
        std::thread::spawn(move || session.stop());
    }

    pub fn abort_dictation(&self) {
        let session = {
            let mut slot = locked(&self.dictation);
            let Some(handle) = slot.as_mut() else {
                return;
            };
            handle.restart = false;
            Arc::clone(&handle.session)
        };
        session.abort.cancel();
        session.stop();
    }

    /// Confirms an insertion, for the latency metrics.
    pub fn dictation_text_inserted(&self, text: &str) {
        if let Some(handle) = locked(&self.dictation).as_ref() {
            locked(&handle.session.metrics).on_text_inserted(text, handle.session.now());
        }
    }

    async fn run_dictation(self: Arc<Self>, mut session: Arc<DictationSession>) {
        loop {
            session.emit(DictationEvent::Starting);
            let result = self.dictate(&session).await;
            let stopping = Arc::clone(&session);
            let _ = tokio::task::spawn_blocking(move || stopping.stop()).await;
            if let Err(e) = result
                && !session.abort.is_cancelled()
            {
                self.error(&format!("Dettatura: {e}"));
                session.emit(DictationEvent::Error(e));
            }
            let sample = locked(&session.metrics).on_session_status("idle", session.now());
            if let Some(sample) = sample
                && let Err(e) = self.metrics_store.append(&sample)
            {
                tracing::warn!("Metriche dettatura non salvate: {e}");
            }
            session.emit(DictationEvent::Idle);

            let mut slot = locked(&self.dictation);
            let restart = slot.as_ref().is_some_and(|h| h.restart);
            let next = if restart && !self.is_shutting_down() {
                self.new_dictation_session(session.events.clone()).ok()
            } else {
                None
            };
            match next {
                Some(next) => {
                    session = Arc::clone(&next);
                    *slot = Some(DictationHandle {
                        session: next,
                        restart: false,
                    });
                }
                None => {
                    *slot = None;
                    return;
                }
            }
        }
    }

    async fn dictate(self: &Arc<Self>, session: &Arc<DictationSession>) -> Result<(), String> {
        let cfg = &session.settings;
        // Taken before looking at the server: nobody stops it while the microphone opens.
        let _user = self.asr.acquire_user();
        // A download takes minutes: what is said meanwhile would be typed long after.
        let missing_model = AsrModel::ALL
            .iter()
            .all(|m| self.asr_models.cached_model_path(m.id()).is_none())
            || (cfg.vad_filter && self.asr_models.cached_vad_path().is_none());
        if missing_model && !self.asr.is_external() && !self.asr.is_running() {
            let prepared = self
                .ensure_backend(None, cfg.vad_filter, true, false, &session.stopping)
                .await;
            if session.stopping.is_cancelled() {
                return Ok(());
            }
            prepared?;
        }
        // Listens while the engine loads, or the first words would be lost.
        let (ctrl, opening) = (Arc::clone(self), Arc::clone(session));
        let listening = tokio::task::spawn_blocking(move || ctrl.open_dictation_capture(&opening))
            .await
            .map_err(|e| e.to_string())??;
        if !listening {
            return Ok(());
        }
        if !session.stopping.is_cancelled() {
            session.emit(DictationEvent::Listening);
        }
        // A running server is used as it is (restarting it would hit a Live session), and a
        // warm-up would only delay the first real request.
        let cancel = session.abort.child_token();
        let engine = self.ensure_backend(None, cfg.vad_filter, true, false, &cancel);
        if wait_engine(session, &cancel, engine).await?.is_none() {
            return Ok(());
        }
        self.dictation_loop(session).await
    }

    fn open_dictation_capture(
        self: &Arc<Self>,
        session: &Arc<DictationSession>,
    ) -> Result<bool, String> {
        let Some(input) =
            self.open_source(&session.settings, "microphone", "", &session.stopping)?
        else {
            return Ok(false);
        };
        let mut capture = locked(&session.capture);
        if session.stopping.is_cancelled() {
            return Ok(false);
        }
        let sink = Arc::clone(session);
        let failing = Arc::clone(session);
        *capture = Some(PulseCaptureHandle::spawn(
            input.source,
            CAPTURE_RATE,
            ProcessDefaults::SAMPLE_RATE,
            move |block| {
                if rms_f32(block) >= ProcessDefaults::SILENCE_RMS_THRESHOLD {
                    sink.loud_blocks.fetch_add(1, Ordering::SeqCst);
                }
                if let Err(e) = sink.buffer.put(block.to_vec()) {
                    tracing::error!("Coda audio dettatura non scrivibile: {e}");
                }
            },
            move |error| {
                failing.failed.store(true, Ordering::SeqCst);
                failing.emit(DictationEvent::Error(error));
                std::thread::spawn(move || failing.stop());
            },
        )?);
        Ok(true)
    }

    async fn dictation_loop(&self, session: &Arc<DictationSession>) -> Result<(), String> {
        let mut window = DictationWindow::default();
        let result = self.dictation_requests(session, &mut window).await;
        if session.abort.is_cancelled() {
            return Ok(());
        }
        // Also after a failure: what was recognised so far is still typed.
        let last = window.committer.finalize();
        publish(session, &last);
        session.emit(DictationEvent::Final(last.committed_text));
        result
    }

    async fn dictation_requests(
        &self,
        session: &Arc<DictationSession>,
        window: &mut DictationWindow,
    ) -> Result<(), String> {
        loop {
            let reader = Arc::clone(session);
            let chunk = tokio::task::spawn_blocking(move || {
                reader.buffer.get(Some(Duration::from_millis(250)))
            })
            .await
            .map_err(|e| e.to_string())??;
            if session.abort.is_cancelled() {
                return Ok(());
            }
            match chunk {
                Some(chunk) => {
                    window.append(&chunk);
                    // One request covers everything captured while the previous one was running:
                    // a request costs seconds on an iGPU, one per chunk would fall behind. Never
                    // more than a whole window: a slow start leaves a long backlog.
                    let limit = if window.audio.len() < WINDOW {
                        WINDOW
                    } else {
                        HARD_CAP
                    };
                    while window.audio.len() < limit
                        && let Some(more) = session.buffer.get(Some(Duration::ZERO))?
                    {
                        window.append(&more);
                    }
                    if window.wants_request() {
                        self.dictation_step(session, window, false).await?;
                    }
                }
                None if session.buffer.is_input_closed() && session.buffer.qsize() == 0 => break,
                None => {}
            }
        }
        if session.failed.load(Ordering::SeqCst) {
            return Ok(()); // Already reported by the capture.
        }
        if window.has_new_audio {
            self.dictation_step(session, window, true).await?;
        }
        Ok(())
    }

    async fn dictation_step(
        &self,
        session: &Arc<DictationSession>,
        window: &mut DictationWindow,
        is_final: bool,
    ) -> Result<(), String> {
        if !window.prepare(is_final) {
            return Ok(());
        }
        let mut pcm = Vec::with_capacity(window.audio.len() * 2);
        pcm_f32_to_i16_le(&window.audio, &mut pcm);
        let reply = self
            .asr
            .transcribe(
                TranscribeRequest {
                    wav: encode_pcm16_to_wav(&pcm, ProcessDefaults::SAMPLE_RATE),
                    language: &session.settings.language,
                    verbose: true,
                    priority: InferencePriority::Interactive,
                    timeout: Duration::from_secs_f64(DictationDefaults::REQUEST_TIMEOUT_S),
                },
                &session.abort,
            )
            .await;
        if session.abort.is_cancelled() {
            return Ok(());
        }
        let reply = reply?;
        locked(&session.metrics).on_queue_wait_ms(reply.queue_wait_ms);
        for update in window.accept(reply.text(), &reply.segments(), is_final) {
            publish(session, &update);
        }
        Ok(())
    }
}

/// `None` when there is nothing to transcribe: aborted, or ended before anything was said.
async fn wait_engine<T>(
    session: &DictationSession,
    cancel: &CancellationToken,
    engine: impl Future<Output = Result<T, String>>,
) -> Result<Option<T>, String> {
    tokio::pin!(engine);
    let ready = tokio::select! {
        ready = &mut engine => ready,
        () = ended_in_silence(session) => {
            cancel.cancel();
            let _ = engine.await;
            return Ok(None);
        }
    };
    if session.abort.is_cancelled() {
        return Ok(None);
    }
    ready.map(Some)
}

async fn ended_in_silence(session: &DictationSession) {
    while !session.buffer.is_input_closed() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if session.heard_something() {
        std::future::pending::<()>().await;
    }
}

fn publish(session: &DictationSession, update: &StablePrefixUpdate) {
    if session.abort.is_cancelled() {
        return;
    }
    if !update.committed_delta.is_empty() {
        session.emit(DictationEvent::Committed(update.committed_delta.clone()));
    }
    session.emit(DictationEvent::Pending(update.pending_text.clone()));
}

/// The audio of the segment being dictated. Hypotheses always restart from its first word: sliding
/// it would cut words and make the text overlap ambiguous.
#[derive(Default)]
struct DictationWindow {
    audio: Vec<f32>,
    since_request: usize,
    has_new_audio: bool,
    committer: StablePrefixCommitter,
}

impl DictationWindow {
    fn append(&mut self, chunk: &[f32]) {
        if chunk.is_empty() {
            return;
        }
        self.audio.extend_from_slice(chunk);
        self.since_request += chunk.len();
        self.has_new_audio = true;
    }

    fn wants_request(&self) -> bool {
        self.audio.len() >= MIN_AUDIO && self.since_request >= STEP
    }

    /// Only new speech is worth a request: re-sending the window during a pause keeps the GPU busy
    /// and invites hallucinations on the trailing silence.
    fn prepare(&mut self, is_final: bool) -> bool {
        let fresh = if is_final {
            &self.audio[..]
        } else {
            &self.audio[self.audio.len() - self.since_request.min(self.audio.len())..]
        };
        if is_voiced(fresh) {
            if self.committer.segment_is_empty() {
                self.trim_leading_silence();
            }
            return is_final || self.audio.len() >= MIN_AUDIO;
        }
        if !is_final {
            self.since_request = 0;
            self.has_new_audio = false;
            if self.committer.segment_is_empty() {
                self.trim_leading_silence();
            } else {
                self.trim_pause();
            }
        }
        false
    }

    fn trim_leading_silence(&mut self) {
        let keep_from = match voiced_frames(&self.audio).next() {
            Some(frame) => (frame * FRAME).saturating_sub(SPEECH_MARGIN),
            None => self.audio.len().saturating_sub(SPEECH_MARGIN),
        };
        self.audio.drain(..keep_from);
    }

    /// Shortens a long pause after speech: sending minutes of it would be slow and invite
    /// hallucinations. What is cut lies after every word already recognised.
    fn trim_pause(&mut self) {
        let speech_end = voiced_frames(&self.audio)
            .last()
            .map_or(0, |frame| (frame + 1) * FRAME);
        if self.audio.len() - speech_end > 2 * PAUSE_KEPT {
            self.audio
                .drain(speech_end + PAUSE_KEPT..self.audio.len() - PAUSE_KEPT);
        }
    }

    fn accept(
        &mut self,
        text: &str,
        segments: &[Value],
        is_final: bool,
    ) -> Vec<StablePrefixUpdate> {
        let mut updates = vec![self.committer.update(text)];
        self.since_request = 0;
        self.has_new_audio = false;
        if !is_final && self.audio.len() >= WINDOW {
            updates.extend(self.close_segment(text, segments));
        }
        updates
    }

    /// Commits the window up to a segment boundary (which falls between words) and keeps
    /// the rest as the beginning of the next segment.
    fn close_segment(&mut self, text: &str, segments: &[Value]) -> Option<StablePrefixUpdate> {
        let timed = timed_spans(segments)?;
        let boundary = timed
            .iter()
            .take(timed.len().saturating_sub(1)) // the last one may still be growing
            .map(|(end, _)| *end)
            .rfind(|end| (MIN_AUDIO..self.audio.len()).contains(end));
        let (boundary, head) = match boundary {
            Some(boundary) => {
                let head: String = timed
                    .iter()
                    .filter(|(end, _)| *end <= boundary)
                    .map(|(_, text)| text.as_str())
                    .collect();
                (boundary, head.trim().to_string())
            }
            // No pause in ~30 s: close it all.
            None if self.audio.len() >= HARD_CAP => (self.audio.len(), text.to_string()),
            None => return None,
        };
        let update = self.committer.close_segment(&head);
        self.audio.drain(..boundary);
        self.since_request = self.audio.len();
        self.has_new_audio = !self.audio.is_empty();
        Some(update)
    }
}

/// Pause between two words that may close a segment.
const WORD_PAUSE_S: f64 = 0.3;

/// End sample and text of every span the window may be closed after: each segment, split
/// further at the pauses between its words. Without VAD a whole request is one segment.
/// Concatenated, the texts give back the transcript: a segment starts with a space, a span
/// inside it keeps the engine's spacing and ends only where the text has a space.
fn timed_spans(segments: &[Value]) -> Option<Vec<(usize, String)>> {
    let sample = |seconds: f64| (seconds.max(0.0) * RATE as f64) as usize;
    let mut spans = Vec::new();
    for segment in segments {
        let end = segment.get("end").and_then(Value::as_f64)?;
        let words: Vec<(f64, f64, &str)> = segment
            .get("words")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|w| {
                Some((
                    w.get("start")?.as_f64()?,
                    w.get("end")?.as_f64()?,
                    w.get("word")?.as_str()?.trim(),
                ))
            })
            .collect();
        let text = segment.get("text").and_then(Value::as_str).unwrap_or("");
        // The text keeps the engine's own spacing (none between Chinese or Japanese words):
        // each span is cut out of it after the last of its words.
        let Some(word_ends) = word_offsets(text, &words) else {
            spans.push((sample(end), format!(" {}", text.trim())));
            continue;
        };
        let mut from = 0;
        for (i, (_, word_end, _)) in words.iter().enumerate() {
            let next_start = words.get(i + 1).map(|w| w.0);
            // Committed text is compared word by word, split at spaces: a cut where the text
            // has none (Chinese, Japanese) would split one of its words and repeat it.
            let spaced = text[word_ends[i]..].starts_with(char::is_whitespace);
            if next_start.is_none_or(|start| start - word_end >= WORD_PAUSE_S && spaced) {
                let to = if next_start.is_none() {
                    text.len()
                } else {
                    word_ends[i]
                };
                let span = &text[from..to];
                let span = if from == 0 {
                    format!(" {}", span.trim())
                } else {
                    span.trim_end().to_string()
                };
                spans.push((sample(*word_end), span));
                from = to;
            }
        }
    }
    Some(spans)
}

/// Byte offset in `text` just after each word, found in order; `None` if one is missing.
fn word_offsets(text: &str, words: &[(f64, f64, &str)]) -> Option<Vec<usize>> {
    if words.is_empty() {
        return None;
    }
    let mut at = 0;
    words
        .iter()
        .map(|(_, _, word)| {
            let start = at + text[at..].find(word)?;
            at = start + word.len();
            Some(at)
        })
        .collect()
}

fn voiced_frames(audio: &[f32]) -> impl Iterator<Item = usize> + '_ {
    audio
        .as_chunks::<FRAME>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| rms_f32(*frame) >= ProcessDefaults::SILENCE_RMS_THRESHOLD)
        .map(|(i, _)| i)
}

/// Two 100 ms frames above the threshold: an average would call a short phrase in a long pause
/// "silence", a single loud frame is more likely a click.
fn is_voiced(audio: &[f32]) -> bool {
    voiced_frames(audio).nth(1).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn voice(seconds: f64) -> Vec<f32> {
        vec![0.1; (seconds * RATE as f64) as usize]
    }

    #[test]
    fn silence_is_not_sent_and_leading_silence_is_trimmed() {
        let mut w = DictationWindow::default();
        w.append(&vec![0.0; RATE * 2]);
        assert!(w.wants_request());
        assert!(!w.prepare(false));
        assert_eq!(w.audio.len(), SPEECH_MARGIN);
        w.append(&voice(1.0));
        assert!(w.prepare(false));

        let mut backlog = DictationWindow::default();
        backlog.append(&vec![0.0; RATE * 20]);
        backlog.append(&voice(1.0));
        assert!(backlog.prepare(false));
        assert_eq!(backlog.audio.len(), RATE + SPEECH_MARGIN);
    }

    #[tokio::test]
    async fn a_failed_request_keeps_the_recognised_text() {
        use crate::controller::test_support::{fixture, text_reply, tone};
        let f = fixture(vec![text_reply("ciao a tutti"), None]).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let session = f.ctrl.new_dictation_session(tx).unwrap();
        let feeder = Arc::clone(&session);
        let feed = async {
            feeder.buffer.put(tone(2.0)).unwrap();
            while f.requests.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            feeder.buffer.put(tone(2.0)).unwrap();
        };
        let (result, ()) = tokio::join!(f.ctrl.dictation_loop(&session), feed);
        assert!(result.is_err());
        let mut last = None;
        while let Ok(event) = rx.try_recv() {
            last = Some(event);
        }
        assert_eq!(last, Some(DictationEvent::Final("ciao a tutti".into())));
    }

    /// Transcribes 70 s captured before the engine was ready: requests made and last event.
    async fn transcribe_backlog(reply: Option<Value>) -> (usize, Option<DictationEvent>) {
        use crate::controller::test_support::{fixture, tone};
        let f = fixture(vec![reply]).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let session = f.ctrl.new_dictation_session(tx).unwrap();
        for _ in 0..140 {
            session.buffer.put(tone(0.5)).unwrap();
        }
        session.buffer.close_input();
        f.ctrl.dictation_loop(&session).await.unwrap();
        let mut last = None;
        while let Ok(event) = rx.try_recv() {
            last = Some(event);
        }
        (f.requests.lock().unwrap().len(), last)
    }

    #[tokio::test]
    async fn a_long_backlog_is_sent_one_window_at_a_time() {
        use crate::controller::test_support::{segments_reply, text_reply};
        let last = |text: &str| Some(DictationEvent::Final(text.to_string()));

        let reply = segments_reply(&[(0.0, 20.0, " ciao"), (20.0, 25.0, " mondo")]);
        let cut_at_segments = transcribe_backlog(reply).await;
        assert_eq!(cut_at_segments, (4, last("ciao ciao ciao ciao mondo")));

        // Without a boundary at 25 s, one more request reaches the hard cap.
        let cut_at_cap = transcribe_backlog(text_reply("ciao")).await;
        assert_eq!(cut_at_cap, (5, last("ciao ciao ciao")));
    }

    #[tokio::test]
    async fn the_engine_is_awaited_only_for_something_said() {
        use crate::controller::test_support::fixture;
        let f = fixture(vec![]).await;
        for heard in [true, false] {
            let (tx, _rx) = mpsc::unbounded_channel();
            let session = f.ctrl.new_dictation_session(tx).unwrap();
            session
                .loud_blocks
                .store(heard as usize * 3, Ordering::SeqCst);
            session.stop();
            let cancel = session.abort.child_token();
            let engine = async {
                tokio::select! {
                    () = cancel.cancelled() => Err("annullato".to_string()),
                    () = tokio::time::sleep(Duration::from_millis(300)) => Ok(()),
                }
            };
            let ready = wait_engine(&session, &cancel, engine).await;
            assert_eq!(ready, Ok(heard.then_some(())));
        }
    }

    #[test]
    fn a_long_pause_after_speech_is_shortened() {
        let mut w = DictationWindow::default();
        w.append(&voice(3.0));
        assert!(w.prepare(false));
        w.accept("prima frase", &[], false);
        for _ in 0..300 {
            w.append(&vec![0.0; RATE]);
            assert!(!w.prepare(false));
        }
        assert!(w.audio.len() <= RATE * 5);
        w.append(&voice(1.0));
        assert!(w.prepare(false));
        assert!(w.audio[..RATE * 3].iter().all(|s| *s > 0.0), "speech kept");
    }

    #[test]
    fn long_dictation_is_cut_at_a_segment_boundary() {
        let mut w = DictationWindow::default();
        w.append(&voice(26.0));
        let segments = [
            json!({"end": 10.0, "text": " prima frase"}),
            json!({"end": 20.0, "text": " seconda frase"}),
            json!({"end": 26.0, "text": " terza in corso"}),
        ];
        w.accept("prima frase seconda frase terza in corso", &segments, false);
        assert_eq!(w.audio.len(), RATE * 6);
        assert_eq!(w.committer.committed_text(), "prima frase seconda frase");
        assert!(w.has_new_audio);
    }

    #[test]
    fn a_single_segment_is_cut_at_a_pause_between_words() {
        let mut w = DictationWindow::default();
        w.append(&voice(26.0));
        let word =
            |word: &str, start: f64, end: f64| json!({"word": word, "start": start, "end": end});
        let one = [
            json!({"end": 26.0, "text": "prima frase. seconda", "words": [
                word("prima", 1.0, 5.0),
                word("frase.", 5.1, 12.0),
                word("seconda", 13.0, 26.0),
            ]}),
        ];
        w.accept("prima frase. seconda", &one, false);
        assert_eq!(w.committer.committed_text(), "prima frase.");
        assert_eq!(w.audio.len(), RATE * 14);
    }

    #[test]
    fn chinese_is_closed_without_spaces_or_repetitions() {
        let mut w = DictationWindow::default();
        w.append(&voice(26.0));
        let word =
            |word: &str, start: f64, end: f64| json!({"word": word, "start": start, "end": end});
        let one = [json!({"end": 26.0, "text": "你好世界", "words": [
            word("你好", 1.0, 12.0),
            word("世界", 13.0, 26.0),
        ]})];
        w.accept("你好世界", &one, false);
        assert_eq!(
            w.audio.len(),
            RATE * 26,
            "no cut inside a word of the committer"
        );
        w.append(&voice(3.5));
        w.accept("你好世界", &one, false);
        assert!(w.audio.is_empty());
        assert_eq!(w.committer.committed_text(), "你好世界");
    }

    #[test]
    fn spans_keep_the_spacing_of_the_text() {
        let word =
            |word: &str, start: f64, end: f64| json!({"word": word, "start": start, "end": end});
        let segment =
            |text: &str, words: Vec<Value>| json!({"end": 4.0, "text": text, "words": words});
        let zh = segment(
            "你好世界",
            vec![word("你好", 0.0, 1.0), word("世界", 2.0, 4.0)],
        );
        assert_eq!(
            timed_spans(&[zh]).unwrap(),
            vec![(4 * RATE, " 你好世界".to_string())]
        );
        let it = segment(
            "prima frase. seconda",
            vec![
                word("prima", 0.0, 0.5),
                word("frase.", 0.6, 1.0),
                word("seconda", 2.0, 4.0),
            ],
        );
        assert_eq!(
            timed_spans(&[it]).unwrap(),
            vec![
                (RATE, " prima frase.".to_string()),
                (4 * RATE, " seconda".to_string())
            ]
        );
        let unmatched = segment("altro testo", vec![word("parola", 0.0, 1.0)]);
        assert_eq!(
            timed_spans(&[unmatched]).unwrap(),
            vec![(4 * RATE, " altro testo".to_string())]
        );
    }

    #[test]
    fn without_pauses_the_hard_cap_commits_everything() {
        let mut w = DictationWindow::default();
        w.append(&voice(26.0));
        let one = [json!({"end": 26.0, "text": "un fiume di parole"})];
        w.accept("un fiume di parole", &one, false);
        assert_eq!(w.audio.len(), RATE * 26, "no boundary below the cap");
        w.append(&voice(3.5));
        w.accept("un fiume di parole", &one, false);
        assert!(w.audio.is_empty());
        assert_eq!(w.committer.committed_text(), "un fiume di parole");
    }
}
