"""The meeting model manifest: only the speaker model, pinned and hash-verified."""

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from core.meeting_models import MeetingModelManager

ROOT = Path(__file__).resolve().parents[1]


class MeetingModelsTest(unittest.TestCase):
    def test_repository_manifest_holds_only_the_speaker_model(self):
        manager = MeetingModelManager(Path("/nonexistent"))
        self.assertEqual(list(manager.models), ["community3"])
        self.assertEqual(
            manager.path("community3"),
            Path("/nonexistent/diarization/community-1"),
        )
        self.assertIn("acoustic_window", manager.manifest["diarization"])
        with self.assertRaises(ValueError):
            manager.path("qwen-asr")

    def test_verify_rejects_a_changed_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payload = b"weights"
            manifest = root / "manifest.json"
            manifest.write_text(json.dumps({"models": [{
                "name": "community3",
                "directory": "diarization/community-1",
                "files": [{
                    "name": "a.bin",
                    "bytes": len(payload),
                    "sha256": hashlib.sha256(payload).hexdigest(),
                }],
            }]}))
            manager = MeetingModelManager(root / "models", manifest_path=manifest)
            self.assertEqual(manager.missing(), ["community3"])
            target = manager.path("community3") / "a.bin"
            target.parent.mkdir(parents=True)
            target.write_bytes(payload)
            self.assertEqual(manager.missing(), [])
            self.assertIn("community3/a.bin", manager.verify())
            target.write_bytes(b"WEIGHTS")
            with self.assertRaises(RuntimeError):
                manager.verify()


if __name__ == "__main__":
    unittest.main()
