#!/bin/sh
# Optional isolated fallback for Macs without the OsmoDive speech environment.
set -eu
[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo 'Apple Silicon macOS required' >&2; exit 1; }
dest="$HOME/Library/Application Support/BUADive-Computer/mlx"
if command -v uv >/dev/null 2>&1; then
    if [ ! -x "$dest/bin/python" ]; then uv venv --python 3.12 "$dest"; fi
    uv pip install --python "$dest/bin/python" 'parakeet-mlx==0.7.0'
else
    python3 -c 'import sys; assert sys.version_info >= (3, 11), "Install Python 3.12 or uv first"'
    if [ ! -x "$dest/bin/python" ]; then python3 -m venv "$dest"; fi
    "$dest/bin/python" -m pip install 'parakeet-mlx==0.7.0'
fi
"$dest/bin/python" -I -c 'from parakeet_mlx import from_pretrained; print("MLX ready. Select Parakeet under Settings → Voice.")'
