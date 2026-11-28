#!/usr/bin/env bash
# A first headless look at the page (step 10): serves dist/ (after `trunk build`), starts
# a headless Chromium of its own and drives it over the DevTools protocol
# (check/smoke.mjs): the demo is drawn, a key and a click reach the app, a resize draws
# the grid again, the title, the colour scheme, the frame check, the page without ?demo
# (the login screen, answers of a login by the browser). Step 12's headless check grows
# from it.
#
#   nix-shell --run 'trunk build --release --cargo-profile web'
#   nix-shell --run 'check/smoke.sh [screenshot dir]'
#
# The session (step 11: login, reload, soft logout, logout on the dev homeserver's test
# account) with SMOKE_SESSION_URL: the page as `trunk serve` serves it, with its proxy to
# the dev homeserver (web/Trunk.toml), e.g. SMOKE_SESSION_URL=http://127.0.0.1:8080/.
#
# Ports: SMOKE_HTTP_PORT (8093) and SMOKE_DEBUG_PORT (9233), on 127.0.0.1 only.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f dist/index.html ] || { echo "smoke: build first (trunk build)" >&2; exit 2; }
http_port="${SMOKE_HTTP_PORT:-8093}"
debug_port="${SMOKE_DEBUG_PORT:-9233}"
shots="${1:-}"
[ -z "$shots" ] || mkdir -p "$shots"
work="$(mktemp -d)"

# dist/ as GitHub Pages serves it: static files, wasm as application/wasm. And for the
# frame check, /frame-check: a page of the same origin, without the page's content
# security policy, that puts the demo into a frame.
python3 -I - "$PWD/dist" "$http_port" >/dev/null 2>&1 <<'EOF' &
import functools, http.server, sys
root, port = sys.argv[1], int(sys.argv[2])
FRAME = (b'<!doctype html><link rel="icon" href="data:,">'
         b'<iframe id="framed" src="/?demo" width="600" height="300"></iframe>')
class Files(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
        ".woff2": "font/woff2",
    }
    def do_GET(self):
        if self.path != "/frame-check":
            return super().do_GET()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(FRAME)))
        self.end_headers()
        self.wfile.write(FRAME)
http.server.ThreadingHTTPServer(
    ("127.0.0.1", port), functools.partial(Files, directory=root)
).serve_forever()
EOF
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
node check/smoke.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$shots" "${SMOKE_SESSION_URL:-}"
