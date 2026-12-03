"""Paths and defaults of the XPU worker, shared with the Rust application."""
from __future__ import annotations

import os
from pathlib import Path

CACHE_DIR = Path(os.getenv("XDG_CACHE_HOME") or Path.home() / ".cache") / "ultratranscribr"
MEETING_MODELS_DIR = CACHE_DIR / "models" / "english"
DIARIZATION_MODELS_DIR = CACHE_DIR / "models" / "diarization"
SAMPLE_RATE = 16000
ONEAPI_DEVICE_SELECTOR = "level_zero:0"
