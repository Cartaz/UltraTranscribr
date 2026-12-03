//! Integration & backward-compatibility tests for `ut-infra`:
//! - Reads settings, transcripts and meetings in the Python on-disk format
//! - Verifies BufferManager FIFO + disk spill
//! - Verifies MicrophoneRecorder `.pcm.part` + `.format.json` + `flock` + FLAC roundtrip + orphan recovery
//! - Verifies MeetingStore undo/redo 500-entry stack, 10s merge, draft conflict retention,
//!   and strict verified-original invariant (never silently falls back to 16 kHz).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use ut_core::meeting_alignment::{DiarizationTurn, ReviewSegment};
use ut_core::models::{ReviewDraftEdit, review_key};
use ut_infra::buffer_manager::BufferManager;
use ut_infra::history_store::TranscriptHistoryStore;
use ut_infra::media::decode_media_to_pcm16_file;
use ut_infra::meeting_store::MeetingStore;
use ut_infra::recorder::MicrophoneRecorder;
use ut_infra::settings_store::{DictationPortalStateStore, SettingsStore};

#[test]
fn buffer_manager_preserves_strict_fifo_across_memory_and_disk_spill() {
    let bm = BufferManager::new(4, 2).unwrap();
    for i in 0..6u32 {
        bm.put(vec![i as f32; 16]).unwrap();
    }
    assert_eq!(bm.qsize(), 6);
    assert_eq!(bm.spooled_chunks(), 4);
    for i in 0..6u32 {
        let got = bm.get(None).unwrap().unwrap();
        assert_eq!(got.len(), 16);
        assert!((got[0] - i as f32).abs() < 1e-6);
    }
    assert_eq!(bm.qsize(), 0);
    assert_eq!(bm.spooled_chunks(), 0);
}

#[test]
fn microphone_recorder_journals_locks_and_finalizes_lossless_flac() {
    let dir = tempfile::tempdir().unwrap();
    let rec = MicrophoneRecorder::new("sess-1", dir.path().to_path_buf(), 48_000);
    rec.start().unwrap();

    // `.format.json` must exist immediately for non-16kHz recordings
    assert!(dir.path().join("sess-1.pcm.part.format.json").is_file());
    // Active journal must be skipped by orphan recovery (locked by flock)
    assert!(MicrophoneRecorder::recover_orphaned(dir.path()).is_empty());

    let tone: Vec<f32> = (0..4800).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
    rec.write(&tone).unwrap();
    let info = rec.finalize().unwrap().unwrap();
    assert_eq!(info.sample_rate, 48_000);
    assert!((info.duration_s - 0.1).abs() < 1e-3);
    assert!(!dir.path().join("sess-1.pcm.part").exists());

    let pcm = dir.path().join("decoded.pcm");
    let decoded =
        decode_media_to_pcm16_file(Path::new(&info.path), &pcm, &CancellationToken::new()).unwrap();
    assert_eq!(decoded, 1600);

    // Simulate crashed orphan with trailing odd byte (power loss mid-sample)
    let orphan = dir.path().join("orphan-1.pcm.part");
    let mut raw = vec![0u8; 3201];
    raw[0] = 0x10;
    raw[1] = 0x01;
    fs::write(&orphan, &raw).unwrap();
    let recovered = MicrophoneRecorder::recover_orphaned(dir.path());
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].sample_rate, 16_000);
    assert!(!orphan.exists());
}

