"""Vocal isolation with demucs-infer on the shared Intel XPU runtime.

Missing packages or GPU failures are fatal: there is no silent fallback to the
CPU or to the original mixed track.
"""
from __future__ import annotations

from pathlib import Path
from typing import Callable

from core.torch_xpu import get_torch_xpu_device


def isolate_vocals(
    input_path: Path,
    output_dir: Path,
    progress: Callable[[int], None],
    model_name: str = "htdemucs",
) -> Path:
    """Write the vocal stem of ``input_path`` into ``output_dir`` and return its path."""
    import soundfile as sf
    import torch

    try:
        from demucs_infer import apply as demucs_apply
        from demucs_infer import pretrained as demucs_pretrained
        from demucs_infer.audio import convert_audio
    except ImportError as exc:
        raise RuntimeError("demucs-infer non installato; esegui ./install.sh") from exc

    device = get_torch_xpu_device()
    progress(2)
    model = demucs_pretrained.get_model(model_name)
    model.to(device)
    model.eval()

    samples, sample_rate = sf.read(str(input_path), always_2d=True, dtype="float32")
    if samples.size == 0:
        raise RuntimeError("file audio vuoto")
    wav = convert_audio(
        torch.from_numpy(samples.T.copy()),
        int(sample_rate),
        int(model.samplerate),
        int(model.audio_channels),
    )
    ref = wav.mean(0)
    mean = ref.mean()
    std = ref.std().clamp_min(1e-8)
    progress(5)
    try:
        with torch.inference_mode():
            sources = demucs_apply.apply_model(
                model, ((wav - mean) / std)[None], device=device, progress=False
            )
    except Exception as exc:
        raise RuntimeError(f"inferenza Demucs XPU fallita: {exc}") from exc
    if "vocals" not in model.sources:
        raise RuntimeError("il modello Demucs non espone lo stem vocals")

    vocals = sources[0, model.sources.index("vocals")] * std + mean
    output = output_dir / "vocals.wav"
    sf.write(str(output), vocals.detach().cpu().numpy().T, int(model.samplerate))
    return output
