//! Stable-prefix commit logic for streaming Whisper dictation hypotheses
//! matching `core/dictation_stability.py`.

use crate::text_dedup::deduplicate_text;

fn tokens(text: &str) -> Vec<String> {
    deduplicate_text(text, false)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn common_prefix_length(left: &[String], right: &[String]) -> usize {
    left.iter()
        .zip(right.iter())
        .take_while(|(a, b)| a == b)
        .count()
}

fn comparable(word: &str) -> String {
    word.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

fn overlap_length(committed: &[String], candidate: &[String], strict: bool) -> usize {
    if committed.is_empty() || candidate.is_empty() {
        return 0;
    }
    let left: Vec<String> = committed.iter().map(|w| comparable(w)).collect();
    let right: Vec<String> = candidate.iter().map(|w| comparable(w)).collect();
    let slack = 3usize.max(left.len() / 5);
    let limit = right.len().min(left.len() + slack);

    let mut distances: Vec<usize> = (0..=limit).collect();
    for (i, word) in left.iter().enumerate() {
        let mut previous = distances[0];
        distances[0] = i + 1;
        for k in 1..=limit {
            let saved = distances[k];
            let sub_cost = usize::from(*word != right[k - 1]);
            distances[k] = (distances[k] + 1)
                .min(distances[k - 1] + 1)
                .min(previous + sub_cost);
            previous = saved;
        }
    }

    let mut best = 0usize;
    let mut best_key = (distances[0], left.len(), isize::MAX);
    for (k, &dist) in distances.iter().enumerate().take(limit + 1) {
        let key = (dist, k.abs_diff(left.len()), -(k as isize));
        if key < best_key {
            best = k;
            best_key = key;
        }
    }

    if strict {
        let unavoidable = left.len().saturating_sub(limit);
        if distances[best].saturating_sub(unavoidable)
            > (left.len().saturating_sub(unavoidable)) / 2
        {
            return 0;
        }
    }
    best
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StablePrefixUpdate {
    pub committed_delta: String,
    pub committed_text: String,
    pub pending_text: String,
    pub hypothesis: String,
}

#[derive(Debug, Default, Clone)]
pub struct StablePrefixCommitter {
    committed: Vec<String>,
    previous_pending: Vec<String>,
    current_pending: Vec<String>,
    segment_start: usize,
}

impl StablePrefixCommitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn committed_text(&self) -> String {
        self.committed.join(" ")
    }

    pub fn context_text(&self) -> String {
        self.committed[..self.segment_start].join(" ")
    }

    pub fn segment_is_empty(&self) -> bool {
        self.committed.len() == self.segment_start && self.current_pending.is_empty()
    }

    pub fn pending_text(&self) -> String {
        self.current_pending.join(" ")
    }

    pub fn update(&mut self, hypothesis: &str) -> StablePrefixUpdate {
        let candidate = tokens(hypothesis);
        let overlap = overlap_length(&self.committed[self.segment_start..], &candidate, true);
        let pending = &candidate[overlap..];
        let stable_count = common_prefix_length(&self.previous_pending, pending);
        let delta_words = pending[..stable_count].to_vec();
        if !delta_words.is_empty() {
            self.committed.extend(delta_words.iter().cloned());
        }
        let remaining = pending[stable_count..].to_vec();
        self.previous_pending = remaining.clone();
        self.current_pending = remaining;
        StablePrefixUpdate {
            committed_delta: delta_words.join(" "),
            committed_text: self.committed_text(),
            pending_text: self.pending_text(),
            hypothesis: candidate.join(" "),
        }
    }

    pub fn close_segment(&mut self, head_hypothesis: &str) -> StablePrefixUpdate {
        let head = tokens(head_hypothesis);
        let segment = &self.committed[self.segment_start..];
        let covered = overlap_length(&head, segment, false);
        let carried = segment.len().saturating_sub(covered);
        let mut delta_words: Vec<String> = Vec::new();
        if carried == 0 {
            let skip = overlap_length(segment, &head, false);
            delta_words = head[skip..].to_vec();
            self.committed.extend(delta_words.iter().cloned());
        }
        self.segment_start = self.committed.len().saturating_sub(carried);
        self.previous_pending.clear();
        self.current_pending.clear();
        StablePrefixUpdate {
            committed_delta: delta_words.join(" "),
            committed_text: self.committed_text(),
            pending_text: String::new(),
            hypothesis: head.join(" "),
        }
    }

    pub fn finalize(&mut self) -> StablePrefixUpdate {
        let delta_words = std::mem::take(&mut self.current_pending);
        if !delta_words.is_empty() {
            self.committed.extend(delta_words.iter().cloned());
        }
        self.previous_pending.clear();
        let committed_text = self.committed_text();
        StablePrefixUpdate {
            committed_delta: delta_words.join(" "),
            committed_text: committed_text.clone(),
            pending_text: String::new(),
            hypothesis: committed_text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_repeated_prefix_and_handles_rolling_overlap() {
        let mut c = StablePrefixCommitter::new();
        assert_eq!(
            c.update("Domani mattina devo andare al").committed_delta,
            ""
        );
        let second = c.update("Domani mattina devo andare al supermercato");
        assert_eq!(second.committed_delta, "Domani mattina devo andare al");
        assert_eq!(second.pending_text, "supermercato");
    }

    #[test]
    fn rewritten_committed_word_does_not_repeat_sentence() {
        let mut c = StablePrefixCommitter::new();
        c.update("oggi parliamo di analisi perché serve");
        c.update("oggi parliamo di analisi perché serve");
        c.update("oggi parliamo di analisi perchè serve molto");
        let final_upd = c.update("oggi parliamo di analisi perchè serve molto tempo");
        assert_eq!(final_upd.committed_delta, "molto");
        assert_eq!(
            c.committed_text(),
            "oggi parliamo di analisi perché serve molto"
        );
    }

    #[test]
    fn words_committed_after_cut_are_not_typed_again() {
        let mut c = StablePrefixCommitter::new();
        c.update("a b c d e");
        c.update("a b c d e");
        let closed = c.close_segment("a b c");
        assert_eq!(closed.committed_delta, "");
        c.update("d e f g");
        let upd = c.update("d e f g h");
        assert_eq!(upd.committed_delta, "f g");
        assert_eq!(c.finalize().committed_text, "a b c d e f g h");
    }

    #[test]
    fn unrelated_hypothesis_keeps_all_words() {
        let mut c = StablePrefixCommitter::new();
        c.update("ciao a tutti");
        c.update("ciao a tutti");
        let upd = c.update("oggi parliamo di mercati");
        assert_eq!(upd.pending_text, "oggi parliamo di mercati");
    }
}
