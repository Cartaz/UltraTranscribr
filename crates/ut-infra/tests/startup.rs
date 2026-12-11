//! What the controller knows right after it is built, before any page asks for it.

use std::path::Path;
use std::time::{Duration, Instant};

use ut_infra::controller::AppController;
use ut_infra::paths::AppPaths;

#[tokio::test]
async fn a_missing_full_model_is_reported_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(
        dir.path().join("config"),
        dir.path().join("data"),
        dir.path().join("cache"),
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let ctrl = AppController::new(paths, root);
    let started = Instant::now();
    while !ctrl.meeting_models_status().transcription_model_missing {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "2B mancante non segnalato"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
