#!/usr/bin/env bash
# Runs the CPU-throttled half-block picture benchmark (rates 1x, 4x, 6x) in headless
# Chromium over CDP against a `dist/` built with `--features bench-pictures`.
#
#   nix-shell --run 'trunk build --release --cargo-profile web --features bench-pictures'
#   nix-shell --run 'check/bench-pictures.sh [output dir]'
#
# Ports: SMOKE_HTTP_PORT (8095) and SMOKE_DEBUG_PORT (9235), on 127.0.0.1 only.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f dist/index.html ] || { echo "bench-pictures: build first (trunk build --features bench-pictures)" >&2; exit 2; }
http_port="${SMOKE_HTTP_PORT:-8095}"
debug_port="${SMOKE_DEBUG_PORT:-9235}"
out="${1:-}"
[ -z "$out" ] || mkdir -p "$out"
work="$(mktemp -d)"

python3 -I - "$PWD/dist" "$http_port" >/dev/null 2>&1 <<'EOF' &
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
  echo "bench-pictures: the temporary browser profile could not be removed" >&2
}
trap cleanup EXIT

for _ in $(seq 100); do
  if node -e "fetch('http://127.0.0.1:$debug_port/json/version').then(() => process.exit(0), () => process.exit(1))" &&
    node -e "fetch('http://127.0.0.1:$http_port/').then(() => process.exit(0), () => process.exit(1))"; then
    break
  fi
  sleep 0.2
done
node check/bench-pictures.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$out"
