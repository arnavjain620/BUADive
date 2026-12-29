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
                     struct.pack("<cI", b"X", 0), struct.pack("<cI", b"R", 1)]:
            with self.assertRaises(ValueError):
                worker.serve(None, io.BytesIO(wire), io.BytesIO())

    def test_final_pass_includes_partial_and_tail_then_resets(self):
        from types import SimpleNamespace as NS
        class Stream:
            def __enter__(self): return self
            def __exit__(self, *args): self.closed = True
            def add_audio(self, data): self.result = NS(text=str(len(data)))
        stream = Stream()
        d = worker.Decoder.__new__(worker.Decoder)
        d.stream, d.audio = None, bytearray()
        d.samples = lambda data: bytes(data[::4])
        d.model = NS(transcribe_stream=lambda **kw: stream, preprocessor_config=None,
                     generate=lambda mel: [NS(text=str(len(mel)))])
        d.mel = lambda data, _: data
        self.assertEqual(d.process(b"P", bytes(7680 * 4)), "7680")
        self.assertEqual(d.process(b"F", bytes(500 * 4)), "8180")
        self.assertTrue(stream.closed)
        self.assertEqual(d.process(b"F", bytes(2000 * 4)), "2000")
        d.process(b"P", bytes(7680 * 4))
        d.process(b"R", b"")
        self.assertEqual(d.process(b"F", b""), "")
