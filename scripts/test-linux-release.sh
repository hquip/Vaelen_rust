#!/usr/bin/env bash
set -euo pipefail

cli="${1:?Usage: test-linux-release.sh CLI [GUI SCREENSHOT]}"
gui="${2:-}"
scripts="$(dirname "${BASH_SOURCE[0]}")"
baseline=2.35
libc="$(getconf GNU_LIBC_VERSION)"
if [[ "$libc" != "glibc $baseline" ]]; then
  echo "Expected glibc $baseline, got $libc." >&2
  exit 1
fi

check_glibc_versions() {
  local binary="$1" newest
  newest="$(LC_ALL=C readelf --version-info --wide "$binary" |
    sed -nE 's/.*Name: GLIBC_([0-9.]+).*/\1/p' | sort -V | tail -n 1)"
  if [[ -z "$newest" || "$(printf '%s\n' "$newest" "$baseline" | sort -V | tail -n 1)" != "$baseline" ]]; then
    echo "$binary: expected GLIBC requirements at or below $baseline; found ${newest:-none}" >&2
    return 1
  fi
  echo "$binary: highest GLIBC requirement is $newest (limit $baseline)"
}

check_glibc_versions "$cli"
if [[ -n "$gui" ]]; then
  check_glibc_versions "$gui"
fi

work="$(mktemp -d)"
trap 'if [[ -f "$work/stderr" ]]; then cat "$work/stderr" >&2; fi; rm -rf "$work"' EXIT
mkdir -p "$work/build" "$work/home"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$work/home" VSM_HOME="$work/smoke/vsm-home"
install -m 755 "$cli" "$work/build/vsm"
{
  python3 "$scripts/test-install-e2e.py" "$work/build" "$work/smoke"
  bin="$work/smoke/installed bin"
  "$bin/vsm" version
  "$bin/vsm" help
  if [[ -n "$gui" ]]; then
    install -m 755 "$gui" "$bin/vsm-gui"
    xvfb-run -a bash "$scripts/test-gui-linux.sh" "$bin/vsm-gui" "${3:?Missing screenshot path}"
  fi
} 2>"$work/stderr"
if grep -Eiq 'GLIBC|not found' "$work/stderr"; then
  echo 'Release smoke test emitted a compatibility warning.' >&2
  exit 1
fi
echo 'No GLIBC or missing-library diagnostics.'
