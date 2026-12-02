//! Intel Arc GPU mutual exclusion guard and `/proc/meminfo` free-RAM checker
//! enforcing §5.7 invariants #2 and #3.

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Aborts if `MemAvailable < 1.2 GiB` (`MIN_AVAILABLE_RAM_BYTES`).
pub fn check_available_ram_guard() -> Result<u64, GpuGuardError> {
    if let Some(avail) = read_mem_available_bytes() {
        if avail < MIN_AVAILABLE_RAM_BYTES {
            return Err(GpuGuardError::InsufficientRam {
                available_mib: avail / (1024 * 1024),
                required_mib: MIN_AVAILABLE_RAM_BYTES / (1024 * 1024),
            });
        }
        return Ok(avail);
    }
    Ok(MIN_AVAILABLE_RAM_BYTES)
}

/// Global mutual exclusion lock for the shared Intel Arc iGPU.
/// Prevents `whisper-server`, `Qwen3-ASR`, `Community-1`, and `HTDemucs` from ever running concurrently.
#[derive(Clone, Default)]
pub struct IntelArcGpuGuard {
    lock: Arc<Mutex<()>>,
    meeting_child_stuck: Arc<AtomicBool>,
}

impl IntelArcGpuGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_meeting_child_stuck(&self) {
        self.meeting_child_stuck.store(true, Ordering::SeqCst);
    }

    pub fn is_meeting_child_stuck(&self) -> bool {
        self.meeting_child_stuck.load(Ordering::SeqCst)
    }

    pub fn acquire_for_whisper(&self) -> Result<OwnedMutexGuard<()>, GpuGuardError> {
        if self.is_meeting_child_stuck() {
            return Err(GpuGuardError::MeetingEngineStillRunning);
        }
        self.lock
            .clone()
            .try_lock_owned()
            .map_err(|_| GpuGuardError::Busy)
    }

    pub fn acquire_for_xpu_worker(&self) -> Result<OwnedMutexGuard<()>, GpuGuardError> {
        check_available_ram_guard()?;
        self.lock
            .clone()
            .try_lock_owned()
            .map_err(|_| GpuGuardError::Busy)
    }
}
