"""Verify the Python side of UltraTranscribr: packages and PyTorch XPU.

The rest of the installation is checked by ``ultratranscribr --check``, which
runs this module too.
"""
from __future__ import annotations

import importlib.util
import os
import sys

from core.qwen_models import QwenModelManager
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


def _meetings_wanted() -> bool:
    """The choice made when running install.sh."""
    old = os.environ.get("ULTRATRANSCRIBR_ENGLISH") or "1"
    return (os.environ.get("ULTRATRANSCRIBR_QWEN") or old) == "1"


def checks() -> list[tuple[str, bool, str]]:
    result = [
        ("Python 3.12+", sys.version_info >= (3, 12), sys.version.split()[0]),
        ("PyTorch XPU", *probe_torch_xpu()),
    ]
    missing = [name for name in _PACKAGES if not _available(name)]
    result.append(
        ("Pacchetti Python", not missing, ", ".join(missing) or "installati")
    )
    if not _meetings_wanted():
        result.append(("Motore riunioni", True, "non installato, come richiesto"))
        return result
    try:
        versions = QwenModelManager().dependencies()
        result.append(
            ("Motore riunioni", True, f"transformers {versions['transformers']}")
        )
    except RuntimeError as exc:
        result.append(("Motore riunioni", False, str(exc)))
    return result


def main() -> int:
    rows = checks()
    for name, ok, detail in rows:
        print(f"[{'OK' if ok else 'ERRORE':6}] {name}: {detail}")
    return 0 if all(ok for _, ok, _ in rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
