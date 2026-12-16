#!/usr/bin/env bash
# Runs the opt-in real-Wasm panic smoke (`SMOKE_ONLY=crash-note-panic`) against a separate
# `dist-crash/` built with `--features test-crash-hook`, and verifies `tools/check_dist.py`
# refuses to accept that hooked build as a release artifact.
#
# `test-crash-hook` is opt-in and excluded from normal builds and `scripts/check.sh`.
# Build and run from `web/` inside `web/shell.nix`:
#
#   nix-shell --run 'trunk build --release --cargo-profile web --locked --features test-crash-hook --dist dist-crash'
#   nix-shell --run 'check/crash-panic.sh [screenshot dir]'
#
# Ports: SMOKE_HTTP_PORT (8097), SMOKE_OTHER_PORT (8098), SMOKE_DEBUG_PORT (9237), on 127.0.0.1 only.
set -euo pipefail
cd "$(dirname "$0")/.."
dist_dir="${SMOKE_DIST:-dist-crash}"
[ -f "$dist_dir/index.html" ] || {
  echo "crash-panic: build first: trunk build --release --cargo-profile web --locked --features test-crash-hook --dist $dist_dir" >&2
  exit 2
}

if python3 -I tools/check_dist.py --public-url / "$dist_dir" >/dev/null 2>&1; then
  echo "FAIL  check_dist.py unexpectedly accepted --features test-crash-hook build" >&2
  exit 1
fi
echo "PASS  check_dist.py rejects --features test-crash-hook release build"

SMOKE_DIST="$dist_dir" \
  SMOKE_ONLY=crash-note-panic \
  SMOKE_HTTP_PORT="${SMOKE_HTTP_PORT:-8097}" \
  SMOKE_OTHER_PORT="${SMOKE_OTHER_PORT:-8098}" \
  SMOKE_DEBUG_PORT="${SMOKE_DEBUG_PORT:-9237}" \
  exec check/smoke.sh "$@"
