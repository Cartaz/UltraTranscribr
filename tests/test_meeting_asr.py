"""The meeting transcriber must send every frame once and keep what it got."""

import hashlib
import io
import tempfile
import unittest
import wave
from pathlib import Path
from unittest import mock

import numpy as np

from core import meeting_asr
from core.meeting_asr import MeetingTranscriber

RATE = 16000


class FakeBackend:
    is_running = True

    def __init__(self, reply):
        self.reply = reply
        self.sent = []

    def transcribe_audio(self, audio_data, *, language, verbose):
        with wave.open(io.BytesIO(audio_data), "rb") as stream:
            pcm = stream.readframes(stream.getnframes())
        self.sent.append(pcm)
        text = self.reply(len(self.sent))
        frames = len(pcm) // 2
        return {
            "text": text,
            "segments": [{"start": 0.0, "end": frames / RATE, "text": text}] if text else [],
            "decoder_attempts": [
                {
                    "start_frame": 0,
                    "end_frame": frames,
                    "pcm_sha256": hashlib.sha256(pcm).hexdigest(),
                    "status": "completed",
                }
            ],
        }


class MeetingTranscriberTest(unittest.TestCase):
    def run_on(self, seconds, reply):
        rng = np.random.default_rng(0)
        pcm = (rng.normal(0, 3000, int(seconds * RATE))).astype("<i2").tobytes()
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "audio.wav"
            with wave.open(str(path), "wb") as stream:
                stream.setnchannels(1)
                stream.setsampwidth(2)
                stream.setframerate(RATE)
                stream.writeframes(pcm)
            backend = FakeBackend(reply)
            transcriber = MeetingTranscriber(backend, "en", lambda _value: None)
            with mock.patch.object(meeting_asr, "RETRY_DELAY_S", 0):
                transcriber.run(path)
        return pcm, backend, transcriber

    def test_every_frame_is_sent_exactly_once(self):
        pcm, backend, result = self.run_on(70.5, lambda n: f"parte {n}")
        self.assertEqual(b"".join(backend.sent), pcm)
        self.assertEqual([s["text"] for s in result.segments], ["parte 1", "parte 2", "parte 3"])
        self.assertEqual([s["start"] for s in result.segments], [0.0, 30.0, 60.0])
        self.assertEqual(result.audit()["chunks"], 3)

    def test_a_silent_answer_is_retried_in_short_windows(self):
        _, backend, result = self.run_on(30, lambda n: "" if n == 1 else f"pezzo {n}")
        self.assertEqual(len(backend.sent), 4)
        self.assertEqual([s["text"] for s in result.segments], ["pezzo 2", "pezzo 3", "pezzo 4"])
        self.assertEqual([s["start"] for s in result.segments], [0.0, 12.0, 24.0])
        self.assertTrue(result.quality[0]["recovered"])

    def test_a_temporary_failure_is_retried(self):
        def reply(call):
            if call == 1:
                raise RuntimeError("temporaneo")
            return "testo"

        _, backend, result = self.run_on(10, reply)
        self.assertEqual(len(backend.sent), 2)
        self.assertEqual(result.segments[0]["text"], "testo")

    def test_a_persistent_failure_names_the_lost_block(self):
        def reply(_call):
            raise RuntimeError("guasto")

        with self.assertRaisesRegex(RuntimeError, r"Blocco riunione 0\.00–10\.00 s"):
            self.run_on(10, reply)


if __name__ == "__main__":
    unittest.main()
