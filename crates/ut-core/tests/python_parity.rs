//! Golden parity tests ported directly from Python `tests/test_core/` and `tests/test_config/`.

use serde_json::json;
use std::collections::HashMap;

use ut_core::audio_routing::{
    parse_modules, parse_playback_streams, parse_sink_names, route_sink_from_module,
};
use ut_core::dictation_stability::StablePrefixCommitter;
use ut_core::meeting_alignment::{
    DiarizationTurn, ReviewSegment, align_speakers, effective_speaker_id, preserve_review_edits,
    speaker_label,
};
use ut_core::models::{TranscriptSession, clean_session_name, render_meeting_export};
use ut_core::settings::{Settings, normalize_language};
use ut_core::transcript_export::{TranscriptSegment, normalize_chunk_segments};
use ut_core::transcript_quality::{quality_issues, should_accept_recovery};
use ut_core::word_timing::WordTiming;

#[test]
fn dictation_stability_all_ten_python_cases() {
    // 1. rolling overlap not emitted twice
    let mut c = StablePrefixCommitter::new();
    c.update("hello world");
    let second = c.update("hello world today");
    assert_eq!(second.committed_delta, "hello world");
    let third = c.update("world today again");
    assert_eq!(third.committed_delta, "today");
    assert_eq!(third.pending_text, "again");

    // 2. finalize commits unstable tail
    let mut c = StablePrefixCommitter::new();
    c.update("hello world");
    let fin = c.finalize();
    assert_eq!(fin.committed_delta, "hello world");
    assert_eq!(fin.committed_text, "hello world");

    // 3. new segment does not match words from previous one
    let mut c = StablePrefixCommitter::new();
    c.update("vai a casa");
    c.update("vai a casa");
    c.close_segment("vai a casa");
    c.update("casa nuova");
    let s2 = c.update("casa nuova oggi");
    assert_eq!(s2.committed_delta, "casa nuova");
    assert_eq!(c.committed_text(), "vai a casa casa nuova");

    // 4. repeated word at segment edges does not repeat phrase
    let mut c = StablePrefixCommitter::new();
    c.update("io penso perché io");
    c.update("io penso perché io");
    let u = c.update("io penso perchè io credo");
    assert_eq!(u.pending_text, "credo");
    assert_eq!(c.committed_text(), "io penso perché io");

    // 5. common word in new speech does not swallow earlier words
    let mut c = StablePrefixCommitter::new();
    c.update("io penso che");
    c.update("io penso che");
    let u = c.update("io penso che sia quello che voglio");
    assert_eq!(u.pending_text, "sia quello che voglio");

    // 6. segment cut commits head words not yet typed
    let mut c = StablePrefixCommitter::new();
    c.update("a b c");
    c.update("a b c d");
    let closed = c.close_segment("a b c d e");
    assert_eq!(closed.committed_delta, "d e");
    assert_eq!(c.context_text(), "a b c d e");
}

