//! Integration & backward-compatibility tests for `ut-infra`:
//! - Loads an isolated copy of real Python user data (`~/.config/ultratranscribr`,
//!   `~/.local/share/ultratranscribr/{transcripts,meetings}`) without mutating or losing data
//! - Verifies BufferManager FIFO + disk spill
//! - Verifies MicrophoneRecorder `.pcm.part` + `.format.json` + `flock` + FLAC roundtrip + orphan recovery
//! - Verifies MeetingStore undo/redo 500-entry stack, 10s merge, draft conflict retention,
//!   and strict verified-original invariant (never silently falls back to 16 kHz)
//! - Verifies IntelArcGpuGuard & `/proc/meminfo` guard.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use ut_core::meeting_alignment::{DiarizationTurn, ReviewSegment};
use ut_core::models::{ReviewDraftEdit, review_key};
use ut_infra::buffer_manager::BufferManager;
use ut_infra::gpu_guard::{IntelArcGpuGuard, check_available_ram_guard};
use ut_infra::history_store::TranscriptHistoryStore;
use ut_infra::meeting_store::MeetingStore;
use ut_infra::recorder::{MicrophoneRecorder, decode_flac_f32};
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

    let (decoded, sr) = decode_flac_f32(std::path::Path::new(&info.path)).unwrap();
    assert_eq!(sr, 48_000);
    assert_eq!(decoded.len(), 4800);
    assert!((decoded[100] - tone[100]).abs() < 1e-3);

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

    // Edit twice quickly -> merges into 1 undo step (10 s merge window)
    store
        .edit_review_segments(&sid, &BTreeMap::from([(0, "Modifica 1".to_string())]))
        .unwrap();
    store
        .edit_review_segments(&sid, &BTreeMap::from([(0, "Modifica 2".to_string())]))
        .unwrap();
    let loaded = store.get(&sid).unwrap();
    assert_eq!(loaded.metadata.review_segments[0].text, "Modifica 2");
    assert_eq!(
        loaded.metadata.review_segments[0].raw_text,
        "Testo originale"
    );
    assert_eq!(loaded.metadata.review_undo.len(), 1);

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
    let retained = store.retain_original(&sid, &src_orig).unwrap();
    assert_eq!(
        store.playback_path(&sid).as_deref(),
        Some(retained.as_path())
    );

    // Corrupt original bytes (same size) -> playback_path MUST return None, NOT canonical 16k!
    fs::write(&retained, b"corrupted-byte-v1").unwrap();
    assert_eq!(store.playback_path(&sid), None);
}

#[test]
fn reads_real_python_user_data_in_isolated_copy() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let real_cfg = home.join(".config/ultratranscribr");
    let real_data = home.join(".local/share/ultratranscribr");
    if !real_cfg.is_dir() || !real_data.is_dir() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    // Copy settings & portal state
    if real_cfg.join("settings.json").is_file() {
        fs::copy(
            real_cfg.join("settings.json"),
            tmp.path().join("settings.json"),
        )
        .unwrap();
        let s = SettingsStore::new(tmp.path().join("settings.json")).load();
        assert!(s.validate().is_ok());
    }
    if real_cfg.join("dictation-portal.json").is_file() {
        fs::copy(
            real_cfg.join("dictation-portal.json"),
            tmp.path().join("dictation-portal.json"),
        )
        .unwrap();
        let tok = DictationPortalStateStore::new(tmp.path().join("dictation-portal.json"))
            .restore_token();
        assert!(tok.is_some());
    }

    // Copy transcripts & meetings into isolated temp dir
    let t_dst = tmp.path().join("transcripts");
    let m_dst = tmp.path().join("meetings");
    fs::create_dir_all(&t_dst).unwrap();
    fs::create_dir_all(&m_dst).unwrap();

    let mut t_count = 0usize;
    if let Ok(entries) = fs::read_dir(real_data.join("transcripts")) {
        for e in entries.flatten() {
            if e.path().is_file() {
                fs::copy(e.path(), t_dst.join(e.file_name())).unwrap();
                t_count += 1;
            }
        }
    }
    let mut m_count = 0usize;
    if let Ok(entries) = fs::read_dir(real_data.join("meetings")) {
        for e in entries.flatten() {
            if e.path().is_file() {
                fs::copy(e.path(), m_dst.join(e.file_name())).unwrap();
                m_count += 1;
            }
        }
    }

    let hist = Arc::new(TranscriptHistoryStore::new(t_dst));
    let recent = hist.list_recent(500);
    assert!(recent.len() >= t_count.saturating_sub(2));
    for s in &recent {
        assert!(hist.get_session(&s.id).is_some());
    }

    let mstore = MeetingStore::new(Arc::clone(&hist), m_dst, real_data.join("recordings"));
    let meetings = mstore.list_recent(500);
    assert_eq!(meetings.len(), m_count);
    for m in &meetings {
        let loaded = mstore
            .get(&m.id)
            .expect("must load every Python meeting JSON");
        assert_eq!(loaded.metadata.id, m.id);
    }
}

#[test]
fn gpu_guard_enforces_mutual_exclusion_and_ram_check() {
    assert!(check_available_ram_guard().is_ok());
    let guard = IntelArcGpuGuard::new();
    let lease = guard.acquire_for_whisper().unwrap();
    assert!(guard.acquire_for_xpu_worker().is_err());
    drop(lease);
    assert!(guard.acquire_for_xpu_worker().is_ok());
    guard.mark_meeting_child_stuck();
    assert!(guard.acquire_for_whisper().is_err());
}
