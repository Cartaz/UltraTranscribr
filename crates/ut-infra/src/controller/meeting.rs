//! Meetings: synchronized capture or file import, Cohere Transcribe 2 transcription on the
//! CrispASR server, then speakers on the XPU worker and their alignment to the words.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use ut_core::constants::{AsrModel, ProcessDefaults};
use ut_core::inference_scheduler::InferencePriority;
use ut_core::languages::meeting_language;
use ut_core::meeting_alignment::{
    DiarizationTurn, align_speakers, build_speaker_id_mapping, preserve_review_edits,
    remap_speaker_ids,
};
use ut_core::models::{RecordingInfo, TranscriptSessionSummary};
use ut_core::transcript_export::{TranscriptSegment, normalize_chunk_segments};

use super::file::{decode_pcm, parse_asr_segments};
use super::live::CAPTURE_RATE;
use super::{AppController, locked};
use crate::asr::{TranscribeRequest, encode_pcm16_to_wav};
use crate::audio::{PulseCaptureHandle, StreamRouteLease};
use crate::media::{mix_recordings, normalize_media_to_flac, recording_info};
use crate::meeting_store::LoadedMeeting;
use crate::recorder::MicrophoneRecorder;
use crate::xpu_worker::{MeetingManifest, XpuStage, run_xpu_stage};

const ASR_MODEL: &str = "cohere-transcribe-2";
const PIPELINE: &str = "cohere_meeting";
/// Pipelines whose speakers come from the pinned Community-1 copy (`prepare_diar` + `diar`).
const PINNED_SPEAKER_PIPELINES: [&str; 3] = ["cohere_meeting", "qwen_meeting", "english_qwen"];
/// Audio sent to the server per request: long enough for context, short enough for progress.
const PIECE_S: u64 = 300;
/// The cut falls on the quietest 100 ms within the last seconds of a piece.
const CUT_SEARCH_S: u64 = 20;
const PIECE_TIMEOUT: Duration = Duration::from_secs(900);
const PIECE_ATTEMPTS: u32 = 3;
const RATE: u64 = ProcessDefaults::SAMPLE_RATE as u64;
const MAX_SOURCES: usize = 8;
pub(super) const MAX_SPEAKERS: u32 = 20;
const SPEAKER_STAGE_LABEL: &str = "Riconoscimento degli interlocutori";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MeetingSourceSpec {
    pub source: String,
    pub selected_input: String,
}

#[derive(Debug, Clone, Default)]
pub struct MeetingRuntimeSnapshot {
    pub id: String,
    pub mode: String,
    pub status: String,
    pub processing_stage: String,
    pub model: String,
    pub language: String,
    pub sources: Vec<String>,
    pub progress: u32,
    pub diarization_progress: u32,
    pub duration_s: f64,
    pub error: String,
    /// `full` or `rediarization`.
    pub operation: String,
}

#[derive(Default)]
pub(super) struct MeetingState {
    runtime: MeetingRuntimeSnapshot,
    active: Option<Arc<MeetingRun>>,
    engine_running: bool,
}

struct Track {
    id: String,
    spec: MeetingSourceSpec,
    label: String,
    recorder: Arc<MicrophoneRecorder>,
    capture: Option<PulseCaptureHandle>,
    route: Option<StreamRouteLease>,
    first_sample: Arc<Mutex<Option<Instant>>>,
}

pub(super) struct MeetingRun {
    pub(super) id: String,
    language: String,
    speakers: u32,
    cancel: CancellationToken,
    /// Emptied by whoever finalizes the capture: the lock makes that happen exactly once.
    tracks: Mutex<Vec<Track>>,
}

struct Stage {
    name: &'static str,
    weight: u32,
    label: &'static str,
}

const fn stage(name: &'static str, weight: u32, label: &'static str) -> Stage {
    Stage {
        name,
        weight,
        label,
    }
}

/// `asr` runs on the CrispASR server, the others on the XPU worker.
const MEETING_STAGES: [Stage; 3] = [
    stage(
        "asr",
        70,
        "Trascrizione della riunione · Cohere Transcribe 2",
    ),
    stage("prepare_diar", 5, "Preparazione audio"),
    stage("diar", 25, SPEAKER_STAGE_LABEL),
];

const SPEAKER_STAGES: [Stage; 2] = [
    stage("prepare_diar", 10, "Preparazione audio"),
    stage("diar", 90, SPEAKER_STAGE_LABEL),
];

const LEGACY_SPEAKER_STAGES: [Stage; 1] = [stage("diar_legacy", 100, SPEAKER_STAGE_LABEL)];

pub fn validate_speakers(count: u32) -> Result<u32, String> {
    if count > MAX_SPEAKERS {
        return Err(format!(
            "Il numero di interlocutori deve essere un intero da 0 (automatico) a {MAX_SPEAKERS}."
        ));
    }
    Ok(count)
}

impl AppController {
    pub fn is_meeting_busy(&self) -> bool {
        locked(&self.meeting).active.is_some()
    }

    pub(super) fn is_meeting_engine_running(&self) -> bool {
        locked(&self.meeting).engine_running
    }

    pub(super) fn is_meeting_session_active(&self, id: &str) -> bool {
        locked(&self.meeting)
            .active
            .as_ref()
            .is_some_and(|r| r.id == id)
    }

    pub fn meeting_runtime_snapshot(&self) -> MeetingRuntimeSnapshot {
        let state = locked(&self.meeting);
        let mut snapshot = state.runtime.clone();
        if let Some(run) = &state.active
            && let Ok(tracks) = run.tracks.try_lock()
            && !tracks.is_empty()
        {
            snapshot.duration_s = tracks
                .iter()
                .map(|t| t.recorder.duration_s())
                .fold(0.0, f64::max);
        }
        snapshot
    }

    pub fn list_meetings(&self, limit: usize) -> Vec<TranscriptSessionSummary> {
        self.meetings.list_recent(limit)
    }

    pub fn get_meeting(&self, id: &str) -> Option<LoadedMeeting> {
        self.meetings.get(id)
    }

    pub fn save_meeting_drafts(
        &self,
        session_id: &str,
        edits: &BTreeMap<usize, ut_core::models::ReviewDraftEdit>,
        owner: &str,
        revision: i64,
    ) -> Result<(), String> {
        self.meetings
            .save_review_drafts(session_id, edits, owner, revision)
    }

