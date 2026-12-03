//! Dictation: growing-window requests that type only words two hypotheses agree on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use ut_core::audio_math::{pcm_f32_to_i16_le, rms_f32};
use ut_core::constants::{DictationDefaults, ProcessDefaults};
use ut_core::dictation_metrics::DictationMetricsTracker;
use ut_core::dictation_stability::{StablePrefixCommitter, StablePrefixUpdate};
use ut_core::inference_scheduler::InferencePriority;
use ut_core::settings::Settings;

use super::live::{CAPTURE_RATE, open_input, tail_chars};
use super::{AppController, locked};
use crate::audio::PulseCaptureHandle;
use crate::buffer_manager::BufferManager;
use crate::whisper::{TranscribeRequest, encode_pcm16_to_wav};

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
        // A running server is used as it is (restarting it would hit a Live session), and a
        // warm-up would only delay the first real request.
        let prepared = self
            .ensure_backend(cfg, cfg.vad_filter, true, false, &session.stopping)
            .await;
        if session.stopping.is_cancelled() {
            return Ok(());
        }
        let _user = prepared?;
        let (ctrl, opening) = (Arc::clone(self), Arc::clone(session));
        let listening = tokio::task::spawn_blocking(move || ctrl.open_dictation_capture(&opening))
            .await
            .map_err(|e| e.to_string())??;
        if !listening {
            return Ok(());
        }
        session.emit(DictationEvent::Listening);
        self.dictation_loop(session).await
    }

    fn open_dictation_capture(
        self: &Arc<Self>,
        session: &Arc<DictationSession>,
    ) -> Result<bool, String> {
        let input = open_input(
            &self.query_audio_inventory(),
            &session.settings,
            self.paths.audio_routes_path.clone(),
            "microphone",
            "",
        )?;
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
                    // a request costs seconds on an iGPU, one per chunk would fall behind.
                    while let Some(more) = session.buffer.get(Some(Duration::ZERO))? {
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
        let prompt = tail_chars(
            &window.committer.context_text(),
            DictationDefaults::PROMPT_CHARS,
        );
        let reply = self
            .whisper
            .transcribe(
                TranscribeRequest {
                    wav: encode_pcm16_to_wav(&pcm, ProcessDefaults::SAMPLE_RATE),
                    language: &session.settings.language,
                    prompt: (!prompt.is_empty()).then_some(prompt.as_str()),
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
            return true;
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

    /// Commits the window up to a Whisper segment boundary (which falls between words) and keeps
    /// the rest as the beginning of the next segment.
    fn close_segment(&mut self, text: &str, segments: &[Value]) -> Option<StablePrefixUpdate> {
        let timed: Vec<(usize, &str)> = segments
            .iter()
            .map(|s| {
                let end = s.get("end").and_then(Value::as_f64)?;
                let text = s.get("text").and_then(Value::as_str).unwrap_or("").trim();
                Some(((end.max(0.0) * RATE as f64) as usize, text))
            })
            .collect::<Option<_>>()?;
        let boundary = timed
            .iter()
            .take(timed.len().saturating_sub(1)) // the last one may still be growing
            .map(|(end, _)| *end)
            .rfind(|end| (MIN_AUDIO..self.audio.len()).contains(end));
        let (boundary, head) = match boundary {
            Some(boundary) => {
                let head: Vec<&str> = timed
                    .iter()
                    .filter(|(end, _)| *end <= boundary)
                    .map(|(_, text)| *text)
                    .collect();
                (boundary, head.join(" "))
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
