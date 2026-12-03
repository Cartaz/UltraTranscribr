//! Intel Arc GPU mutual exclusion and free-RAM guard.

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard};

use ut_core::constants::MIN_AVAILABLE_RAM_BYTES;

#[derive(Debug, thiserror::Error)]
pub enum GpuGuardError {
    #[error(
        "Un processo Meeting/XPU non è terminato dopo SIGKILL; avvio Whisper rifiutato per evitare deadlock GPU."
    )]
    MeetingEngineStillRunning,
    #[error(
        "Memoria disponibile insufficiente ({available_mib} MiB < {required_mib} MiB). Chiudi altre app prima di avviare il motore XPU."
    )]
    InsufficientRam {
        available_mib: u64,
        required_mib: u64,
    },
    #[error("GPU occupata da un altro lavoro")]
    Busy,
}

/// Reads `MemAvailable` in bytes from `/proc/meminfo` on Linux.
pub fn read_mem_available_bytes() -> Option<u64> {
    let content = fs::read_to_string("/proc/meminfo").ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

/// Fails when `available` (from `read_mem_available_bytes`) is below the safety floor.
pub fn check_available_ram(available: Option<u64>) -> Result<(), GpuGuardError> {
    match available {
        Some(avail) if avail < MIN_AVAILABLE_RAM_BYTES => Err(GpuGuardError::InsufficientRam {
            available_mib: avail / (1024 * 1024),
            required_mib: MIN_AVAILABLE_RAM_BYTES / (1024 * 1024),
        }),
        _ => Ok(()),
    }
}

/// Mutual exclusion for the shared Intel Arc iGPU: `whisper-server` and the PyTorch XPU workers
/// must never own it together.
#[derive(Clone, Default)]
pub struct IntelArcGpuGuard {
    lock: Arc<Mutex<()>>,
    stuck_child: Arc<AtomicU32>,
}

impl IntelArcGpuGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_child_stuck(&self, pid: u32) {
        self.stuck_child.store(pid, Ordering::SeqCst);
    }

    /// True while a worker that survived SIGKILL is still alive; clears itself once it is gone.
    pub fn is_child_stuck(&self) -> bool {
        let pid = self.stuck_child.load(Ordering::SeqCst);
        if pid == 0 {
            return false;
        }
        if process_alive(pid) {
            return true;
        }
        self.stuck_child.store(0, Ordering::SeqCst);
        false
    }

    /// Waits briefly: a finishing worker releases the GPU within moments.
    pub async fn acquire_for_whisper(&self) -> Result<OwnedMutexGuard<()>, GpuGuardError> {
        if self.is_child_stuck() {
            return Err(GpuGuardError::MeetingEngineStillRunning);
        }
        tokio::time::timeout(Duration::from_secs(3), self.lock.clone().lock_owned())
            .await
            .map_err(|_| GpuGuardError::Busy)
    }

    pub fn acquire_for_xpu_worker(
        &self,
        available_ram: Option<u64>,
    ) -> Result<OwnedMutexGuard<()>, GpuGuardError> {
        if self.is_child_stuck() {
            return Err(GpuGuardError::MeetingEngineStillRunning);
        }
        check_available_ram(available_ram)?;
        self.lock
            .clone()
            .try_lock_owned()
            .map_err(|_| GpuGuardError::Busy)
    }
}

fn process_alive(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rsplit(')').next().map(|r| r.trim_start().chars().next()))
        .flatten()
        .is_some_and(|state| !matches!(state, 'Z' | 'X'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_memory_refuses_the_worker() {
        let guard = IntelArcGpuGuard::new();
        assert!(matches!(
            guard.acquire_for_xpu_worker(Some(MIN_AVAILABLE_RAM_BYTES - 1)),
            Err(GpuGuardError::InsufficientRam { .. })
        ));
        assert!(
            guard
                .acquire_for_xpu_worker(Some(MIN_AVAILABLE_RAM_BYTES))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn stuck_child_blocks_until_the_process_is_gone() {
        let guard = IntelArcGpuGuard::new();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        guard.mark_child_stuck(child.id());
        assert!(guard.acquire_for_whisper().await.is_err());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(guard.acquire_for_whisper().await.is_ok());
    }
}
