#!/usr/bin/env bash
# Runs the CPU-throttled half-block picture benchmark (rates 1x, 4x, 6x) in headless
# Chromium over CDP against a `dist/` built with `--features bench-pictures`.
#
# `bench-pictures` is opt-in and excluded from `scripts/check.sh`. When changing
# `engine/src/images/` or `web/src/shell.rs`, check and run it with:
#
#   # 1. Wasm clippy with the bench feature enabled (run from repo root in shell.nix):
#   cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --features bench-pictures --lib -- -D warnings
#
#   # 2. Build and run the headless Chromium benchmark (run from web/ in web/shell.nix):
#   nix-shell --run 'trunk build --release --cargo-profile web --locked --features bench-pictures'
#   nix-shell --run 'SMOKE_HTTP_PORT=8095 SMOKE_DEBUG_PORT=9235 check/bench-pictures.sh [output dir]'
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
mkdir -p "$work/fixtures"

python3 -I - "$PWD/dist" "$work/fixtures" "$http_port" >/dev/null 2>&1 <<'EOF' &
import functools, http.server, os, sys
root, fixtures, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
class Files(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
        ".woff2": "font/woff2",
    }
    def do_GET(self):
        if self.path.startswith("/fixture/"):
            name = os.path.basename(self.path[len("/fixture/"):])
            path = os.path.join(fixtures, name)
            if not os.path.isfile(path):
                self.send_error(404)
                return
            data = open(path, "rb").read()
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        super().do_GET()
    def do_POST(self):
        if not self.path.startswith("/fixture/"):
            self.send_error(404)
            return
        name = os.path.basename(self.path[len("/fixture/"):])
        length = int(self.headers.get("Content-Length", "0"))
        data = self.rfile.read(length)
        with open(os.path.join(fixtures, name), "wb") as fh:
            fh.write(data)
        self.send_response(204)
        self.end_headers()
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
node check/bench-pictures.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$out" "${2:-}"