    fn require_meeting_available(&self) -> Result<(), String> {
        if self.is_shutting_down() {
            return Err("Chiusura in corso.".to_string());
        }
        if self.meeting_models_status().busy {
            return Err(
                "Attendi o annulla la preparazione dei modelli delle riunioni.".to_string(),
            );
        }
        if self.is_meeting_busy() {
            return Err("Una riunione è già in corso.".to_string());
        }
        if self.active_live_count() > 0 || self.is_file_busy() {
            return Err("Ferma Live/File prima di avviare una riunione.".to_string());
        }
        if self.is_dictating() {
            return Err("Termina la dettatura prima di avviare una riunione.".to_string());
        }
        Ok(())
    }

    /// Transcription needs the full model as well as the speaker model.
    fn require_meeting_models(&self) -> Result<(), String> {
        if self
            .refresh_meeting_models_status()
            .transcription_model_missing
        {
            return Err(transcription_model_missing());
        }
        self.require_speaker_models()
    }

    /// Recomputing the speakers transcribes nothing: only the speaker model is needed.
    fn require_speaker_models(&self) -> Result<(), String> {
        let status = self.refresh_meeting_models_status();
        if !status.ready {
            return Err(if status.error.is_empty() {
                "Prepara i modelli delle riunioni prima di avviare la riunione.".to_string()
            } else {
                status.error
            });
        }
        Ok(())
    }

    /// Reserves the meeting slot; fails if something else took it in the meantime.
    fn claim_meeting(
        &self,
        run: &Arc<MeetingRun>,
        runtime: MeetingRuntimeSnapshot,
    ) -> Result<(), String> {
        let mut state = locked(&self.meeting);
        if state.active.is_some() {
            return Err("Una riunione è già in corso.".to_string());
        }
        state.active = Some(Arc::clone(run));
        state.runtime = runtime;
        Ok(())
    }

    fn update_meeting(&self, update: impl FnOnce(&mut MeetingRuntimeSnapshot)) {
        update(&mut locked(&self.meeting).runtime);
    }

    fn set_meeting_status(&self, run: &MeetingRun, status: &str) -> Result<(), String> {
        self.update_meeting(|r| r.status = status.to_string());
        self.meetings.set_status(&run.id, status, false)
    }

    /// Ends a full meeting run with its stored status.
    fn conclude_meeting(&self, run: &MeetingRun, status: &str, error: &str) {
        if let Err(e) = self.meetings.set_status(&run.id, status, true) {
            self.notify_error(format!("Stato della riunione non salvato: {e}"));
        }
        self.release_meeting(status, error);
    }

    fn release_meeting(&self, status: &str, error: &str) {
        {
            let mut state = locked(&self.meeting);
            state.active = None;
            state.engine_running = false;
            state.runtime.status = status.to_string();
            state.runtime.error = error.to_string();
            if status == "completed" {
                state.runtime.progress = 100;
                state.runtime.diarization_progress = 100;
            }
        }
        if error.is_empty() {
            self.info(&format!("Riunione: {status}"));
        } else {
            self.notify_error(format!("Riunione: {error}"));
        }
    }