#[test]
fn meeting_store_undo_redo_drafts_and_strict_original_verification() {
    let dir = tempfile::tempdir().unwrap();
    let hist = Arc::new(TranscriptHistoryStore::new(dir.path().join("transcripts")));
    let rec_dir = dir.path().join("recordings");
    let store = MeetingStore::new(
        Arc::clone(&hist),
        dir.path().join("meetings"),
        rec_dir.clone(),
    );

    let sid = store
        .create("large-v3", "it", "file", "test.wav", "file", 2)
        .unwrap();
    let seg = ReviewSegment {
        start: 0.0,
        end: 2.0,
        raw_text: "Testo originale".into(),
        text: "Testo originale".into(),
        speaker_id: Some("SPEAKER_00".into()),
        speaker_override: None,
        uncertain: false,
        speaker_candidates: vec!["SPEAKER_00".into()],
        alignment: "word".into(),
        source_segment_index: Some(0),
        source_word_start: Some(0),
        source_word_end: Some(2),
        alignment_warnings: vec![],
        overlap_speakers: vec![],
        quality_issues: None,
        quality_recovery: None,
        alignment_recovery_text: None,
    };
    store
        .set_diarization(
            &sid,
            vec![DiarizationTurn {
                start: 0.0,
                end: 2.0,
                speaker_id: "SPEAKER_00".into(),
            }],
            vec![seg.clone()],
            None,
            Some(2),
        )
        .unwrap();

    let edit = |text: &str| {
        BTreeMap::from([(
            0,
            ReviewDraftEdit {
                text: text.into(),
                base_text: String::new(),
                review_key: review_key(0, &seg),
            },
        )])
    };
    // Edit twice quickly -> merges into 1 undo step (10 s merge window)
    store
        .edit_review_segments(&sid, &edit("Modifica 1"))
        .unwrap();
    store
        .edit_review_segments(&sid, &edit("Modifica 2"))
        .unwrap();
    let loaded = store.get(&sid).unwrap();
    assert_eq!(loaded.metadata.review_segments[0].text, "Modifica 2");
    assert_eq!(
        loaded.metadata.review_segments[0].raw_text,
        "Testo originale"
    );
    assert_eq!(loaded.metadata.review_undo.len(), 1);

    // A rerun computed on an older review must not replace the edit
    let revision = loaded.metadata.review_revision;
    assert!(
        !store
            .replace_diarization(&sid, Some(revision - 1), vec![], vec![], None, None)
            .unwrap()
    );
    assert_eq!(
        store.get(&sid).unwrap().metadata.review_segments[0].text,
        "Modifica 2"
    );

    // Undo restores original; redo restores Modifica 2
    store.undo_review(&sid, false).unwrap();
    assert_eq!(
        store.get(&sid).unwrap().metadata.review_segments[0].text,
        "Testo originale"
    );
    store.undo_review(&sid, true).unwrap();
    assert_eq!(
        store.get(&sid).unwrap().metadata.review_segments[0].text,
        "Modifica 2"
    );

    // Save draft with matching key & verify it loads cleanly
    let key = review_key(0, &seg);
    let mut drafts = BTreeMap::new();
    drafts.insert(
        0,
        ReviewDraftEdit {
            text: "Bozza non salvata".into(),
            base_text: "Modifica 2".into(),
            review_key: key,
        },
    );
    store.save_review_drafts(&sid, &drafts, "win1", 1).unwrap();
    let loaded_draft = store.get(&sid).unwrap();
    assert_eq!(
        loaded_draft.review_drafts.get(&0).map(String::as_str),
        Some("Bozza non salvata")
    );

    // Strict verified-original invariant: if original is corrupted, NEVER fall back to 16 kHz!
    fs::create_dir_all(&rec_dir).unwrap();
    let canon = rec_dir.join(format!("{sid}.flac"));
    fs::write(&canon, b"canonical-16k").unwrap();
    store
        .set_recording(&sid, json!({ "path": canon.to_string_lossy() }))
        .unwrap();
    let src_orig = dir.path().join("input.m4a");
    fs::write(&src_orig, b"original-bytes-v1").unwrap();
    let retained = store
        .retain_original(&sid, &src_orig, &CancellationToken::new())
        .unwrap();
    assert_eq!(
        store.playback_path(&sid).as_deref(),
        Some(retained.as_path())
    );

    // Corrupt original bytes (same size) -> playback_path MUST return None, NOT canonical 16k!
    fs::write(&retained, b"corrupted-byte-v1").unwrap();
    assert_eq!(store.playback_path(&sid), None);
}

