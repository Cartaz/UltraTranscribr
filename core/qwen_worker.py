"""One isolated stage of the Qwen meeting pipeline."""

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

from core.qwen_models import QwenModelManager
from core.meeting_engine import meeting_language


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
    models: QwenModelManager,
    diarization_models: Path | None = None,
    speakers: int = 0,
    language: str = "en",
):
    # The other stages do not read the language: any file may be isolated or diarized.
    if stage in {"prepare", "prepare_diar", "asr", "ctc", "qwen", "combine"}:
        language = meeting_language(language)
    audio = work / "audio.wav"
    if stage == "download":
        models.dependencies()
        models.download(cancel=Event(), progress=progress)
    elif stage in {"prepare", "prepare_diar"}:
        versions = models.dependencies() if stage == "prepare" else {}
        hashes = (
            models.verify(progress=lambda value: progress(int(value * 0.8)))
            if stage == "prepare"
            else {}
        )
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
                "pipeline": ("qwen-dual-alignment-community3" if language == "en"
                             else "qwen-multilingual-alignment-community3"),
                "source_sha256": original,
                "pcm_sha256": digest(audio),
                "frames": frames,
                "sample_rate": 16000,
                "versions": versions,
                "models": hashes,
                "ASR": {
                    "language": language, "chunk_s": 30, "overlap_s": 0,
                    "VAD": False, "max_new_tokens": 512,
                    "token_limit_recovery": {
                        "policy": "bounded_low_energy_split",
                        "max_depth": 3, "min_window_s": 3,
                    },
                },
                "alignment": ({"device": "cpu", "CTC_threshold": 0.2} if language == "en"
                              else {"device": "cpu", "method": "qwen", "language": language}),
            },
        )
    elif stage == "asr":
        from core.meeting_asr import MeetingTranscriber
        from core.qwen_asr import QwenASRBackend

        backend = QwenASRBackend(models.path("qwen-asr"), Event())
        transcriber = MeetingTranscriber(backend, language, progress)
        try:
            backend.start()
            transcriber.run(audio)
        finally:
            backend.stop()
        frames = load(work / "provenance.json")["frames"]
        if round(transcriber.chunks[-1]["end_s"] * 16000) != frames:
            raise RuntimeError("La trascrizione della riunione non copre la fine dell'audio.")
        save(work / "asr.json", transcriber.segments)
        save(work / "quality.json", transcriber.quality)
        save(work / "chunks.json", transcriber.chunks)
        save(work / "requests.json", transcriber.requests)
        save(work / "asr-audit.json", transcriber.audit())
    elif stage in {"ctc", "qwen"}:
        from core.qwen_alignment import align_ctc_rows, align_qwen_rows

        function = align_ctc_rows if stage == "ctc" else align_qwen_rows
        if stage == "ctc" and language != "en":
            raise ValueError("L'allineamento CTC inglese richiede la lingua en")
        name = "ctc-en" if stage == "ctc" else "qwen-aligner"
        rows, calls = function(
            audio,
            load(work / "asr.json"),
            models.path(name),
            **({"language": language} if stage == "qwen" else {}),
            progress=lambda index, total, rows, call: progress(
                int(100 * index / total)
            ),
        )
        save(work / f"{stage}.json", rows)
        save(work / f"{stage}-calls.json", calls)
    elif stage == "combine":
        from core.qwen_timing import combine_word_timings

        provenance = load(work / "provenance.json")
        qwen_rows = load(work / "qwen.json")
        rows, changes, clamps = combine_word_timings(
            load(work / "ctc.json") if language == "en" else qwen_rows,
            qwen_rows,
            provenance["frames"] / 16000,
        )
        if [row["text"] for row in rows] != [
            row["text"] for row in load(work / "asr.json")
        ]:
            raise RuntimeError("L'allineamento ha modificato il testo riconosciuto.")
        if (
            digest(source) != provenance["source_sha256"]
            or digest(audio) != provenance["pcm_sha256"]
        ):
            raise RuntimeError("L'audio è cambiato durante l'elaborazione della riunione.")
        save(
            work / "final.json",
            {
                "segments": rows,
                "quality": load(work / "quality.json"),
                "provenance": provenance,
                "changed_words": changes,
                "monotone_start_clamps": clamps,
                "source_audit": load(work / "asr-audit.json"),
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
            "prepare",
            "prepare_diar",
            "asr",
            "ctc",
            "qwen",
            "combine",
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
    parser.add_argument("--language", default="en")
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
            QwenModelManager(args.models),
            args.diarization_models,
            args.speakers,
            args.language,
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
