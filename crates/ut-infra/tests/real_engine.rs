//! End-to-end run on the real CrispASR server and Intel GPU, by hand after `install.sh`:
//!
//! ```text
//! ULTRATRANSCRIBR_E2E_ROOT=<install dir> ULTRATRANSCRIBR_E2E_CACHE=<cache with the models> \
//! ULTRATRANSCRIBR_E2E_AUDIO=<speech in Italian> \
//!     cargo test -p ut-infra --test real_engine -- --ignored --nocapture
//! ```
//!
//! Settings, history and meetings live in a temporary directory.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ut_core::constants::AsrModel;
use ut_infra::controller::{AppController, FileRequest, MeetingBatchEntry};
use ut_infra::paths::AppPaths;

fn env_path(name: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{name} non impostata"))
}

async fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < limit, "{what}: tempo scaduto");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let took = started.elapsed();
    println!("{what}: {:.1} s", took.as_secs_f64());
    took
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the installed CrispASR, the models and an Intel GPU"]
async fn nano_is_swapped_for_the_full_model_and_back() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ut_infra=info".into()),
        )
        .try_init();
    let (root, cache, audio) = (
        env_path("ULTRATRANSCRIBR_E2E_ROOT"),
        env_path("ULTRATRANSCRIBR_E2E_CACHE"),
        env_path("ULTRATRANSCRIBR_E2E_AUDIO"),
    );
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(dir.path().join("config"), dir.path().join("data"), cache);
    let ctrl = AppController::new(paths, root);
    tokio::spawn(Arc::clone(&ctrl).keep_nano_ready());
    let loaded = |model| {
        let ctrl = Arc::clone(&ctrl);
        move || ctrl.asr.is_running() && ctrl.loaded_asr_model() == Some(model)
    };

    wait_for(
        "Nano all'avvio",
        Duration::from_secs(120),
        loaded(AsrModel::Nano),
    )
    .await;

    ctrl.start_file_batch(FileRequest {
        paths: vec![audio.clone()],
        language: "it".to_string(),
        song_mode: false,
        isolate_vocals: false,
    })
    .unwrap();
    wait_for(
        "2B per il File",
        Duration::from_secs(120),
        loaded(AsrModel::Full),
    )
    .await;
    wait_for("File trascritto", Duration::from_secs(600), || {
        !ctrl.is_file_busy()
    })
    .await;
    let file = ctrl.file_snapshot();
    let job = file.jobs.last().unwrap();
    assert_eq!(job.status, "completed", "{}", job.error);
    assert_eq!(job.model, AsrModel::Full.id());
    let words = file.text.split_whitespace().count();
    println!(
        "File: {words} parole: {}…",
        file.text.chars().take(160).collect::<String>()
    );
    assert!(words > 50);

    wait_for(
        "ritorno a Nano",
        Duration::from_secs(120),
        loaded(AsrModel::Nano),
    )
    .await;

    ctrl.enqueue_meetings(vec![MeetingBatchEntry {
        path: audio,
        language: "it".to_string(),
        num_speakers: 0,
    }])
    .unwrap();
    wait_for("riunione completata", Duration::from_secs(900), || {
        !ctrl.is_batch_busy()
    })
    .await;
    let job = ctrl.meeting_batch_snapshot().pop().unwrap();
    assert_eq!(job.status, "completed", "{}", job.error);
    let meeting = ctrl
        .get_meeting(job.session_id.as_deref().unwrap())
        .unwrap();
    let pipeline = meeting.metadata.processing_pipeline.as_ref().unwrap();
    assert_eq!(pipeline["id"], "cohere_meeting");
    println!(
        "Provenienza ASR: {}",
        pipeline["provenance"]["source_audit"]["asr"]
    );
    let segments = &meeting.session.segments;
    assert!(!segments.is_empty());
    assert!(
        segments.iter().any(|s| !s.words.is_empty()),
        "word timestamps"
    );
    let speakers: std::collections::BTreeSet<_> = meeting
        .metadata
        .review_segments
        .iter()
        .filter_map(|r| r.speaker_id.clone())
        .collect();
    println!(
        "Riunione: {} segmenti, {} interventi, interlocutori {:?}",
        segments.len(),
        meeting.metadata.review_segments.len(),
        speakers
    );
    assert!(!speakers.is_empty());

    wait_for(
        "ritorno a Nano dopo la riunione",
        Duration::from_secs(120),
        loaded(AsrModel::Nano),
    )
    .await;
    ctrl.shutdown();
}
