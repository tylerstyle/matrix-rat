#!/usr/bin/env bash
# Runs the emoji picker benchmark (check/bench-emoji.mjs) in headless Chromium over CDP
# against a built `dist/` on the app's demo: no homeserver and no account are needed.
# Any release build of the page works (no bench feature), so older tags can be compared
# with the same browser and the same script.
#
#   # 1. Build the page (run from web/ in web/shell.nix):
#   nix-shell --run 'trunk build --release --cargo-profile web --locked'
#
#   # 2. Run the benchmark on it (from web/ in web/shell.nix); results go to OUT as JSON:
#   nix-shell --run 'check/bench-emoji.sh dist 1.7.0 OUT'
#   BENCH_TRACE=1 BENCH_PROFILE=1 BENCH_EXPERIMENTS=1 nix-shell --run 'check/bench-emoji.sh dist 1.7.0 OUT'
#
#   # 3. Compare result files:
#   node check/bench-emoji.mjs --compare OUT/bench-emoji-*.json
#
# Ports: SMOKE_HTTP_PORT (8097) and SMOKE_DEBUG_PORT (9237), on 127.0.0.1 only.
set -euo pipefail
cd "$(dirname "$0")/.."
dist=$(cd -- "${1:?usage: check/bench-emoji.sh DIST LABEL [OUT]}" && pwd -P)
label=${2:?usage: check/bench-emoji.sh DIST LABEL [OUT]}
out=${3:-}
[ -f "$dist/index.html" ] || { echo "bench-emoji: no index.html in $dist (build first)" >&2; exit 2; }
[ -z "$out" ] || mkdir -p "$out"
http_port="${SMOKE_HTTP_PORT:-8097}"
debug_port="${SMOKE_DEBUG_PORT:-9237}"
work="$(mktemp -d)"

python3 -I - "$dist" "$http_port" >/dev/null 2>&1 <<'EOF' &
import functools, http.server, sys
root, port = sys.argv[1], int(sys.argv[2])
class Files(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
        ".woff2": "font/woff2",
    }
http.server.ThreadingHTTPServer(
    ("127.0.0.1", port), functools.partial(Files, directory=root)
).serve_forever()
EOF
server=$!

chromium --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage \
  --remote-debugging-address=127.0.0.1 --remote-debugging-port="$debug_port" \
  --user-data-dir="$work/profile" about:blank >/dev/null 2>&1 &
browser=$!

cleanup() {
  kill "$browser" "$server" 2>/dev/null || true
  wait "$browser" "$server" 2>/dev/null || true
  for _ in 1 2 3 4 5; do
    rm -rf "$work" 2>/dev/null && return 0
    sleep 0.5
  done
  echo "bench-emoji: the temporary browser profile could not be removed" >&2
}
trap cleanup EXIT

for _ in $(seq 100); do
  if node -e "fetch('http://127.0.0.1:$debug_port/json/version').then(() => process.exit(0), () => process.exit(1))" &&
    node -e "fetch('http://127.0.0.1:$http_port/').then(() => process.exit(0), () => process.exit(1))"; then
    break
  fi
  sleep 0.2
done
node check/bench-emoji.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$label" "$out"
