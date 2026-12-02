//! Incremental interval lookup on the original audio timeline, including overlap,
//! matching `core/review_timeline.py`.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Default)]
pub struct ReviewTimeline {
    events: Vec<(f64, i8, usize)>,
    cursor: usize,
    active: BTreeSet<usize>,
}

impl ReviewTimeline {
    pub fn from_intervals(intervals: impl IntoIterator<Item = (f64, f64)>) -> Self {
        let mut events = Vec::new();
        for (index, (start, end)) in intervals.into_iter().enumerate() {
            if start.is_finite() && end.is_finite() && end > start {
                events.push((start, 1i8, index));
                events.push((end, -1i8, index));
            }
        }
        events.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        Self {
            events,
            cursor: 0,
            active: BTreeSet::new(),
        }
    }

    pub fn at(&mut self, seconds: f64) -> Vec<usize> {
        if !seconds.is_finite() {
            return Vec::new();
        }
        let end = self.events.partition_point(|ev| ev.0 <= seconds);
        if end < self.cursor {
            self.cursor = 0;
            self.active.clear();
        }
        while self.cursor < end {
            let (_, kind, index) = self.events[self.cursor];
            if kind == 1 {
                self.active.insert(index);
            } else {
                self.active.remove(&index);
            }
            self.cursor += 1;
        }
        self.active.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_and_backward_seek_with_overlap() {
        let mut tl = ReviewTimeline::from_intervals([(0.0, 2.0), (1.5, 3.0), (4.0, 5.0)]);
        assert_eq!(tl.at(0.5), vec![0]);
        assert_eq!(tl.at(1.7), vec![0, 1]);
        assert_eq!(tl.at(2.5), vec![1]);
        assert_eq!(tl.at(3.5), Vec::<usize>::new());
        assert_eq!(tl.at(1.6), vec![0, 1]);
        assert_eq!(tl.at(f64::NAN), Vec::<usize>::new());
    }
}