    fn interruption_status(&self) -> &'static str {
        if self.is_shutting_down() {
            "interrupted"
        } else {
            "cancelled"
        }
    }

    // ---- Realtime ----

    /// Starts the capture of up to eight sources (blocking: run it off the UI thread).
    pub fn start_meeting_realtime(
        self: &Arc<Self>,
        sources: Vec<MeetingSourceSpec>,
        language: &str,
        num_speakers: u32,
    ) -> Result<String, String> {
        if self.is_batch_busy() {
            return Err("Attendi la fine della coda delle riunioni.".to_string());
        }
        self.require_meeting_available()?;
        let speakers = validate_speakers(num_speakers)?;
        let language = meeting_language(language)?;
        if sources.is_empty() || sources.len() > MAX_SOURCES {
            return Err(format!(
                "Una riunione supporta da 1 a {MAX_SOURCES} sorgenti."
            ));
        }
        if sources.iter().collect::<HashSet<_>>().len() != sources.len() {
            return Err("La stessa sorgente non può essere aggiunta due volte.".to_string());
        }
        self.require_meeting_models()?;

        let labels: Vec<String> = sources
            .iter()
            .map(|s| match s.selected_input.as_str() {
                "" => s.source.clone(),
                input if s.source == "application" => format!("application:{input}"),
                input => input.to_string(),
            })
            .collect();
        let kind = if sources.len() == 1 {
            sources[0].source.as_str()
        } else {
            "multisource"
        };
        let id = self.meetings.create(
            ASR_MODEL,
            &language,
            kind,
            &labels.join("; "),
            "realtime",
            speakers,
        )?;
        let planned: Vec<Value> = sources
            .iter()
            .zip(&labels)
            .enumerate()
            .map(|(i, (s, label))| {
                json!({
                    "id": format!("source-{}", i + 1),
                    "source": s.source,
                    "selected_input": s.selected_input,
                    "label": label,
                    "recording": {},
                })
            })
            .collect();
        self.meetings.set_source_recordings(&id, json!(planned))?;
        self.meetings
            .set_processing_pipeline(&id, PIPELINE, json!({}))?;
        let run = Arc::new(MeetingRun {
            id: id.clone(),
            language: language.clone(),
            speakers,
            cancel: CancellationToken::new(),
            tracks: Mutex::new(Vec::new()),
        });
        let runtime = MeetingRuntimeSnapshot {
            id: id.clone(),
            mode: "realtime".to_string(),
            status: "recording".to_string(),
            model: ASR_MODEL.to_string(),
            language,
            sources: labels,
            operation: "full".to_string(),
            ..Default::default()
        };
        // Held while opening: a source failing at once or a cancellation waits here instead of
        // finding no tracks.
        let mut tracks = locked(&run.tracks);
        if let Err(e) = self.claim_meeting(&run, runtime) {
            let _ = self.meetings.set_status(&id, "cancelled", true);
            return Err(e);
        }
        for (index, spec) in sources.into_iter().enumerate() {
            match self.open_track(&run, index, spec) {
                Ok(Some(track)) => tracks.push(track),
                Ok(None) => {
                    // Cancelled while opening: the tracks already open are closed by the
                    // cancellation like any recording; with none, nobody else concludes it.
                    if tracks.is_empty() {
                        drop(tracks);
                        self.conclude_meeting(&run, self.interruption_status(), "");
                        return Ok(id);
                    }
                    break;
                }
                Err(e) => {
                    for track in tracks.iter_mut() {
                        stop_track(track);
                        track.recorder.discard();
                    }
                    tracks.clear();
                    drop(tracks);
                    self.conclude_meeting(&run, "error", &e);
                    return Err(e);
                }
            }
        }
        self.update_meeting(|r| r.sources = tracks.iter().map(|t| t.label.clone()).collect());
        drop(tracks);
        self.info("Registrazione riunione avviata");
        Ok(id)
    }

    fn open_track(
        self: &Arc<Self>,
        run: &Arc<MeetingRun>,
        index: usize,
        spec: MeetingSourceSpec,
    ) -> Result<Option<Track>, String> {
        let Some(input) = self.open_source(
            &self.settings(),
            &spec.source,
            &spec.selected_input,
            &run.cancel,
        )?
        else {
            return Ok(None);
        };
        let id = format!("source-{}", index + 1);
        let recorder = Arc::new(MicrophoneRecorder::new(
            format!("{}-{id}", run.id),
            self.paths.recordings_dir.clone(),
            CAPTURE_RATE,
        ));
        recorder.start()?;
        let first_sample: Arc<Mutex<Option<Instant>>> = Arc::default();
        let (writer, first) = (Arc::clone(&recorder), Arc::clone(&first_sample));
        let (ctrl, owner) = (Arc::clone(self), Arc::clone(run));
        let (fatal_ctrl, fatal_run) = (Arc::clone(self), Arc::clone(run));
        let mut failed = false;
        let capture = PulseCaptureHandle::spawn(
            input.source,
            CAPTURE_RATE,
            CAPTURE_RATE,
            move |samples| {
                locked(&first).get_or_insert_with(Instant::now);
                if !failed && let Err(e) = writer.write(samples) {
                    failed = true;
                    ctrl.abort_meeting_capture(&owner, format!("scrittura audio fallita: {e}"));
                }
            },
            move |error| fatal_ctrl.abort_meeting_capture(&fatal_run, error),
        )?;
        Ok(Some(Track {
            id,
            spec,
            label: input.label,
            recorder,
            capture: Some(capture),
            route: input.route,
            first_sample,
        }))
    }

    /// A lost source ends the meeting as an error, keeping the audio recorded so far.
    fn abort_meeting_capture(self: &Arc<Self>, run: &Arc<MeetingRun>, error: String) {
        let (ctrl, run) = (Arc::clone(self), Arc::clone(run));
        // The caller is the capture thread itself: joining it must happen elsewhere.
        std::thread::spawn(move || {
            match ctrl.finalize_capture(&run) {
                None => return,
                Some(Ok(_)) => {}
                Some(Err(e)) => ctrl.notify_error(format!(
                    "Salvataggio dell'audio della riunione fallito: {e}"
                )),
            }
            ctrl.conclude_meeting(&run, "error", &error);
        });
    }

    /// Stops every track, mixes them on the shared clock and stores the recordings.
    /// `None` when the capture was already finalized by someone else.
    fn finalize_capture(&self, run: &MeetingRun) -> Option<Result<PathBuf, String>> {
        let mut tracks = locked(&run.tracks);
        if tracks.is_empty() {
            return None;
        }
        for track in tracks.iter_mut() {
            stop_track(track);
        }
        let duration = tracks
            .iter()
            .map(|t| t.recorder.duration_s())
            .fold(0.0, f64::max);
        self.update_meeting(|r| r.duration_s = duration);
        let result = self.store_capture(&run.id, &tracks);
        tracks.clear();
        Some(result)
    }

    fn store_capture(&self, id: &str, tracks: &[Track]) -> Result<PathBuf, String> {
        let mut finished = Vec::new();
        for track in tracks {
            if let Some(info) = track.recorder.finalize()? {
                finished.push((track, info, *locked(&track.first_sample)));
            }
        }
        if finished.is_empty() {
            return Err("Registrazione riunione vuota".to_string());
        }
        let anchor = finished.iter().filter_map(|(_, _, t)| *t).min();
        let mut sources = Vec::new();
        let mut inputs = Vec::new();
        for (track, info, first) in &finished {
            let offset = match (anchor, first) {
                (Some(anchor), Some(first)) => first.duration_since(anchor).as_secs_f64(),
                _ => 0.0,
            };
            sources.push(json!({
                "id": track.id,
                "source": track.spec.source,
                "selected_input": track.spec.selected_input,
                "label": track.label,
                "offset_s": (offset * 1000.0).round() / 1000.0,
                "recording": info,
            }));
            inputs.push((PathBuf::from(&info.path), offset));
        }
        self.store_mix(id, &inputs, CAPTURE_RATE, json!(sources))
    }

    /// Mixes native-rate tracks into the retained original and the canonical 16 kHz recording.
    fn store_mix(
        &self,
        id: &str,
        inputs: &[(PathBuf, f64)],
        sample_rate: u32,
        sources: Value,
    ) -> Result<PathBuf, String> {
        // Never cancelled: this is the user's audio.
        let keep = CancellationToken::new();
        let canonical = self.paths.recordings_dir.join(format!("{id}.flac"));
        if sample_rate == 16_000 {
            mix_recordings(inputs, &canonical, sample_rate, &keep)?;
        } else {
            let original = self
                .paths
                .recordings_dir
                .join(format!("{id}-original.flac"));
            mix_recordings(inputs, &original, sample_rate, &keep)?;
            self.meetings.retain_original(id, &original, &keep)?;
            normalize_media_to_flac(&original, &canonical, &keep)?;
        }
        self.store_canonical(id, &canonical, sources)?;
        Ok(canonical)
    }

    fn store_canonical(&self, id: &str, canonical: &Path, sources: Value) -> Result<(), String> {
        let info = recording_info(canonical)?;
        self.update_meeting(|r| {
            if r.id == id {
                r.duration_s = info.duration_s;
            }
        });
        self.meetings.set_recording(id, json!(info))?;
        self.meetings.set_source_recordings(id, sources)
    }

    /// Ends the recording and analyses it in background.
    pub fn finish_meeting_realtime(self: &Arc<Self>) -> Result<(), String> {
        let run = {
            let state = locked(&self.meeting);
            state
                .active
                .clone()
                .filter(|_| state.runtime.status == "recording")
                .ok_or_else(|| "Nessuna riunione in registrazione.".to_string())?
        };
        // The recording must stop even when its new status cannot be written.
        if let Err(e) = self.set_meeting_status(&run, "finishing") {
            self.notify_error(format!("Stato della riunione non salvato: {e}"));
        }
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            let (worker, finishing) = (Arc::clone(&ctrl), Arc::clone(&run));
            let stored =
                tokio::task::spawn_blocking(move || worker.finalize_capture(&finishing)).await;
            match stored {
                Ok(Some(Ok(_))) if run.cancel.is_cancelled() => {
                    ctrl.conclude_meeting(&run, ctrl.interruption_status(), "");
                }
                Ok(Some(Ok(audio))) => ctrl.analyse_meeting(run, audio).await,
                Ok(Some(Err(e))) => ctrl.conclude_meeting(&run, "error", &e),
                // A failing source or a cancellation is already closing this meeting.
                Ok(None) => {}
                Err(e) => ctrl.conclude_meeting(&run, "error", &e.to_string()),
            }
        });
        Ok(())
    }

    /// Cancels the active meeting; a recording in progress keeps its audio.
    pub fn cancel_meeting(self: &Arc<Self>) {
        let (run, previous) = {
            let mut state = locked(&self.meeting);
            let Some(run) = state.active.clone() else {
                return;
            };
            if run.cancel.is_cancelled() {
                return;
            }
            let previous = std::mem::replace(&mut state.runtime.status, "cancelling".to_string());
            (run, previous)
        };
        run.cancel.cancel();
        if previous != "recording" {
            return; // The task that owns the run observes the token and concludes it.
        }
        let ctrl = Arc::clone(self);
        std::thread::spawn(move || ctrl.close_recording(&run));
    }

    fn close_recording(&self, run: &MeetingRun) {
        match self.finalize_capture(run) {
            Some(Err(e)) => self.conclude_meeting(run, "error", &e),
            Some(Ok(_)) => self.conclude_meeting(run, self.interruption_status(), ""),
            None => {}
        }
    }

    pub(super) fn shutdown_meeting(&self) {
        let (run, recording) = {
            let state = locked(&self.meeting);
            let Some(run) = state.active.clone() else {
                return;
            };
            (run, state.runtime.status == "recording")
        };
        run.cancel.cancel();
        if recording {
            self.close_recording(&run);
        }
    }

    // ---- File import ----

    pub(super) fn begin_file_meeting(
        &self,
        path: &Path,
        language: &str,
        num_speakers: u32,
    ) -> Result<Arc<MeetingRun>, String> {
        self.require_meeting_available()?;
        if !path.is_file() {
            return Err("Seleziona una registrazione esistente.".to_string());
        }
        let speakers = validate_speakers(num_speakers)?;
        let language = meeting_language(language)?;
        self.require_meeting_models()?;
        let label = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let source_path = path.to_string_lossy();
        let id =
            self.meetings
                .create(ASR_MODEL, &language, "file", &source_path, "file", speakers)?;
        self.meetings.set_source_recordings(
            &id,
            json!([{
                "id": "source-1",
                "source": "file",
                "source_path": source_path,
                "label": label,
                "recording": {},
            }]),
        )?;
        self.meetings
            .set_processing_pipeline(&id, PIPELINE, json!({}))?;
        let run = Arc::new(MeetingRun {
            id: id.clone(),
            language: language.clone(),
            speakers,
            cancel: CancellationToken::new(),
            tracks: Mutex::new(Vec::new()),
        });
        let runtime = MeetingRuntimeSnapshot {
            id: id.clone(),
            mode: "file".to_string(),
            status: "preparing_file".to_string(),
            model: ASR_MODEL.to_string(),
            language,
            sources: vec![label],
            operation: "full".to_string(),
            ..Default::default()
        };
        if let Err(e) = self.claim_meeting(&run, runtime) {
            let _ = self.meetings.set_status(&id, "cancelled", true);
            return Err(e);
        }
        Ok(run)
    }

    pub(super) async fn run_file_meeting(self: &Arc<Self>, run: Arc<MeetingRun>, source: PathBuf) {
        let (ctrl, importing) = (Arc::clone(self), Arc::clone(&run));
        let imported = tokio::task::spawn_blocking(move || {
            let retained =
                ctrl.meetings
                    .retain_original(&importing.id, &source, &importing.cancel)?;
            let canonical = ctrl
                .paths
                .recordings_dir
                .join(format!("{}.flac", importing.id));
            normalize_media_to_flac(&retained, &canonical, &importing.cancel)?;
            let info = recording_info(&canonical)?;
            let sources = json!([{
                "id": "source-1",
                "source": "file",
                "source_path": source.to_string_lossy(),
                "label": source.file_name().unwrap_or_default().to_string_lossy(),
                "offset_s": 0.0,
                "recording": info,
            }]);
            ctrl.store_canonical(&importing.id, &canonical, sources)?;
            Ok::<_, String>(canonical)
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match imported {
            Ok(audio) => Arc::clone(self).analyse_meeting(run, audio).await,
            Err(_) if run.cancel.is_cancelled() => {
                self.conclude_meeting(&run, self.interruption_status(), "");
            }
            Err(e) => self.conclude_meeting(&run, "error", &e),
        }
    }

    // ---- Analysis ----

    async fn analyse_meeting(self: Arc<Self>, run: Arc<MeetingRun>, audio: PathBuf) {
        let result = self.transcribe_meeting(&run, &audio).await;
        match result {
            Ok(()) => {
                self.conclude_meeting(&run, "completed", "");
                self.prune_archives();
            }
            Err(_) if run.cancel.is_cancelled() => {
                self.conclude_meeting(&run, self.interruption_status(), "");
            }
            Err(e) => self.conclude_meeting(&run, "error", &e),
        }
    }

    async fn transcribe_meeting(&self, run: &MeetingRun, audio: &Path) -> Result<(), String> {
        self.set_meeting_status(run, "transcribing")?;
        let speaker_models = self.diarization_models(PIPELINE)?;
        let work = self.meeting_work_dir()?;
        let (asr, speaker_stages) = MEETING_STAGES.split_at(1);
        self.update_meeting(|r| r.processing_stage = asr[0].label.to_string());
        let (segments, recognition) = self
            .recognize_meeting(run, audio, work.path(), asr[0].weight)
            .await?;
        if segments.is_empty() {
            return Err("Il riconoscitore non ha prodotto segmenti timestampati".to_string());
        }
        // The server leaves the GPU to the speaker model only once its lease is gone.
        self.run_stages(
            run,
            audio,
            speaker_stages,
            work.path(),
            Some(&speaker_models),
            true,
            asr[0].weight,
        )
        .await?;

        let turns = Diarization::read(work.path())?;
        let text: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();
        self.history.append_text(&run.id, &text.join("\n"))?;
        self.history.append_segments(&run.id, &segments)?;
        let stored = self
            .history
            .get_session(&run.id)
            .ok_or_else(|| "trascrizione riunione non trovata".to_string())?;
        let review = align_speakers(&stored.segments, &turns.exclusive, &turns.regular);
        let base = read_json(&work.path().join("provenance.json")).ok();
        let provenance = provenance(
            base.as_ref(),
            json!({ "asr": recognition }),
            &turns,
            work.path(),
            speaker_stages,
        );
        self.meetings
            .set_processing_pipeline(&run.id, PIPELINE, provenance)?;
        self.meetings.set_diarization(
            &run.id,
            turns.exclusive,
            review,
            Some(turns.regular),
            Some(run.speakers),
        )
    }

    fn meeting_work_dir(&self) -> Result<tempfile::TempDir, String> {
        let root = self.paths.cache_dir.join("english-jobs");
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        tempfile::Builder::new()
            .prefix("meeting-")
            .tempdir_in(root)
            .map_err(|e| e.to_string())
    }

    /// Transcribes the whole meeting with the full model, a few minutes of audio per request,
    /// each cut at a quiet point. Progress fills the first `weight` percent.
    async fn recognize_meeting(
        &self,
        run: &MeetingRun,
        audio: &Path,
        work: &Path,
        weight: u32,
    ) -> Result<(Vec<TranscriptSegment>, Value), String> {
        let pcm_path = work.join("audio.pcm");
        let total = decode_pcm(audio.to_path_buf(), pcm_path.clone(), &run.cancel).await?;
        // VAD splits the text at pauses and keeps the silence out of the model.
        let mut _user = self
            .ensure_backend(Some(AsrModel::Full), true, false, true, &run.cancel)
            .await?;
        let started = Instant::now();
        let mut file = File::open(&pcm_path).map_err(|e| e.to_string())?;
        let mut segments: Vec<TranscriptSegment> = Vec::new();
        let mut offset = 0u64;
        let mut requests = 0u32;
        while offset < total {
            if run.cancel.is_cancelled() {
                return Err("Operazione annullata".to_string());
            }
            let len = (PIECE_S * RATE).min(total - offset);
            let mut pcm = vec![0u8; (len * 2) as usize];
            file.seek(SeekFrom::Start(offset * 2))
                .and_then(|_| file.read_exact(&mut pcm))
                .map_err(|e| format!("Lettura audio fallita: {e}"))?;
            let cut = if offset + len < total {
                quiet_cut(&pcm, (len.saturating_sub(CUT_SEARCH_S * RATE)) as usize)
            } else {
                len as usize
            };
            pcm.truncate(cut * 2);
            let wav = encode_pcm16_to_wav(&pcm, ProcessDefaults::SAMPLE_RATE);
            // A transient failure must not throw away the pieces already done: a failed request
            // is retried, a crashed engine is restarted, each a bounded number of times.
            let (mut failures, mut restarts) = (0, 0);
            let reply = loop {
                requests += 1;
                let reply = self
                    .asr
                    .transcribe(
                        TranscribeRequest {
                            wav: wav.clone(),
                            language: &run.language,
                            verbose: true,
                            priority: InferencePriority::Batch,
                            timeout: PIECE_TIMEOUT,
                        },
                        &run.cancel,
                    )
                    .await;
                let e = match reply {
                    Ok(reply) => break reply,
                    Err(e) if run.cancel.is_cancelled() => return Err(e),
                    Err(e) => e,
                };
                tracing::warn!("Tratto della riunione da ritentare: {e}");
                // A killed server drops its connections just before it can be seen to exit.
                tokio::time::sleep(Duration::from_secs_f64(
                    ProcessDefaults::TRANSCRIBE_RETRY_DELAY_S,
                ))
                .await;
                if self.asr.is_running() {
                    failures += 1;
                    if failures >= PIECE_ATTEMPTS {
                        return Err(e);
                    }
                } else {
                    restarts += 1;
                    if restarts >= PIECE_ATTEMPTS {
                        return Err(e);
                    }
                    _user = self
                        .ensure_backend(Some(AsrModel::Full), true, false, true, &run.cancel)
                        .await?;
                }
            };
            let committed = segments.last().map_or(0.0, |s| s.end);
            segments.extend(normalize_chunk_segments(
                &parse_asr_segments(&reply.segments()),
                offset as f64 / RATE as f64,
                committed,
            ));
            offset += cut as u64;
            let done = (offset as f64 / total as f64 * f64::from(weight)) as u32;
            self.update_meeting(|r| r.progress = done.min(weight));
        }
        let recognition = json!({
            "engine": "crispasr",
            "model": ASR_MODEL,
            "model_file": self.asr.loaded_model().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
            "language": run.language,
            "vad": true,
            "requests": requests,
            "seconds": started.elapsed().as_secs_f64(),
        });
        Ok((segments, recognition))
    }

    /// Runs the XPU stages under one engine lease, reporting weighted progress after `base`.
    #[allow(clippy::too_many_arguments)]
    async fn run_stages(
        &self,
        run: &MeetingRun,
        audio: &Path,
        stages: &[Stage],
        work: &Path,
        diarization_models: Option<&Path>,
        store_status: bool,
        base: u32,
    ) -> Result<(), String> {
        let _engine = self.acquire_engine().await?;
        locked(&self.meeting).engine_running = true;
        let logs = self.paths.cache_dir.join("logs");
        let mut completed = base;
        for stage in stages {
            if run.cancel.is_cancelled() {
                return Err("Operazione annullata".to_string());
            }
            self.update_meeting(|r| r.processing_stage = stage.label.to_string());
            let is_diarization = stage.name.starts_with("diar");
            if is_diarization {
                self.update_meeting(|r| r.status = "diarizing".to_string());
                if store_status {
                    self.meetings.set_status(&run.id, "diarizing", false)?;
                }
            }
            run_xpu_stage(
                XpuStage {
                    project_root: &self.project_root,
                    stage: stage.name,
                    source: audio,
                    work_dir: work,
                    models_dir: &self.paths.meeting_models_dir,
                    diarization_models,
                    speakers: run.speakers,
                    logs_dir: &logs,
                },
                &self.gpu_guard,
                &run.cancel,
                |p| {
                    self.update_meeting(|r| {
                        r.progress = completed + stage.weight * p / 100;
                        if is_diarization {
                            r.diarization_progress = p;
                        }
                    })
                },
            )
            .await
            .map_err(|e| format!("{}: {e}", stage.label))?;
            completed += stage.weight;
        }
        Ok(())
    }

    // ---- Speakers rerun ----

    /// Recomputes only the speakers, keeping stable ids and every manual edit.
    pub fn rerun_meeting_diarization(
        self: &Arc<Self>,
        session_id: &str,
        num_speakers: u32,
    ) -> Result<(), String> {
        if self.is_batch_busy() {
            return Err("Attendi la fine della coda delle riunioni.".to_string());
        }
        self.require_meeting_available()?;
        let speakers = validate_speakers(num_speakers)?;
        let meeting = self
            .meetings
            .get(session_id)
            .ok_or_else(|| "Riunione non trovata.".to_string())?;
        if meeting.session.segments.is_empty() {
            return Err(
                "La riunione non contiene segmenti timestampati da riutilizzare.".to_string(),
            );
        }
        let audio = self.meetings.recording_path(session_id).ok_or_else(|| {
            "Audio della riunione non disponibile: impossibile ricalcolare gli interlocutori."
                .to_string()
        })?;
        let pipeline = pipeline_id(&meeting);
        let diarization_models = self.diarization_models(&pipeline)?;
        let run = Arc::new(MeetingRun {
            id: session_id.to_string(),
            language: meeting.session.language.clone(),
            speakers,
            cancel: CancellationToken::new(),
            tracks: Mutex::new(Vec::new()),
        });
        let text = |key: &str| {
            meeting
                .metadata
                .acquisition
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("realtime")
                .to_string()
        };
        self.claim_meeting(
            &run,
            MeetingRuntimeSnapshot {
                id: session_id.to_string(),
                mode: text("mode"),
                status: "diarizing".to_string(),
                model: meeting.session.model.clone(),
                language: meeting.session.language.clone(),
                operation: "rediarization".to_string(),
                ..Default::default()
            },
        )?;
        let ctrl = Arc::clone(self);
        tokio::spawn(async move {
            let result = ctrl
                .recompute_speakers(&run, &audio, &pipeline, &diarization_models)
                .await;
            // The stored status describes the transcription: a failed rerun must not change it.
            match result {
                Ok(()) => ctrl.release_meeting("completed", ""),
                Err(_) if run.cancel.is_cancelled() => {
                    ctrl.release_meeting(ctrl.interruption_status(), "");
                }
                Err(e) => ctrl.release_meeting("error", &e),
            }
        });
        Ok(())
    }

    /// Meetings older than the pinned pipelines keep their own diarization model, when it is
    /// installed.
    fn diarization_models(&self, pipeline: &str) -> Result<PathBuf, String> {
        let legacy = &self.paths.diarization_models_dir;
        if !PINNED_SPEAKER_PIPELINES.contains(&pipeline) && legacy.join("community-1").is_dir() {
            return Ok(legacy.clone());
        }
        self.require_speaker_models()?;
        MeetingManifest::load(&self.project_root, &self.paths.meeting_models_dir)?
            .diarization_root()
            .ok_or_else(|| "Modello degli interlocutori non configurato.".to_string())
    }

    async fn recompute_speakers(
        &self,
        run: &MeetingRun,
        audio: &Path,
        pipeline: &str,
        models: &Path,
    ) -> Result<(), String> {
        let stages: &[Stage] = if PINNED_SPEAKER_PIPELINES.contains(&pipeline) {
            &SPEAKER_STAGES
        } else {
            &LEGACY_SPEAKER_STAGES
        };
        let work = self.meeting_work_dir()?;
        self.run_stages(run, audio, stages, work.path(), Some(models), false, 0)
            .await?;
        let turns = Diarization::read(work.path())?;
        let meeting = self
            .meetings
            .get(&run.id)
            .ok_or_else(|| "Riunione non trovata.".to_string())?;
        if PINNED_SPEAKER_PIPELINES.contains(&pipeline) {
            let mut stored = meeting
                .metadata
                .processing_pipeline
                .as_ref()
                .and_then(|p| p.get("provenance"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let base = read_json(&work.path().join("provenance.json")).ok();
            stored.insert(
                "last_diarization".to_string(),
                provenance(
                    base.as_ref(),
                    json!({"operation": "diarization_only"}),
                    &turns,
                    work.path(),
                    stages,
                ),
            );
            self.meetings
                .set_processing_pipeline(&run.id, pipeline, Value::Object(stored))?;
        }
        // The review may be edited while the worker runs, and up to the moment it is replaced.
        while !self.replace_speakers(run, &turns)? {}
        self.meetings
            .set_status(&run.id, "completed", meeting.session.status != "completed")
    }

    /// `false` when the review was edited meanwhile: the edit must be merged too.
    fn replace_speakers(&self, run: &MeetingRun, turns: &Diarization) -> Result<bool, String> {
        let meeting = self
            .meetings
            .get(&run.id)
            .ok_or_else(|| "Riunione non trovata.".to_string())?;
        let (mut exclusive, mut regular) = (turns.exclusive.clone(), turns.regular.clone());
        if !meeting.metadata.diarization_segments.is_empty() {
            let mapping =
                build_speaker_id_mapping(&meeting.metadata.diarization_segments, &exclusive);
            exclusive = remap_speaker_ids(&exclusive, &mapping);
            regular = remap_speaker_ids(&regular, &mapping);
        }
        let mut review = align_speakers(&meeting.session.segments, &exclusive, &regular);
        if !meeting.metadata.review_segments.is_empty() {
            review = preserve_review_edits(&meeting.metadata.review_segments, &review);
        }
        self.meetings.replace_diarization(
            &run.id,
            Some(meeting.metadata.review_revision),
            exclusive,
            review,
            Some(regular),
            Some(run.speakers),
        )
    }

    // ---- Startup recovery ----

    /// Turns journals and loose tracks left by a crash back into meeting recordings.
    pub(super) fn recover_orphaned_recordings(&self) {
        let recovered = MicrophoneRecorder::recover_orphaned(&self.paths.recordings_dir);
        if !recovered.is_empty() {
            self.info(&format!(
                "Recuperate {} registrazioni interrotte",
                recovered.len()
            ));
        }
        let mut grouped: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for path in fs::read_dir(&self.paths.recordings_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
        {
            let Some(stem) = path
                .extension()
                .is_some_and(|e| e == "flac")
                .then(|| path.file_stem().and_then(|s| s.to_str()))
                .flatten()
            else {
                continue;
            };
            if let Some((id, _)) = stem.split_once("-source-") {
                grouped
                    .entry(id.to_string())
                    .or_default()
                    .push(path.clone());
            }
        }
        for (id, mut tracks) in grouped {
            if self.is_shutting_down() {
                return;
            }
            tracks.sort();
            let Some(meeting) = self.meetings.get(&id) else {
                continue;
            };
            let has_audio = self
                .paths
                .recordings_dir
                .join(format!("{id}.flac"))
                .is_file();
            if has_audio || self.is_meeting_session_active(&id) {
                continue;
            }
            if let Err(e) = self.recover_meeting(&id, &meeting, &tracks) {
                self.notify_error(format!("Recupero audio riunione fallito: {e}"));
            }
        }
    }

    fn recover_meeting(
        &self,
        id: &str,
        meeting: &LoadedMeeting,
        tracks: &[PathBuf],
    ) -> Result<(), String> {
        let infos = tracks
            .iter()
            .map(|p| recording_info(p))
            .collect::<Result<Vec<RecordingInfo>, _>>()?;
        let planned = meeting.metadata.acquisition.get("sources");
        let sources: Vec<Value> = infos
            .iter()
            .zip(tracks)
            .map(|(info, path)| {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                // A track may be missing: its number, not its position, names the source.
                let source_id = stem.strip_prefix(&format!("{id}-")).unwrap_or(&stem);
                let mut item = planned
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|s| s.get("id").and_then(Value::as_str) == Some(source_id))
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_else(|| {
                        let number = source_id.trim_start_matches("source-");
                        Map::from_iter([
                            ("id".to_string(), json!(source_id)),
                            ("source".to_string(), json!("recovered")),
                            ("label".to_string(), json!(format!("Recuperata {number}"))),
                        ])
                    });
                item.insert("offset_s".to_string(), json!(0.0));
                item.insert("recording".to_string(), json!(info));
                Value::Object(item)
            })
            .collect();
        let inputs: Vec<(PathBuf, f64)> = tracks.iter().map(|p| (p.clone(), 0.0)).collect();
        self.store_mix(id, &inputs, infos[0].sample_rate, json!(sources))?;
        self.meetings.set_status(id, "interrupted", true)
    }
}

fn stop_track(track: &mut Track) {
    if let Some(capture) = track.capture.take() {
        capture.stop();
    }
    if let Some(route) = track.route.take() {
        route.close();
    }
}

fn pipeline_id(meeting: &LoadedMeeting) -> String {
    meeting
        .metadata
        .processing_pipeline
        .as_ref()
        .and_then(|p| p.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("whisper")
        .to_string()
}

struct Diarization {
    exclusive: Vec<DiarizationTurn>,
    regular: Vec<DiarizationTurn>,
    configuration: Map<String, Value>,
}

impl Diarization {
    fn read(work: &Path) -> Result<Self, String> {
        let data = read_json(&work.join("diarization.json"))?;
        let turns = |key: &str| -> Result<Vec<DiarizationTurn>, String> {
            serde_json::from_value(data.get(key).cloned().unwrap_or(Value::Null))
                .map_err(|e| format!("Risultato degli interlocutori non valido ({key}): {e}"))
        };
        let mut configuration = data
            .get("configuration")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        configuration.insert(
            "models".to_string(),
            data.get("model_hashes").cloned().unwrap_or(json!({})),
        );
        Ok(Self {
            exclusive: turns("exclusive")?,
            regular: turns("regular")?,
            configuration,
        })
    }
}

pub(super) fn transcription_model_missing() -> String {
    format!(
        "Scarica {} in Impostazioni prima di avviare la riunione.",
        AsrModel::Full.label()
    )
}

/// Sample index of the quietest 100 ms frame at or after `from` (the end of the piece if
/// none): a cut there never splits a word.
fn quiet_cut(pcm16: &[u8], from: usize) -> usize {
    const FRAME: usize = (RATE / 10) as usize;
    let samples = pcm16.len() / 2;
    let energy = |start: usize| -> u64 {
        (start..start + FRAME)
            .map(|i| i64::from(i16::from_le_bytes([pcm16[2 * i], pcm16[2 * i + 1]])).unsigned_abs())
            .sum()
    };
    (from..samples.saturating_sub(FRAME))
        .step_by(FRAME)
        .min_by_key(|&start| energy(start))
        .map_or(samples, |start| start + FRAME / 2)
}

fn read_json(path: &Path) -> Result<Value, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let raw = fs::read_to_string(path).map_err(|e| format!("{name} non leggibile: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("{name} non valido: {e}"))
}

fn provenance(
    base: Option<&Value>,
    source_audit: Value,
    turns: &Diarization,
    work: &Path,
    stages: &[Stage],
) -> Value {
    let mut out = base.and_then(Value::as_object).cloned().unwrap_or_default();
    out.insert("source_audit".to_string(), source_audit);
    out.insert(
        "diarization".to_string(),
        Value::Object(turns.configuration.clone()),
    );
    let results: Map<String, Value> = stages
        .iter()
        .filter_map(|s| {
            let value = read_json(&work.join(format!("{}-result.json", s.name))).ok()?;
            Some((s.name.to_string(), value))
        })
        .collect();
    out.insert("stages".to_string(), Value::Object(results));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::test_support::{fixture, tone};

    #[tokio::test]
    async fn tracks_of_a_crashed_meeting_are_mixed_and_stored() {
        let f = fixture(vec![]).await;
        let id = f
            .ctrl
            .meetings
            .create(ASR_MODEL, "it", "multisource", "", "realtime", 0)
            .unwrap();
        for n in 1..=2 {
            let recorder = MicrophoneRecorder::new(
                format!("{id}-source-{n}"),
                f.ctrl.paths.recordings_dir.clone(),
                CAPTURE_RATE,
            );
            recorder.write(&tone(6.0)).unwrap();
            recorder.abandon(); // what a crash leaves behind: a journal
        }
        f.ctrl.recover_orphaned_recordings();
        let meeting = f.ctrl.get_meeting(&id).unwrap();
        assert_eq!(meeting.session.status, "interrupted");
        let duration = meeting.metadata.recording["duration_s"].as_f64().unwrap();
        assert!((duration - 2.0).abs() < 0.05, "{duration}");
        let sources = meeting.metadata.acquisition["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 2);
        assert!(f.ctrl.meetings.playback_path(&id).is_some());
    }

    #[tokio::test]
    async fn a_recovered_track_keeps_its_own_source() {
        let f = fixture(vec![]).await;
        let id = f
            .ctrl
            .meetings
            .create(ASR_MODEL, "it", "multisource", "", "realtime", 0)
            .unwrap();
        let planned = json!([
            {"id": "source-1", "source": "microphone", "label": "Microfono"},
            {"id": "source-2", "source": "system", "label": "Audio di sistema"},
        ]);
        f.ctrl.meetings.set_source_recordings(&id, planned).unwrap();
        let recorder = MicrophoneRecorder::new(
            format!("{id}-source-2"),
            f.ctrl.paths.recordings_dir.clone(),
            CAPTURE_RATE,
        );
        recorder.write(&tone(6.0)).unwrap();
        recorder.abandon();
        f.ctrl.recover_orphaned_recordings();
        let meeting = f.ctrl.get_meeting(&id).unwrap();
        let sources = meeting.metadata.acquisition["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0]["id"], "source-2");
        assert_eq!(sources[0]["source"], "system");
    }

    #[tokio::test]
    async fn a_recording_stops_even_when_its_status_is_not_writable() {
        let f = fixture(vec![]).await;
        let run = Arc::new(MeetingRun {
            id: "inesistente".to_string(),
            language: "it".to_string(),
            speakers: 0,
            cancel: CancellationToken::new(),
            tracks: Mutex::new(Vec::new()),
        });
        {
            let mut state = locked(&f.ctrl.meeting);
            state.active = Some(run);
            state.runtime.status = "recording".to_string();
        }
        f.ctrl.finish_meeting_realtime().unwrap();
        assert!(!f.ctrl.take_notifications().is_empty());
    }

    #[tokio::test]
    async fn retention_never_touches_the_meeting_in_use() {
        let f = fixture(vec![]).await;
        let id = f
            .ctrl
            .meetings
            .create(ASR_MODEL, "it", "file", "", "file", 0)
            .unwrap();
        let canonical = f.ctrl.paths.recordings_dir.join(format!("{id}.flac"));
        let recorder =
            MicrophoneRecorder::new(id.clone(), f.ctrl.paths.recordings_dir.clone(), 16_000);
        recorder.write(&tone(1.0)).unwrap();
        recorder.finalize().unwrap();
        f.ctrl.store_canonical(&id, &canonical, json!([])).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
        fs::File::options()
            .write(true)
            .open(&canonical)
            .unwrap()
            .set_modified(old)
            .unwrap();
        locked(&f.ctrl.settings).meeting_audio_retention_days = 30;
        locked(&f.ctrl.meeting).active = Some(Arc::new(MeetingRun {
            id: id.clone(),
            language: "it".to_string(),
            speakers: 0,
            cancel: CancellationToken::new(),
            tracks: Mutex::new(Vec::new()),
        }));
        f.ctrl.prune_archives();
        assert!(canonical.is_file());
        locked(&f.ctrl.meeting).active = None;
        f.ctrl.prune_archives();
        assert!(!canonical.is_file());
    }

    #[tokio::test]
    async fn meetings_are_refused_without_models_or_with_bad_input() {
        let f = fixture(vec![]).await;
        let source = |s: &str| MeetingSourceSpec {
            source: s.to_string(),
            selected_input: String::new(),
        };
        for (sources, language, speakers) in [
            (vec![], "it", 0),
            (vec![source("system"), source("system")], "it", 0),
            (vec![source("system")], "xx", 0),
            (vec![source("system")], "it", 21),
            (vec![source("system")], "it", 0),
        ] {
            assert!(
                f.ctrl
                    .start_meeting_realtime(sources, language, speakers)
                    .is_err()
            );
        }
        assert!(f.ctrl.list_meetings(10).is_empty(), "nothing is created");
        assert!(!f.ctrl.is_meeting_busy());
    }

    #[test]
    fn pieces_are_cut_in_the_quietest_frame() {
        let rate = RATE as usize;
        let mut pcm = Vec::new();
        for i in 0..10 * rate {
            // Loud everywhere except 7.0–7.3 s.
            let quiet = (7 * rate..7 * rate + 3 * rate / 10).contains(&i);
            let sample: i16 = if quiet {
                0
            } else if i % 2 == 0 {
                8000
            } else {
                -8000
            };
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        let cut = quiet_cut(&pcm, 5 * rate);
        assert!((7 * rate..7 * rate + 3 * rate / 10).contains(&cut), "{cut}");
        assert_eq!(
            quiet_cut(&pcm[..100], 0),
            50,
            "too short: the end of the piece"
        );
    }

    #[test]
    fn stage_weights_cover_the_whole_progress_bar() {
        for stages in [&MEETING_STAGES[..], &SPEAKER_STAGES, &LEGACY_SPEAKER_STAGES] {
            assert_eq!(stages.iter().map(|s| s.weight).sum::<u32>(), 100);
        }
    }

    #[test]
    fn speaker_count_is_bounded() {
        assert_eq!(validate_speakers(0), Ok(0));
        assert_eq!(validate_speakers(20), Ok(20));
        assert!(validate_speakers(21).is_err());
    }
}
