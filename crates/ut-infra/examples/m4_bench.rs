//! Release-mode M4 core benchmark mirroring the M0 Python baseline workloads 1:1.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::json;
use ut_core::audio_math::StreamingLinearResampler;
use ut_core::meeting_alignment::{DiarizationTurn, align_speakers};
use ut_core::text_dedup::{deduplicate_text, remove_chunk_overlap};
use ut_core::transcript_export::TranscriptSegment;
use ut_core::word_timing::WordTiming;
use ut_infra::history_store::TranscriptHistoryStore;
use ut_infra::meeting_store::MeetingStore;

fn main() {
    let data_root = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("pass isolated data dir as arg 1"),
    );
    let transcripts_dir = data_root.join("transcripts");
    let meetings_dir = data_root.join("meetings");
    let recordings_dir = data_root.join("recordings");

    let history = Arc::new(TranscriptHistoryStore::new(transcripts_dir));
    let meetings = MeetingStore::new(Arc::clone(&history), meetings_dir, recordings_dir);

    // 1. history_list_25_files
    let t0 = Instant::now();
    let sessions = history.list_recent(200);
    let history_list_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2. meeting_list_12_files
    let t0 = Instant::now();
    let mlist = meetings.list_recent(200);
    let meeting_list_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 3. history_search_10x
    let queries = [
        "file", "meeting", "it", "en", "prova", "audio", "live", "system", "large", "2026",
    ];
    let t0 = Instant::now();
    let mut search_hits = 0usize;
    for q in queries {
        search_hits += history.search(q, 100).len();
    }
    let history_search_10x_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 4. align_2000_words_10x (200 segments * 10 words = 2000 words, 10x)
    let mut segs = Vec::with_capacity(200);
    let mut turns = Vec::with_capacity(200);
    for i in 0..200 {
        let base = i as f64 * 3.0;
        let words: Vec<WordTiming> = (0..10)
            .map(|w| WordTiming {
                word: format!(" parola{w}"),
                start: base + w as f64 * 0.25,
                end: base + (w + 1) as f64 * 0.25,
                probability: Some(0.95),
            })
            .collect();
        let text = words
            .iter()
            .map(|w| w.word.as_str())
            .collect::<String>()
            .trim()
            .to_string();
        segs.push(TranscriptSegment {
            start: base,
            end: base + 2.5,
            text,
            words,
            quality_issues: None,
            quality_recovery: None,
        });
        turns.push(DiarizationTurn {
            start: base,
            end: base + 2.8,
            speaker_id: format!("SPEAKER_{:02}", i % 3),
        });
    }
    let t0 = Instant::now();
    let mut aligned_len = 0usize;
    for _ in 0..10 {
        let res = align_speakers(&segs, &turns, &turns);
        aligned_len = res.len();
    }
    let align_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 5. text_dedup_500_chunks
    let t0 = Instant::now();
    let mut prev = String::new();
    for i in 0..500 {
        let chunk = format!(
            "questo e un testo di prova numero {} con ripetizioni ripetizioni ripetizioni e sovrapposizione finale",
            i
        );
        let d = deduplicate_text(&chunk, false);
        let fresh = remove_chunk_overlap(&prev, &d, 40);
        prev = fresh;
    }
    let dedup_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 6. resample_10s_48k_to_16k (480,000 f32 samples)
    let input: Vec<f32> = (0..480_000)
        .map(|i| ((i as f32) * 0.01).sin() * 0.5)
        .collect();
    let mut resampler = StreamingLinearResampler::new(48_000, 16_000).unwrap();
    let t0 = Instant::now();
    let out = resampler.process(&input, true);
    let resample_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let report = json!({
        "history_list_25_files": (history_list_ms * 100.0).round() / 100.0,
        "meeting_list_12_files": (meeting_list_ms * 100.0).round() / 100.0,
        "history_search_10x": (history_search_10x_ms * 100.0).round() / 100.0,
        "align_2000_words_10x": (align_ms * 100.0).round() / 100.0,
        "text_dedup_500_chunks": (dedup_ms * 100.0).round() / 100.0,
        "resample_10s_48k_to_16k": (resample_ms * 100.0).round() / 100.0,
        "sessions_count": sessions.len(),
        "meetings_count": mlist.len(),
        "aligned_segments": aligned_len,
        "search_hits": search_hits,
        "resampled_samples": out.len(),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
