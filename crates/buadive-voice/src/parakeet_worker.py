"""Private stdin/stdout protocol for local Parakeet. Never opens a network port."""
import json
import os
from pathlib import Path
import struct
import sys
import time

RATE = 16_000
LIMIT = 32 * RATE
MODEL = "models--mlx-community--parakeet-tdt-0.6b-v2"
PIN = "8ae155301e23d820d82aa60d24817c900e69e487"


def complete(path):
    return (path / "config.json").is_file() and (path / "model.safetensors").is_file()


def locate(spec, home):
    if spec != "parakeet-v2":
        folder = Path(spec).expanduser()
        if not folder.is_absolute() or not complete(folder):
            raise ValueError("Choose a local folder with config.json and model.safetensors")
        return folder
    standard = home / ".cache/huggingface/hub"
    custom = Path(os.getenv("HF_HUB_CACHE") or
                  (Path(os.getenv("HF_HOME") or standard.parent) / "hub"))
    for hub in dict.fromkeys([standard, custom]):
        root = hub / MODEL
        snapshots = root / "snapshots"
        if not snapshots.is_dir():
            continue
        ref = root / "refs/main"
        preferred = [snapshots / PIN]
        if ref.is_file():
            revision = ref.read_text().strip()
            if len(revision) == 40 and all(c in "0123456789abcdef" for c in revision):
                preferred.append(snapshots / revision)
        for folder in preferred + sorted(snapshots.iterdir()):
            if complete(folder):
                return folder
    raise FileNotFoundError("No complete Parakeet v2 snapshot. Choose a local MLX folder.")


class Decoder:
    """Preview by decoding everything heard so far.

    Parakeet's streaming mode needs about 20 s of lookahead to be accurate. With a short one it
    returns blanks, while a full pass takes 0.1 to 0.2 s for a normal command.
    """
    def __init__(self, folder):
        import mlx.core as mx
        import numpy as np
        from parakeet_mlx import from_pretrained
        from parakeet_mlx.audio import get_logmel
        self.mx, self.np, self.mel = mx, np, get_logmel
        self.model = from_pretrained(str(folder))
        if self.model.preprocessor_config.sample_rate != RATE:
            raise ValueError("Parakeet must accept 16 kHz audio")
        mx.eval(self.model.parameters())
        self.audio = bytearray()
        self.reset()
        # The first pass compiles the GPU code. Do it before the user speaks.
        self.decode(bytes(RATE * 4))

    def reset(self):
        self.audio.clear()
        self.preview, self.decoded, self.cost = "", 0, 0.0

    def decode(self, data):
        # Avoid the STFT padding edge case on very short utterances.
        if len(data) < RATE // 10 * 4:
            return ""
        audio = self.mx.array(self.np.frombuffer(data, dtype="<f4").copy())
        return self.model.generate(self.mel(audio, self.model.preprocessor_config))[0].text

    def process(self, op, data):
        if op == b"W":
            # Reads the model back into memory if macOS swapped it out while idle.
            self.decode(bytes(RATE * 4))
            return ""
        if op == b"R":
            self.reset()
            return ""
        if len(self.audio) + len(data) > LIMIT * 4:
            raise ValueError("Utterance too long")
        self.audio.extend(data)
        if op == b"P":
            # Long or slow passes run less often, so previews never fall behind the microphone.
            fresh = (len(self.audio) - self.decoded) / 4 / RATE
            if fresh >= 3 * self.cost:
                started = time.monotonic()
                # Punctuation at the end of a preview is a guess that the next words often undo.
                self.preview = self.decode(bytes(self.audio)).rstrip(" .,?!")
                self.cost, self.decoded = time.monotonic() - started, len(self.audio)
            return self.preview
        audio = bytes(self.audio)
        self.reset()
        return self.decode(audio)


def reply(out, **record):
    out.write((json.dumps(record, ensure_ascii=False) + "\n").encode())
    out.flush()


def serve(model, src, out):
    reply(out, ready=True)
    while True:
        header = src.read(5)
        if not header:
            return
        if len(header) != 5:
            raise ValueError("Truncated request")
        op, count = struct.unpack("<cI", header)
        if op not in (b"P", b"F", b"R", b"W") or count > LIMIT or (op in (b"R", b"W") and count):
            raise ValueError("Invalid PCM request")
        data = src.read(4 * count)
        if len(data) != 4 * count:
            raise ValueError("Truncated PCM")
        reply(out, text=model.process(op, data))


def main():
    os.environ.update(HF_HUB_OFFLINE="1", HF_HUB_DISABLE_TELEMETRY="1")
    # Keep import diagnostics and native-library prints out of the reply stream.
    with os.fdopen(os.dup(1), "wb") as out:
        os.dup2(2, 1)
        try:
            folder = locate(sys.argv[1], Path.home())
            serve(Decoder(folder), sys.stdin.buffer, out)
        except Exception as exc:
            reply(out, error=f"{type(exc).__name__}: {exc}")
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
