"""Verify the Python side of UltraTranscribr: packages and PyTorch XPU.

The rest of the installation is checked by ``ultratranscribr --check``, which
runs this module too.
"""
from __future__ import annotations

import importlib.util
import sys

from core.meeting_models import MeetingModelManager
from core.torch_xpu import probe_torch_xpu

_PACKAGES = (
    "numpy",
    "soundfile",
    "huggingface_hub",
    "torch",
    "torchaudio",
    "torchcodec",
    "pyannote.audio",
    "demucs_infer",
)


def _available(package: str) -> bool:
    try:
        return importlib.util.find_spec(package) is not None
    except (ImportError, ValueError):
        return False


def checks() -> list[tuple[str, bool, str]]:
    result = [
        ("Python 3.12+", sys.version_info >= (3, 12), sys.version.split()[0]),
        ("PyTorch XPU", *probe_torch_xpu()),
    ]
    missing = [name for name in _PACKAGES if not _available(name)]
    result.append(
        ("Pacchetti Python", not missing, ", ".join(missing) or "installati")
    )
    try:
        versions = MeetingModelManager().dependencies()
        result.append(
            ("Voci delle riunioni", True, f"pyannote.audio {versions['pyannote.audio']}")
        )
    except RuntimeError as exc:
        result.append(("Voci delle riunioni", False, str(exc)))
    return result


def main() -> int:
    rows = checks()
    for name, ok, detail in rows:
        print(f"[{'OK' if ok else 'ERRORE':6}] {name}: {detail}")
    return 0 if all(ok for _, ok, _ in rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
