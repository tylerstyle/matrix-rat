#!/usr/bin/env bash
# The Matrix worker's scenarios in a real browser: the engine, compiled to wasm, driven by its
# commands and events (engine/src/worker_scenarios.rs) in a headless Chromium, on the browser's
# own stores, against a test homeserver (scripts/dev-homeserver.sh). The server tests drive the
# same worker natively, on SQLite, and the other browser checks see it through the drawn page.
#
#   nix-shell --run 'check/scenarios.sh 6167'                 # in web/: builds, then plays all
#   nix-shell --run 'check/scenarios.sh 6167 --rounds 5'      # each in five new browsers
#   nix-shell --run 'check/scenarios.sh --build-only <folder>'
#   SCENARIOS_BUILT=<folder> check/scenarios.sh 6167          # with what was built there
#
# The module is an example of this crate (web/examples/) behind the feature `worker-scenarios`:
# the page's build has none of it. It is built with the page's profile, but in parts instead of
# as one, which is minutes faster.
set -euo pipefail
cd "$(dirname "$0")/.."

build() {
  local built="$1"
  CARGO_PROFILE_WEB_LTO=off CARGO_PROFILE_WEB_CODEGEN_UNITS=16 \
    cargo build --locked --profile web --target wasm32-unknown-unknown \
    -p matrix-rat-web --features worker-scenarios --example worker_scenarios
  wasm-bindgen --target web --no-typescript --out-dir "$built" \
    "${CARGO_TARGET_DIR:-../target}/wasm32-unknown-unknown/web/examples/worker_scenarios.wasm"
}

if [ "${1:-}" = --build-only ]; then
  build "${2:?--build-only needs a folder}"
  exit 0
fi
[ $# -ge 1 ] || { sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
if [ -z "${SCENARIOS_BUILT:-}" ]; then
  SCENARIOS_BUILT="$(mktemp -d)"
  trap 'rm -rf "$SCENARIOS_BUILT"' EXIT
  build "$SCENARIOS_BUILT"
fi
# Told to stop, this tells node, which cleans up, and waits for it.
told=
playing=
tell() {
  told=1
  [ -z "$playing" ] || kill -TERM "$playing" 2>/dev/null || true
}
trap tell INT TERM HUP
node check/scenarios.mjs "$SCENARIOS_BUILT" "$@" &
playing=$!
[ -z "$told" ] || tell
# (A signal ends `wait`, too.)
while kill -0 "$playing" 2>/dev/null; do wait "$playing" || true; done
wait "$playing"
