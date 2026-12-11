"""One isolated PyTorch XPU stage: meeting speakers (Community-1) or vocal isolation (Demucs).

Speech recognition runs in the native CrispASR server, not here.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import time
import wave
from pathlib import Path
from threading import Event

from core.meeting_models import MeetingModelManager


def save(path: Path, value) -> None:
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, ensure_ascii=False))
    temporary.replace(path)


def load(path: Path):
    return json.loads(path.read_text())


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def progress(value: int) -> None:
    print(json.dumps({"progress": max(0, min(100, value))}), flush=True)


def run_stage(
    stage: str,
    source: Path,
    work: Path,
    models: MeetingModelManager,
    diarization_models: Path | None = None,
    speakers: int = 0,
):
    audio = work / "audio.wav"
    if stage == "download":
        models.dependencies()
        models.download(cancel=Event(), progress=progress)
    elif stage == "prepare_diar":
        original = digest(source)
        subprocess.run(
            [
                "ffmpeg",
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-i",
                str(source),
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
                str(audio),
            ],
            check=True,
        )
        with wave.open(str(audio), "rb") as stream:
            frames = stream.getnframes()
        if frames == 0 or digest(source) != original:
            raise RuntimeError("L'audio di origine non è valido o è stato modificato.")
        save(
            work / "provenance.json",
            {
                "source_sha256": original,
                "pcm_sha256": digest(audio),
                "frames": frames,
                "sample_rate": 16000,
            },
        )
    elif stage == "diar":
        from core.speaker_diarization import (
            DiarizationModelManager,
            SpeakerDiarizer,
            shutdown_diarization_runtime,
        )

        expected_root = models.path("community3").parent
        if (
            diarization_models is not None
            and diarization_models.resolve() != expected_root.resolve()
        ):
            raise ValueError(
                "La copia dei modelli delle riunioni non coincide con quella verificata."
            )
        model_hashes = models.verify(names=["community3"])
        diarizer = SpeakerDiarizer(DiarizationModelManager(expected_root))
        try:
            pipeline = diarizer.load_pipeline()
            configuration = models.manifest["diarization"]
            pipeline._segmentation.duration = configuration["acoustic_window"][
                "duration_s"
            ]
            pipeline._segmentation.step = configuration["acoustic_window"]["step_s"]
            pipeline.instantiate(configuration["parameters"])
            output = diarizer.run(
                pipeline, audio, num_speakers=speakers, progress=progress
            )
            save(
                work / "diarization.json",
                {
                    "exclusive": output.exclusive_segments,
                    "regular": output.speaker_segments,
                    "configuration": configuration,
                    "model_hashes": model_hashes,
                },
            )
            provenance = load(work / "provenance.json")
            if (
                digest(source) != provenance["source_sha256"]
                or digest(audio) != provenance["pcm_sha256"]
            ):
                raise RuntimeError("L'audio è cambiato durante il calcolo delle voci.")
        finally:
            shutdown_diarization_runtime()
    elif stage == "demucs":
        from core.vocal_isolator import isolate_vocals

        vocal_path = isolate_vocals(source, work, progress)
        save(work / "demucs.json", {"vocal_path": str(vocal_path)})
    elif stage == "diar_legacy":
        from core.speaker_diarization import (
            DiarizationModelManager,
            SpeakerDiarizer,
            shutdown_diarization_runtime,
        )

        manager = DiarizationModelManager(diarization_models)
        diarizer = SpeakerDiarizer(manager)
        try:
            output = diarizer.run(
                diarizer.load_pipeline(),
                source,
                num_speakers=speakers,
                progress=progress,
            )
            save(
                work / "diarization.json",
                {
                    "exclusive": output.exclusive_segments,
                    "regular": output.speaker_segments,
                },
            )
        finally:
            shutdown_diarization_runtime()
    progress(100)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--stage",
        choices=[
            "download",
            "prepare_diar",
            "diar",
            "demucs",
            "diar_legacy",
        ],
        required=True,
    )
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--models", type=Path, required=True)
    parser.add_argument("--diarization-models", type=Path)
    parser.add_argument("--speakers", type=int, default=0)
    args = parser.parse_args()
    args.work.mkdir(parents=True, exist_ok=True)
    # Only these stages may fetch model files.
    online = args.stage in {"download", "diar_legacy"}
    os.environ["HF_HUB_OFFLINE"] = "0" if online else "1"
    os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
    started = time.monotonic()
    try:
        run_stage(
            args.stage,
            args.source,
            args.work,
            MeetingModelManager(args.models),
            args.diarization_models,
            args.speakers,
        )
        save(
            args.work / f"{args.stage}-result.json",
            {"success": True, "elapsed_s": time.monotonic() - started},
        )
    except Exception as exc:
        save(
            args.work / f"{args.stage}-result.json",
            {"success": False, "error": str(exc)},
        )
        raise


if __name__ == "__main__":
    main()