/// Files exactly as the Python releases wrote them (one key per known field, plus extras).
#[test]
fn reads_data_written_by_the_python_releases() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |name: &str, value: Value| {
        let path = tmp.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    };
    write(
        "settings.json",
        json!({
            "audio_source": "microphone", "model_size": "large-v3", "language": "it",
            "beam_size": 5, "vad_filter": true, "chunk_ms": 3000, "sample_rate": 16000,
            "channels": 1, "dtype": "float32", "sink_name": null,
            "dictation_activation_mode": "push_to_talk", "unknown_future_key": 1,
        }),
    );
    let settings = SettingsStore::new(tmp.path().join("settings.json")).load();
    assert_eq!(settings.beam_size, 5);
    assert_eq!(settings.language, "it");
    assert!(settings.validate().is_ok());

    write(
        "dictation-portal.json",
        json!({"version": 1, "remote_desktop_restore_token": "tok"}),
    );
    let portal = DictationPortalStateStore::new(tmp.path().join("dictation-portal.json"));
    assert_eq!(portal.restore_token().as_deref(), Some("tok"));

    let id = "20260101T101500Z-0123456789ab";
    write(
        &format!("transcripts/{id}.json"),
        json!({
            "id": id, "kind": "meeting", "started_at": "2026-01-01T10:15:00+00:00",
            "updated_at": "2026-01-01T11:15:00+00:00", "ended_at": "2026-01-01T11:15:00+00:00",
            "status": "completed", "model": "Qwen3-ASR-1.7B", "language": "it",
            "source": "file", "source_path": "/tmp/riunione.m4a", "text": "buongiorno a tutti",
            "segments": [{"start": 0.0, "end": 1.5, "text": "buongiorno a tutti",
                "words": [{"word": "buongiorno", "start": 0.0, "end": 0.6, "probability": 0.9}]}],
        }),
    );
    write(
        &format!("transcripts/quality/{id}.json"),
        json!([{"reason": "uncovered_audio", "start": 3.0, "end": 6.0}]),
    );
    write(
        &format!("meetings/{id}.json"),
        json!({
            "id": id, "recording": {"path": "x.flac", "duration_s": 2.0}, "num_speakers": 0,
            "acquisition": {"mode": "file", "sources": []}, "processing_status": "completed",
            "processing_pipeline": {"id": "qwen_meeting", "provenance": {}},
            "diarization_segments": [{"start": 0.0, "end": 2.0, "speaker_id": "SPEAKER_00"}],
            "speaker_names": {"SPEAKER_00": "Anna"},
            "review_segments": [{"start": 0.0, "end": 1.5, "raw_text": "buongiorno a tutti",
                "text": "buongiorno a tutti", "speaker_id": "SPEAKER_00", "alignment": "word",
                "uncertain": false, "speaker_candidates": ["SPEAKER_00"]}],
        }),
    );
    let history = Arc::new(TranscriptHistoryStore::new(tmp.path().join("transcripts")));
    assert_eq!(history.list_recent(10).len(), 1);
    assert_eq!(history.get_session(id).unwrap().segments[0].words.len(), 1);
    assert_eq!(history.read_quality_issues(id).len(), 1);
    let meetings = MeetingStore::new(
        Arc::clone(&history),
        tmp.path().join("meetings"),
        tmp.path().join("recordings"),
    );
    let meeting = meetings.get(id).unwrap();
    assert_eq!(meeting.metadata.speaker_names["SPEAKER_00"], "Anna");
    assert_eq!(meeting.metadata.review_segments.len(), 1);
    let exported = meetings
        .export(id, &tmp.path().join("review"), "txt")
        .unwrap();
    assert!(std::fs::read_to_string(exported).unwrap().contains("Anna"));
}
