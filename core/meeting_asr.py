"""Transcribe a whole meeting in consecutive Qwen windows, with quality recovery.

Every PCM frame is sent to the recognizer exactly once: windows are 30 s long
and never overlap, and nothing (VAD, prompts, text cleanup) may drop audio.
"""

from __future__ import annotations

import hashlib
import io
import logging
import math
import time
import wave
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any

from core.qwen_asr import verify_decode_coverage
from core.transcript_quality import quality_issues
from core.transcript_segments import normalize_segments
from core.word_timing import segment_interval

logger = logging.getLogger(__name__)

SAMPLE_RATE = 16000
WINDOW_FRAMES = 30 * SAMPLE_RATE
# The single recovery pass re-reads a suspicious window in shorter pieces, with
# one second of context on the left.
RECOVERY_FRAMES = 12 * SAMPLE_RATE
RECOVERY_CONTEXT_FRAMES = SAMPLE_RATE
ATTEMPTS = 3
RETRY_DELAY_S = 2.0

Response = tuple[str, list[dict[str, Any]]]


class MeetingTranscriber:
    """Collect segments, quality notices and the audit trail of one meeting."""

    def __init__(self, backend, language: str, progress: Callable[[int], None]):
        self.backend = backend
        self.language = language
        self.progress = progress
        self.segments: list[dict[str, Any]] = []
        self.quality: list[dict[str, Any]] = []
        self.chunks: list[dict[str, Any]] = []
        self.requests: list[dict[str, Any]] = []

    def run(self, wav_path: Path) -> None:
        committed = 0.0
        frames = 0
        for start, total, pcm16 in _windows(wav_path):
            frames = total
            offset_s = start / SAMPLE_RATE
            entry = {
                "start_s": offset_s,
                "end_s": offset_s + len(pcm16) / (2 * SAMPLE_RATE),
                "pcm_sha256": hashlib.sha256(pcm16).hexdigest(),
                "completed": False,
            }
            self.chunks.append(entry)
            try:
                _, raw_segments = self._checked_window(pcm16, offset_s)
            except RuntimeError as exc:
                raise RuntimeError(
                    f"Blocco riunione {entry['start_s']:.2f}–{entry['end_s']:.2f} s: {exc}"
                ) from exc
            entry["completed"] = True
            segments = _shift(raw_segments, offset_s, committed)
            if segments:
                committed = max(committed, max(item["end"] for item in segments))
                self.segments.extend(segments)
            self.progress(min(99, (start + len(pcm16) // 2) * 100 // total))
        self._verify(frames)
        self.progress(100)

    def audit(self) -> dict[str, Any]:
        attempts = [a for call in self.requests for a in call["decoder_attempts"]]
        return {
            "complete_audio_coverage": True,
            "chunks": len(self.chunks),
            "requests": len(self.requests),
            "recovered_requests": sum(
                bool(call["recovered_from_token_limit"]) for call in self.requests
            ),
            "token_limit_attempts": sum(a["status"] == "token_limit" for a in attempts),
            "completed_decode_windows": sum(a["status"] == "completed" for a in attempts),
            "chunk_spans": self.chunks,
            "request_pcm_hashes": self.requests,
        }

    def _verify(self, frames: int) -> None:
        if not self.chunks or not all(chunk["completed"] for chunk in self.chunks):
            raise RuntimeError("La trascrizione della riunione ha perso un blocco audio.")
        if round(self.chunks[-1]["end_s"] * SAMPLE_RATE) != frames:
            raise RuntimeError("La trascrizione della riunione non copre la fine dell'audio.")
        if len(self.chunks) != math.ceil(frames / WINDOW_FRAMES) or any(
            round(chunk["start_s"] * SAMPLE_RATE) != index * WINDOW_FRAMES
            for index, chunk in enumerate(self.chunks)
        ):
            raise RuntimeError("La trascrizione della riunione ha perso un tratto audio.")
        if not {chunk["pcm_sha256"] for chunk in self.chunks} <= {
            call["pcm_sha256"] for call in self.requests
        }:
            raise RuntimeError(
                "Un blocco della riunione non è stato inviato al riconoscitore."
            )

    def _request(self, pcm16: bytes) -> Response:
        last: RuntimeError | None = None
        for attempt in range(ATTEMPTS):
            try:
                response = self.backend.transcribe_audio(
                    _wav(pcm16), language=self.language, verbose=True
                )
                attempts = response.get("decoder_attempts")
                verify_decode_coverage(pcm16, attempts)
            except RuntimeError as exc:
                if getattr(exc, "retryable", True) is False:
                    raise RuntimeError(f"blocco non recuperabile: {exc}") from exc
                last = exc
                if not self.backend.is_running:
                    break
                if attempt + 1 < ATTEMPTS:
                    time.sleep(RETRY_DELAY_S)
                continue
            self.requests.append(
                {
                    "pcm_sha256": hashlib.sha256(pcm16).hexdigest(),
                    "frames": len(pcm16) // 2,
                    "decoder_attempts": attempts,
                    "recovered_from_token_limit": bool(
                        response.get("recovered_from_token_limit")
                    ),
                }
            )
            return str(response.get("text", "")), list(response.get("segments", []))
        raise RuntimeError(f"blocco fallito dopo {ATTEMPTS} tentativi: {last}")

    def _checked_window(self, pcm16: bytes, offset_s: float) -> Response:
        text, segments = self._request(pcm16)
        initial = quality_issues(text, segments, pcm16)
        if not initial:
            return text, segments
        original = {"text": text, "segments": segments}
        recovered: list[dict[str, Any]] = []
        responses: list[str] = []
        complete = True
        frames = len(pcm16) // 2
        try:
            for position in range(0, frames, RECOVERY_FRAMES):
                low = max(0, position - RECOVERY_CONTEXT_FRAMES)
                high = min(frames, position + RECOVERY_FRAMES)
                part_text, part_segments = self._request(pcm16[low * 2 : high * 2])
                if part_segments and _compact(part_text) != _compact(
                    "".join(str(s.get("text") or "") for s in part_segments)
                ):
                    complete = False
                recovered.extend(
                    _shift(
                        part_segments,
                        low / SAMPLE_RATE,
                        max((s["end"] for s in recovered), default=0.0),
                    )
                )
                responses.append(part_text)
        except RuntimeError:
            # A failed recovery must not erase the first usable response or
            # lose the location that needs a manual review.
            complete = False
            logger.exception("Recupero del blocco a %.2f s non riuscito", offset_s)
        recovered_text = " ".join(s["text"] for s in recovered).strip()
        remaining = quality_issues(recovered_text, recovered, pcm16)
        accepted = (
            complete
            and bool(recovered_text and recovered)
            and len(remaining) < len(initial)
            and _uncovered(remaining) <= _uncovered(initial) + 0.5
        )
        if accepted:
            text, segments = recovered_text, recovered
        else:
            remaining = initial
        duration = frames / SAMPLE_RATE
        self.quality.extend(
            {
                **issue,
                "start": offset_s + float(issue.get("start", 0)),
                "end": offset_s + float(issue.get("end", duration)),
                "recovered": accepted and not remaining,
            }
            for issue in (remaining or initial)
        )
        logger.warning(
            "Qualità trascrizione %.2f–%.2f: %s; recupero=%s",
            offset_s,
            offset_s + duration,
            ", ".join(sorted({issue["reason"] for issue in initial})),
            accepted,
        )
        if segments:
            segments = [dict(s) for s in segments]
            segments[0]["quality_recovery"] = {
                "attempted": True,
                "accepted": accepted,
                "chunk_start_s": offset_s,
                "original": original,
                "candidate": {
                    "text": recovered_text,
                    "responses": responses,
                    "segments": recovered,
                },
            }
            if remaining:
                segments[0]["quality_issues"] = remaining
        return text, segments


def _windows(wav_path: Path) -> Iterator[tuple[int, int, bytes]]:
    with wave.open(str(wav_path), "rb") as stream:
        if (
            stream.getnchannels() != 1
            or stream.getframerate() != SAMPLE_RATE
            or stream.getsampwidth() != 2
        ):
            raise RuntimeError("L'audio della riunione non è PCM16 mono 16 kHz")
        total = stream.getnframes()
        for start in range(0, total, WINDOW_FRAMES):
            yield start, total, stream.readframes(WINDOW_FRAMES)


def _wav(pcm16: bytes) -> bytes:
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as stream:
        stream.setnchannels(1)
        stream.setsampwidth(2)
        stream.setframerate(SAMPLE_RATE)
        stream.writeframes(pcm16)
    return buffer.getvalue()


def _compact(text: str) -> str:
    return "".join(text.split())


def _uncovered(issues: list[dict[str, Any]]) -> float:
    return sum(
        float(issue.get("end", 0)) - float(issue.get("start", 0))
        for issue in issues
        if issue["reason"] == "uncovered_audio"
    )


def _shift(
    raw_segments: list[dict[str, Any]], offset_s: float, committed_s: float
) -> list[dict[str, Any]]:
    """Move window-relative segments to the outer timeline, after what is committed."""
    result = []
    for raw in raw_segments:
        text = str(raw.get("text") or "").strip()
        timing = segment_interval(raw)
        if not text or timing is None:
            continue
        start = max(0.0, offset_s + timing[0])
        end = max(start, offset_s + timing[1])
        if end <= committed_s + 0.001:
            continue
        item: dict[str, Any] = {"start": max(start, committed_s), "end": end, "text": text}
        if "quality_issues" in raw:
            item["quality_issues"] = [
                {
                    **issue,
                    **{
                        key: offset_s + float(issue[key])
                        for key in ("start", "end")
                        if key in issue
                    },
                }
                for issue in raw["quality_issues"]
            ]
        if "quality_recovery" in raw:
            item["quality_recovery"] = raw["quality_recovery"]
        result.append(item)
    return normalize_segments(result)
