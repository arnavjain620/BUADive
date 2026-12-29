import io
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
import parakeet_worker as worker


class TestWorker(unittest.TestCase):
    def test_snapshots_follow_shared_blobs_and_skip_incomplete_models(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {}, clear=True):
            root = Path(tmp)
            cache = root / ".cache/huggingface/hub" / worker.MODEL / "snapshots"
            partial = cache / worker.PIN
            partial.mkdir(parents=True)
            (partial / "model.safetensors").symlink_to(root / "missing")
            (partial / "config.json").touch()
            with self.assertRaises(FileNotFoundError):
                worker.locate("parakeet-v2", root)
            other = cache / "another"
            other.mkdir()
            (root / "shared").touch()
            (other / "model.safetensors").symlink_to(root / "shared")
            (other / "config.json").touch()
            self.assertEqual(worker.locate("parakeet-v2", root), other)
            self.assertEqual(worker.locate(str(other), root), other)
            with self.assertRaises(ValueError):
                worker.locate("repo/name", root)

    def test_frames_and_unicode(self):
        seen = []
        class Fake:
            def process(self, op, data):
                seen.append((op, data))
                return "café" if op == b"F" else ""
        wire = struct.pack("<cIf", b"P", 1, 0.25) + struct.pack("<cI", b"F", 0) + struct.pack("<cI", b"R", 0)
        out = io.BytesIO()
        worker.serve(Fake(), io.BytesIO(wire), out)
        self.assertEqual(seen, [(b"P", struct.pack("<f", 0.25)), (b"F", b""), (b"R", b"")])
        self.assertEqual([json.loads(s) for s in out.getvalue().splitlines()],
                         [dict(ready=True), dict(text=""), dict(text="café"), dict(text="")])

    def test_rejects_malformed_messages(self):
        for wire in [b"F", struct.pack("<cI", b"P", 2), struct.pack("<cI", b"F", worker.LIMIT+1),
                     struct.pack("<cI", b"X", 0), struct.pack("<cI", b"R", 1), struct.pack("<cI", b"W", 1)]:
            with self.assertRaises(ValueError):
                worker.serve(None, io.BytesIO(wire), io.BytesIO())

    def test_previews_grow_and_final_pass_includes_the_tail_then_resets(self):
        from types import SimpleNamespace as NS
        d = worker.Decoder.__new__(worker.Decoder)
        d.audio = bytearray()
        d.reset()
        d.mx, d.np = NS(array=lambda a: a), NS(frombuffer=lambda b, dtype: NS(copy=lambda: b[::4]))
        d.model = NS(preprocessor_config=None, generate=lambda mel: [NS(text=f"{len(mel)}.")])
        d.mel = lambda data, _: data
        block = bytes(7680 * 4)
        self.assertEqual(d.process(b"P", block), "7680")
        d.cost = 0.0
        self.assertEqual(d.process(b"P", block), "15360", "a preview covers all of the audio")
        d.cost = 10.0
        self.assertEqual(d.process(b"P", block), "15360", "a slow Mac keeps the last preview")
        self.assertEqual(d.process(b"F", bytes(500 * 4)), "23540.", "the final pass never skips audio")
        self.assertEqual(d.process(b"F", bytes(2000 * 4)), "2000.")
        d.process(b"P", block)
        self.assertEqual(d.process(b"W", b""), "")
        self.assertEqual(len(d.audio), len(block), "waking the model keeps what was heard")
        d.process(b"R", b"")
        self.assertEqual(d.process(b"F", b""), "")
