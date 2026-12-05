#!/usr/bin/env bash
# Regenerate native stable icons from the approved repository-root icon.png.
# Requires Pillow; outputs are checked in so builds and packaging need no image tools.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
python "$ROOT/packaging/render-icon.py" "$ROOT/../../icon.png" "$ROOT/assets/app-icon"
echo "icons written to $ROOT/assets/app-icon"