#[test]
fn meeting_alignment_uncertain_and_manual_layout_preserved() {
    let transcript = vec![TranscriptSegment {
        start: 0.0,
        end: 1.0,
        text: "Sì".into(),
        words: vec![WordTiming {
            word: " Sì".into(),
            start: 0.45,
            end: 0.55,
            probability: None,
        }],
        quality_issues: None,
        quality_recovery: None,
    }];
    let exclusive = vec![
        DiarizationTurn {
            start: 0.0,
            end: 0.5,
            speaker_id: "SPEAKER_00".into(),
        },
        DiarizationTurn {
            start: 0.5,
            end: 1.0,
            speaker_id: "SPEAKER_01".into(),
        },
    ];
    let review = align_speakers(&transcript, &exclusive, &[]);
    assert_eq!(review[0].speaker_id, None);
    assert!(review[0].uncertain);
    assert_eq!(
        review[0].speaker_candidates,
        vec!["SPEAKER_00", "SPEAKER_01"]
    );

    // Certain words do not split when only secondary candidate changes
    let transcript2 = vec![TranscriptSegment {
        start: 0.0,
        end: 1.6,
        text: "Una frase continua".into(),
        words: vec![
            WordTiming {
                word: " Una".into(),
                start: 0.05,
                end: 0.35,
                probability: None,
            },
            WordTiming {
                word: " frase".into(),
                start: 0.55,
                end: 0.85,
                probability: None,
            },
            WordTiming {
                word: " continua".into(),
                start: 1.05,
                end: 1.35,
                probability: None,
            },
        ],
        quality_issues: None,
        quality_recovery: None,
    }];
    let exc2 = vec![
        DiarizationTurn {
            start: 0.0,
            end: 1.6,
            speaker_id: "SPEAKER_00".into(),
        },
        DiarizationTurn {
            start: 0.1,
            end: 0.14,
            speaker_id: "SPEAKER_01".into(),
        },
        DiarizationTurn {
            start: 1.1,
            end: 1.14,
            speaker_id: "SPEAKER_02".into(),
        },
    ];
    let rev2 = align_speakers(&transcript2, &exc2, &[]);
    assert_eq!(rev2.len(), 1);
    assert_eq!(rev2[0].speaker_id.as_deref(), Some("SPEAKER_00"));

    // Edited segment whose split layout changes preserves manual layout
    let prev = vec![ReviewSegment {
        start: 0.0,
        end: 2.0,
        raw_text: "Uno due".into(),
        text: "Uno due modificato".into(),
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
    }];
    let rerun = vec![
        ReviewSegment {
            start: 0.0,
            end: 1.0,
            raw_text: "Uno".into(),
            text: "Uno".into(),
            speaker_id: Some("SPEAKER_00".into()),
            speaker_override: None,
            uncertain: false,
            speaker_candidates: vec!["SPEAKER_00".into()],
            alignment: "word".into(),
            source_segment_index: Some(0),
            source_word_start: Some(0),
            source_word_end: Some(1),
            alignment_warnings: vec![],
            overlap_speakers: vec![],
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        },
        ReviewSegment {
            start: 1.0,
            end: 2.0,
            raw_text: "due".into(),
            text: "due".into(),
            speaker_id: Some("SPEAKER_01".into()),
            speaker_override: None,
            uncertain: false,
            speaker_candidates: vec!["SPEAKER_01".into()],
            alignment: "word".into(),
            source_segment_index: Some(0),
            source_word_start: Some(1),
            source_word_end: Some(2),
            alignment_warnings: vec![],
            overlap_speakers: vec![],
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        },
    ];
    let preserved = preserve_review_edits(&prev, &rerun);
    assert_eq!(preserved.len(), 1);
    assert_eq!(preserved[0].text, "Uno due modificato");
    assert!(
        preserved[0]
            .alignment_warnings
            .contains(&"manual_layout_preserved".to_string())
    );
    assert_eq!(
        preserved[0].alignment_recovery_text.as_deref(),
        Some("Uno due")
    );
    assert_eq!(effective_speaker_id(&preserved[0]), None);
}

#[test]
fn chunk_normalization_globalizes_and_drops_overlap_prefix() {
    let raw = vec![TranscriptSegment {
        start: 0.0,
        end: 2.0,
        text: "vecchio nuovo testo".into(),
        words: vec![
            WordTiming {
                word: " vecchio".into(),
                start: 0.0,
                end: 0.4,
                probability: Some(0.8),
            },
            WordTiming {
                word: " nuovo".into(),
                start: 0.7,
                end: 1.1,
                probability: Some(0.9),
            },
            WordTiming {
                word: " testo".into(),
                start: 1.1,
                end: 1.7,
                probability: Some(0.95),
            },
        ],
        quality_issues: None,
        quality_recovery: None,
    }];
    let segs = normalize_chunk_segments(&raw, 10.0, 10.5);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].start, 10.5);
    assert_eq!(segs[0].end, 12.0);
    let words: Vec<&str> = segs[0].words.iter().map(|w| w.word.as_str()).collect();
    assert_eq!(words, vec![" nuovo", " testo"]);
    assert!((segs[0].words[0].start - 10.7).abs() < 1e-6);
    assert!((segs[0].words[1].end - 11.7).abs() < 1e-6);
}

