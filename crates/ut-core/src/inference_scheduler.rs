//! Priority scheduler with bounded starvation (30 s aging) for shared transcription server capacity,
//! matching `core/inference_scheduler.py`.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum InferencePriority {
    Interactive = 0,
    Live = 1,
    Batch = 2,
}

impl InferencePriority {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "interactive" | "dictation" => Ok(Self::Interactive),
            "live" => Ok(Self::Live),
            "batch" | "file" => Ok(Self::Batch),
            _ => Err(format!("priorità inferenza non valida: {raw}")),
        }
    }
}

struct Waiter {
    sequence: u64,
    priority: InferencePriority,
    queued_at_s: f64,
}

struct Inner<T> {
    available: VecDeque<T>,
    waiters: Vec<Waiter>,
    sequence: u64,
    closed: bool,
}

/// Allocates finite inference resources with priority, FIFO tie-break, and aging.
pub struct InferenceScheduler<T> {
    inner: Mutex<Inner<T>>,
    cvar: Condvar,
    aging_seconds: f64,
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
}

impl<T> InferenceScheduler<T> {
    pub fn new(resources: Vec<T>, aging_seconds: f64) -> Result<Self, String> {
        let origin = Instant::now();
        Self::with_clock(
            resources,
            aging_seconds,
            Arc::new(move || origin.elapsed().as_secs_f64()),
        )
    }

    pub fn with_clock(
        resources: Vec<T>,
        aging_seconds: f64,
        clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    ) -> Result<Self, String> {
        if resources.is_empty() {
            return Err("lo scheduler richiede almeno una risorsa".to_string());
        }
        if !aging_seconds.is_finite() || aging_seconds <= 0.0 {
            return Err("aging_seconds deve essere > 0".to_string());
        }
        Ok(Self {
            inner: Mutex::new(Inner {
                available: VecDeque::from(resources),
                waiters: Vec::new(),
                sequence: 0,
                closed: false,
            }),
            cvar: Condvar::new(),
            aging_seconds,
            clock,
        })
    }

    /// Blocks until a resource is granted; `cancelled` is polled while queued.
    pub fn acquire(
        &self,
        priority: InferencePriority,
        cancelled: impl Fn() -> bool,
    ) -> Result<(T, f64), String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "scheduler inferenza chiuso".to_string())?;
        if guard.closed {
            return Err("scheduler inferenza chiuso".to_string());
        }
        let seq = guard.sequence;
        guard.sequence += 1;
        let queued_at_s = (self.clock)();
        guard.waiters.push(Waiter {
            sequence: seq,
            priority,
            queued_at_s,
        });

        let poll_wait = Duration::from_secs_f64(0.1f64.min(self.aging_seconds));
        loop {
            if guard.closed {
                guard.waiters.retain(|w| w.sequence != seq);
                return Err("scheduler inferenza chiuso".to_string());
            }
            if cancelled() {
                guard.waiters.retain(|w| w.sequence != seq);
                self.cvar.notify_all();
                return Err("richiesta annullata".to_string());
            }
            let now = (self.clock)();
            if !guard.available.is_empty() && self.is_next_waiter(&guard.waiters, seq, now) {
                let res = guard.available.pop_front().unwrap();
                guard.waiters.retain(|w| w.sequence != seq);
                let waited_ms = ((now - queued_at_s) * 1000.0).max(0.0);
                return Ok((res, waited_ms));
            }
            let (next_guard, _) = self
                .cvar
                .wait_timeout(guard, poll_wait)
                .map_err(|_| "scheduler inferenza chiuso".to_string())?;
            guard = next_guard;
        }
    }

    pub fn release(&self, resource: T) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.closed {
                return;
            }
            guard.available.push_back(resource);
            self.cvar.notify_all();
        }
    }

    pub fn close(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.closed {
                return;
            }
            guard.closed = true;
            self.cvar.notify_all();
        }
    }

    fn effective_priority(&self, w: &Waiter, now: f64) -> u8 {
        let waited = (now - w.queued_at_s).max(0.0);
        let promotions = (waited / self.aging_seconds).floor() as u8;
        (w.priority as u8).saturating_sub(promotions)
    }

    fn is_next_waiter(&self, waiters: &[Waiter], seq: u64, now: f64) -> bool {
        waiters
            .iter()
            .min_by_key(|w| (self.effective_priority(w, now), w.sequence))
            .is_some_and(|w| w.sequence == seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn interactive_beats_batch_until_aging_promotes_batch() {
        let clock_ms = Arc::new(AtomicU64::new(0));
        let clk_ref = Arc::clone(&clock_ms);
        let sched = Arc::new(
            InferenceScheduler::with_clock(
                vec![1u32],
                30.0,
                Arc::new(move || clk_ref.load(Ordering::SeqCst) as f64 / 1000.0),
            )
            .unwrap(),
        );

        let (r, _) = sched.acquire(InferencePriority::Live, || false).unwrap();
        assert_eq!(r, 1);

        let s_batch = Arc::clone(&sched);
        let h_batch = std::thread::spawn(move || {
            s_batch
                .acquire(InferencePriority::Batch, || false)
                .unwrap()
                .0
        });
        std::thread::sleep(Duration::from_millis(20));

        // Advance clock by 65 s -> Batch aged twice -> Interactive priority with earlier sequence!
        clock_ms.store(65_000, Ordering::SeqCst);

        let s_inter = Arc::clone(&sched);
        let h_inter = std::thread::spawn(move || {
            s_inter
                .acquire(InferencePriority::Interactive, || false)
                .unwrap()
                .0
        });
        std::thread::sleep(Duration::from_millis(20));

        sched.release(r);
        let first = h_batch.join().unwrap();
        assert_eq!(first, 1);
        sched.release(first);
        let second = h_inter.join().unwrap();
        assert_eq!(second, 1);
        sched.release(second);
    }
}
