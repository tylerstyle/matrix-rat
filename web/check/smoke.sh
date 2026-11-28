#!/usr/bin/env bash
# A first headless look at the page (step 10): serves dist/ (after `trunk build`), starts
# a headless Chromium of its own and drives it over the DevTools protocol
# (check/smoke.mjs): the demo is drawn, a key and a click reach the app, a resize draws
# the grid again, the title, the colour scheme, the frame check, the page without ?demo;
# the service worker (step 17): what the build wrote into it, registration, an offline
# start, what it leaves alone, and with SMOKE_NEXT an update to a second build.
# Step 12's headless check grows from it.
#
#   nix-shell --run 'trunk build --release --cargo-profile web'
#   nix-shell --run 'check/smoke.sh [screenshot dir]'
#
# The update from one build to the next: a second build of another version
# (check/next-build.sh), served at the same address once the first one runs.
#
#   nix-shell --run 'check/next-build.sh /tmp/next'
#   nix-shell --run 'SMOKE_NEXT=/tmp/next check/smoke.sh [screenshot dir]'
#
# Ports: SMOKE_HTTP_PORT (8093), SMOKE_OTHER_PORT (8094, another origin) and
# SMOKE_DEBUG_PORT (9233), on 127.0.0.1 only.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f dist/index.html ] || { echo "smoke: build first (trunk build)" >&2; exit 2; }
http_port="${SMOKE_HTTP_PORT:-8093}"
other_port="${SMOKE_OTHER_PORT:-8094}"
debug_port="${SMOKE_DEBUG_PORT:-9233}"
next="${SMOKE_NEXT:-}"
[ -z "$next" ] || [ -f "$next/sw.js" ] || { echo "smoke: SMOKE_NEXT has no build" >&2; exit 2; }
[ -z "$next" ] || next="$(cd "$next" && pwd)"
shots="${1:-}"
[ -z "$shots" ] || mkdir -p "$shots"
work="$(mktemp -d)"

# dist/ as GitHub Pages serves it, and the addresses of the checks (check/serve.py).
python3 -I check/serve.py "$PWD/dist" "$http_port" "$other_port" ${next:+"$next"} >/dev/null 2>&1 &
server=$!

chromium --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage \
  --remote-debugging-address=127.0.0.1 --remote-debugging-port="$debug_port" \
  --user-data-dir="$work/profile" about:blank >/dev/null 2>&1 &
browser=$!

# Chromium's helpers may write to the profile for a moment after it ends; a failed rm
# must not turn the check's own result into a failure.
cleanup() {
  kill "$browser" "$server" 2>/dev/null || true
  wait "$browser" "$server" 2>/dev/null || true
  for _ in 1 2 3 4 5; do
    rm -rf "$work" 2>/dev/null && return 0
    sleep 0.5
  done
  echo "smoke: the temporary browser profile could not be removed" >&2
}
trap cleanup EXIT

for _ in $(seq 100); do
  if node -e "fetch('http://127.0.0.1:$debug_port/json/version').then(() => process.exit(0), () => process.exit(1))" &&
    node -e "fetch('http://127.0.0.1:$http_port/').then(() => process.exit(0), () => process.exit(1))"; then
    break
  fi
  sleep 0.2
done
SMOKE_DIST="$PWD/dist" SMOKE_NEXT="$next" SMOKE_OTHER="http://127.0.0.1:$other_port/" \
  node check/smoke.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$shots"
