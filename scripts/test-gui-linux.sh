#!/usr/bin/env bash
set -euo pipefail

gui="${1:?Usage: test-gui-linux.sh GUI SCREENSHOT}"
screenshot="${2:?Missing screenshot path}"
export WEBKIT_DISABLE_DMABUF_RENDERER=1
"$gui" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true' EXIT
window=
for _ in {1..45}; do
  kill -0 "$pid"
  if window="$(xdotool search --onlyvisible --pid "$pid" --name '^VSM' 2>/dev/null)"; then
    break
  fi
  sleep 1
done
[[ -n "$window" ]] || { echo 'VSM did not open a visible window.' >&2; exit 1; }
window="${window%%$'\n'*}"
sleep 2
import -window "$window" "$screenshot"
echo "Captured VSM GUI: $screenshot"
