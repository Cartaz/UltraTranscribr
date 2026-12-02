//! Pure PulseAudio/PipeWire stream parsing and replacement-scoring heuristics
//! matching `core/audio_routing.py`.

use std::collections::HashMap;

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

pub fn parse_sink_names(output: &str) -> HashMap<i64, String> {
    let mut sinks = HashMap::new();
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        let Some(id_str) = fields.next() else {
            continue;
        };
        let Some(name) = fields.next() else {
            continue;
        };
        if let Ok(id) = id_str.parse::<i64>() {
            sinks.insert(id, name.to_string());
        }
    }
    sinks
}

fn unquote_property(value: &str) -> String {
    let v = value.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v[1..v.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        v.to_string()
    }
}

pub fn parse_playback_streams(
    output: &str,
    sink_names: &HashMap<i64, String>,
) -> Vec<PlaybackStream> {
    let mut records = Vec::new();
    let mut current_id: Option<u32> = None;
    let mut sink_index: i64 = -1;
    let mut corked = false;
    let mut properties: HashMap<String, String> = HashMap::new();
    let mut in_properties = false;

    let flush = |records: &mut Vec<PlaybackStream>,
                 current_id: &mut Option<u32>,
                 sink_index: &mut i64,
                 corked: &mut bool,
                 properties: &mut HashMap<String, String>,
                 in_properties: &mut bool| {
        if let Some(id) = current_id.take() {
            let pid = properties
                .get("application.process.id")
                .and_then(|s| s.trim().parse::<u32>().ok());
            let sink_name = sink_names.get(sink_index).cloned().unwrap_or_else(|| {
                if *sink_index >= 0 {
                    sink_index.to_string()
                } else {
                    String::new()
                }
            });
            records.push(PlaybackStream {
                id,
                sink_index: *sink_index,
                sink_name,
                application_name: properties.remove("application.name").unwrap_or_default(),
                media_name: properties.remove("media.name").unwrap_or_default(),
                process_id: pid,
                process_binary: properties
                    .remove("application.process.binary")
                    .unwrap_or_default(),
                node_name: properties.remove("node.name").unwrap_or_default(),
                corked: *corked,
            });
        }
        *sink_index = -1;
        *corked = false;
        properties.clear();
        *in_properties = false;
    };

    for raw_line in output.lines() {
        let line = raw_line.trim_end();
        let stripped = line.trim();
        if let Some(rest) = stripped.strip_prefix("Sink Input #") {
            flush(
                &mut records,
                &mut current_id,
                &mut sink_index,
                &mut corked,
                &mut properties,
                &mut in_properties,
            );
            current_id = rest.trim().parse::<u32>().ok();
            continue;
        }
        if current_id.is_none() {
            continue;
        }
        if stripped == "Properties:" {
            in_properties = true;
            continue;
        }
        if !in_properties {
            if let Some(rest) = stripped.strip_prefix("Sink:") {
                sink_index = rest.trim().parse::<i64>().unwrap_or(-1);
            } else if let Some(rest) = stripped.strip_prefix("Corked:") {
                corked = rest.trim().eq_ignore_ascii_case("yes");
            }
            continue;
        }
        if let Some((k, v)) = stripped.split_once('=') {
            let key = k.trim();
            if !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            {
                properties.insert(key.to_string(), unquote_property(v));
            }
        }
    }

    flush(
        &mut records,
        &mut current_id,
        &mut sink_index,
        &mut corked,
        &mut properties,
        &mut in_properties,
    );
    records.sort_by_key(|s| s.id);
    records
}

pub fn parse_modules(output: &str) -> Vec<(u32, String, String)> {
    let mut modules = Vec::new();
    for line in output.lines() {
        let parts: Vec<&str> = if line.contains('\t') {
            line.split('\t').collect()
        } else {
            line.splitn(3, char::is_whitespace).collect()
        };
        if parts.len() < 2 {
            continue;
        }
        if let Ok(id) = parts[0].trim().parse::<u32>() {
            let name = parts[1].trim().to_string();
            let args = parts.get(2).map(|s| s.trim()).unwrap_or("").to_string();
            modules.push((id, name, args));
        }
    }
    modules
}

pub fn route_sink_from_module(name: &str, args: &str) -> Option<String> {
    if name != "module-null-sink" {
        return None;
    }
    for token in args.split_whitespace() {
        if let Some(sink_name) = token.strip_prefix("sink_name=")
            && sink_name.starts_with(ROUTE_PREFIX)
        {
            return Some(sink_name.to_string());
        }
    }
    None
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
