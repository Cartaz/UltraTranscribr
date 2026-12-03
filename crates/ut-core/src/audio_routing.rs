//! Identity and replacement scoring of application playback streams.

use serde::{Deserialize, Serialize};

pub const ROUTE_PREFIX: &str = "ultratranscribr_capture_";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackStream {
    pub id: u32,
    pub sink_index: i64,
    pub sink_name: String,
    pub application_name: String,
    pub media_name: String,
    pub process_id: Option<u32>,
    pub process_binary: String,
    pub node_name: String,
    #[serde(default)]
    pub corked: bool,
}

impl PlaybackStream {
    pub fn display_name(&self) -> String {
        let app = if !self.application_name.is_empty() {
            self.application_name.clone()
        } else if !self.process_binary.is_empty() {
            self.process_binary.clone()
        } else if !self.node_name.is_empty() {
            self.node_name.clone()
        } else {
            format!("Stream #{}", self.id)
        };
        if !self.media_name.is_empty() && !self.media_name.eq_ignore_ascii_case(&app) {
            format!("{app} — {}", self.media_name)
        } else {
            app
        }
    }

    pub fn state(&self) -> &'static str {
        if self.corked { "paused" } else { "playing" }
    }
}

/// Exact replacement heuristic from §5.7 / `StreamRouteLease._replacement_score`:
/// PID +8, binary +4, app +4, media +3, node +1; threshold >= 7; reject ties as ambiguous.
pub fn replacement_score(target: &PlaybackStream, candidate: &PlaybackStream) -> u32 {
    let mut score = 0u32;
    if target.process_id.is_some() && candidate.process_id == target.process_id {
        score += 8;
    }
    if !target.process_binary.is_empty()
        && candidate.process_binary.to_lowercase() == target.process_binary.to_lowercase()
    {
        score += 4;
    }
    if !target.application_name.is_empty()
        && candidate.application_name.to_lowercase() == target.application_name.to_lowercase()
    {
        score += 4;
    }
    if !target.media_name.is_empty()
        && candidate.media_name.to_lowercase() == target.media_name.to_lowercase()
    {
        score += 3;
    }
    if !target.node_name.is_empty()
        && candidate.node_name.to_lowercase() == target.node_name.to_lowercase()
    {
        score += 1;
    }
    score
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacementOutcome {
    Matched(PlaybackStream),
    Ambiguous,
    None,
}

pub fn find_replacement_stream(
    selected: &PlaybackStream,
    isolated_sink_name: &str,
    streams: &[PlaybackStream],
) -> ReplacementOutcome {
    let mut best_score = 0u32;
    let mut best: Vec<&PlaybackStream> = Vec::new();
    for stream in streams {
        if stream.sink_name == isolated_sink_name {
            continue;
        }
        let score = replacement_score(selected, stream);
        if score < 7 {
            continue;
        }
        if score > best_score {
            best_score = score;
            best.clear();
            best.push(stream);
        } else if score == best_score {
            best.push(stream);
        }
    }
    match best.len() {
        0 => ReplacementOutcome::None,
        1 => ReplacementOutcome::Matched(best[0].clone()),
        _ => ReplacementOutcome::Ambiguous,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_scoring_and_tie_rejection() {
        let base = PlaybackStream {
            id: 1,
            sink_index: 0,
            sink_name: "default".into(),
            application_name: "Firefox".into(),
            media_name: "Video".into(),
            process_id: Some(1234),
            process_binary: "firefox".into(),
            node_name: "Firefox".into(),
            corked: false,
        };
        let same_pid = PlaybackStream {
            id: 2,
            media_name: "Other".into(),
            ..base.clone()
        };
        let diff_pid = PlaybackStream {
            id: 3,
            process_id: Some(9999),
            ..base.clone()
        };
        assert_eq!(replacement_score(&base, &same_pid), 8 + 4 + 4 + 1);
        assert_eq!(replacement_score(&base, &diff_pid), 4 + 4 + 3 + 1);
        assert_eq!(
            find_replacement_stream(&base, "iso", &[same_pid.clone(), diff_pid.clone()]),
            ReplacementOutcome::Matched(same_pid)
        );
        // Tie between two identical non-PID candidates -> Ambiguous
        let tie_b = PlaybackStream {
            id: 4,
            ..diff_pid.clone()
        };
        assert_eq!(
            find_replacement_stream(&base, "iso", &[diff_pid, tie_b]),
            ReplacementOutcome::Ambiguous
        );
    }
}
