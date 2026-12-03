//! Passive end-to-end latency metrics tracker matching `core/dictation_metrics.py`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DictationMetricSample {
    pub activation_to_listening_ms: Option<f64>,
    pub activation_to_first_commit_ms: Option<f64>,
    pub activation_to_first_insert_ms: Option<f64>,
    pub finalization_ms: Option<f64>,
    pub max_queue_wait_ms: f64,
}

#[derive(Debug, Default)]
pub struct DictationMetricsTracker {
    activation_at: Option<f64>,
    listening_at: Option<f64>,
    first_commit_at: Option<f64>,
    first_insert_at: Option<f64>,
    finalizing_at: Option<f64>,
    max_queue_wait_ms: f64,
}

impl DictationMetricsTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_activated(&mut self, now_s: f64) {
        self.activation_at = Some(now_s);
        self.listening_at = None;
        self.first_commit_at = None;
        self.first_insert_at = None;
        self.finalizing_at = None;
        self.max_queue_wait_ms = 0.0;
    }

    pub fn on_session_status(&mut self, status: &str, now_s: f64) -> Option<DictationMetricSample> {
        match status {
            "listening" => {
                if self.listening_at.is_none() {
                    self.listening_at = Some(now_s);
                }
                None
            }
            "finalizing" => {
                if self.finalizing_at.is_none() {
                    self.finalizing_at = Some(now_s);
                }
                None
            }
            "idle" | "error" | "closed" => {
                let base = self.activation_at.take()?;
                let sample = DictationMetricSample {
                    activation_to_listening_ms: delta_ms(Some(base), self.listening_at.take()),
                    activation_to_first_commit_ms: delta_ms(
                        Some(base),
                        self.first_commit_at.take(),
                    ),
                    activation_to_first_insert_ms: delta_ms(
                        Some(base),
                        self.first_insert_at.take(),
                    ),
                    finalization_ms: delta_ms(self.finalizing_at.take(), Some(now_s)),
                    max_queue_wait_ms: self.max_queue_wait_ms,
                };
                self.max_queue_wait_ms = 0.0;
                Some(sample)
            }
            _ => None,
        }
    }

    pub fn on_text_committed(&mut self, text: &str, now_s: f64) {
        if self.first_commit_at.is_none() && !text.trim().is_empty() {
            self.first_commit_at = Some(now_s);
        }
    }

    pub fn on_text_inserted(&mut self, text: &str, now_s: f64) {
        if self.first_insert_at.is_none() && !text.trim().is_empty() {
            self.first_insert_at = Some(now_s);
        }
    }

    pub fn on_queue_wait_ms(&mut self, wait_ms: f64) {
        if wait_ms.is_finite() {
            self.max_queue_wait_ms = self.max_queue_wait_ms.max(wait_ms);
        }
    }
}

fn delta_ms(start: Option<f64>, end: Option<f64>) -> Option<f64> {
    let (s, e) = (start?, end?);
    Some(((e - s) * 1000.0).max(0.0))
}
