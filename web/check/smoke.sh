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
# Optional: SMOKE_DOWNLOAD_DIST points to a build made with `--features smoke-download
# --public-url /download-check/` so the release dist/ stays free of test hooks while the
# download case still runs in the same Chromium session.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f dist/index.html ] || { echo "smoke: build first (trunk build)" >&2; exit 2; }
http_port="${SMOKE_HTTP_PORT:-8093}"
debug_port="${SMOKE_DEBUG_PORT:-9233}"
download_dist="${SMOKE_DOWNLOAD_DIST:-}"
shots="${1:-}"
[ -z "$shots" ] || mkdir -p "$shots"
work="$(mktemp -d)"
fixtures="$work/fixtures"
downloads="$work/downloads"
mkdir -p "$fixtures" "$downloads"

# Fixture files for step 16 (picker, avatar, and a sparse 105 MB file that takes no disk
# space and must never be read into memory).
python3 -I - "$fixtures" <<'EOF'
import base64, pathlib, sys
root = pathlib.Path(sys.argv[1])
(root / "hello.txt").write_bytes(b"hello from picker\n")
(root / "second.txt").write_bytes(b"second file\n")
# Minimal valid 1x1 RGBA PNG.
PNG_1X1 = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
)
(root / "avatar.png").write_bytes(PNG_1X1)
with open(root / "huge.bin", "wb") as f:
    f.truncate(105_000_000)
EOF

# `plain.test` is this same server under a name that is not localhost: a page on plain
# http there is not a secure context, so `navigator.clipboard` is missing (the copy check).
# dist/ as GitHub Pages serves it: static files, wasm as application/wasm. And for the
# frame check, /frame-check: a page of the same origin, without the page's content
# security policy, that puts the demo into a frame. Optional /download-check/ serves
# SMOKE_DOWNLOAD_DIST on the same port.
python3 -I - "$PWD/dist" "$http_port" "$download_dist" >/dev/null 2>&1 <<'EOF' &
import functools, http.server, os, posixpath, sys, urllib.parse
root, port, dl_root = sys.argv[1], int(sys.argv[2]), sys.argv[3]
FRAME = (b'<!doctype html><link rel="icon" href="data:,">'
         b'<iframe id="framed" src="/?demo" width="600" height="300"></iframe>')
class Files(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
        ".woff2": "font/woff2",
    }
    def translate_path(self, path):
        parsed = urllib.parse.urlsplit(path).path
        if dl_root and (parsed == "/download-check" or parsed.startswith("/download-check/")):
            rel = parsed[len("/download-check"):] or "/"
            rel = posixpath.normpath(urllib.parse.unquote(rel))
            words = [w for w in rel.split("/") if w and w not in (".", "..")]
            return os.path.join(dl_root, *words)
        return super().translate_path(path)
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
  --host-resolver-rules="MAP plain.test 127.0.0.1" \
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
download_url=""
[ -z "$download_dist" ] || download_url="http://127.0.0.1:$http_port/download-check/?demo"
SMOKE_FIXTURES="$fixtures" SMOKE_DOWNLOADS="$downloads" SMOKE_DOWNLOAD_URL="$download_url" \
  node check/smoke.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$shots" "${SMOKE_SESSION_URL:-}"