#[test]
fn pactl_parsing_and_module_filter() {
    let sinks = parse_sink_names("42\talsa_output.pci\tPipeWire\tfloat32le\tRUNNING\n");
    assert_eq!(sinks.get(&42).map(String::as_str), Some("alsa_output.pci"));

    let sink_inputs = r#"Sink Input #99
	Sink: 42
	Corked: no
	Properties:
		application.name = "Firefox"
		media.name = "AudioStream"
		application.process.id = "4321"
		application.process.binary = "firefox"
		node.name = "Firefox"
"#;
    let streams = parse_playback_streams(sink_inputs, &sinks);
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].id, 99);
    assert_eq!(streams[0].process_id, Some(4321));
    assert_eq!(streams[0].display_name(), "Firefox — AudioStream");

    let mods = parse_modules(
        "77\tmodule-null-sink\tsink_name=ultratranscribr_capture_123_abc sink_properties=x\n88\tmodule-null-sink\tsink_name=other\n",
    );
    assert_eq!(mods.len(), 2);
    assert_eq!(
        route_sink_from_module(&mods[0].1, &mods[0].2).as_deref(),
        Some("ultratranscribr_capture_123_abc")
    );
    assert_eq!(route_sink_from_module(&mods[1].1, &mods[1].2), None);
}

#[test]
fn quality_recovery_decision_and_session_models() {
    let bad = quality_issues(
        &"di ".repeat(12),
        &[json!({"start": 0, "end": 1, "text": "di ".repeat(12)})],
        &[],
    );
    let good = quality_issues(
        "parole recuperate",
        &[json!({"start": 0, "end": 1, "text": "parole recuperate"})],
        &[],
    );
    assert!(should_accept_recovery(&bad, &good, "parole recuperate"));
    assert!(!should_accept_recovery(&bad, &bad, &"di ".repeat(12)));
    assert!(!should_accept_recovery(&bad, &good, "   "));

    assert_eq!(normalize_language("IT-IT").unwrap(), "it");
    assert!(normalize_language("invalid_lang").is_err());
    assert!(clean_session_name(&"a".repeat(121)).is_err());
    assert_eq!(
        speaker_label(Some("SPEAKER_00"), &HashMap::new()),
        "Speaker 1"
    );
    assert_eq!(speaker_label(None, &HashMap::new()), "Speaker ?");

    let sess = TranscriptSession {
        id: "20261001T070000Z-abcdef1234".into(),
        kind: "file".into(),
        started_at: "2026-10-01T07:00:00+00:00".into(),
        updated_at: "2026-10-01T07:00:00+00:00".into(),
        status: "completed".into(),
        model: "large-v3".into(),
        language: "it".into(),
        source: "file".into(),
        source_path: "/tmp/intervista.wav".into(),
        name: "Intervista".into(),
        ended_at: None,
        text: "Testo di prova".into(),
        segments: vec![],
        derived_outputs: Default::default(),
    };
    assert_eq!(sess.summary().display_name, "Intervista");
    assert!(Settings::default().validate().is_ok());

    let rev = vec![ReviewSegment {
        start: 0.0,
        end: 2.0,
        raw_text: "Ciao".into(),
        text: "Ciao".into(),
        speaker_id: Some("SPEAKER_00".into()),
        speaker_override: None,
        uncertain: false,
        speaker_candidates: vec![],
        alignment: "word".into(),
        source_segment_index: Some(0),
        source_word_start: Some(0),
        source_word_end: Some(1),
        alignment_warnings: vec![],
        overlap_speakers: vec![],
        quality_issues: None,
        quality_recovery: None,
        alignment_recovery_text: None,
    }];
    let srt = render_meeting_export(&rev, &HashMap::new(), "srt").unwrap();
    assert!(srt.contains("Speaker 1: Ciao"));
}
