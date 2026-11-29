#!/usr/bin/env bash
# A first headless look at the page (step 10): serves dist/ (after `trunk build`), starts
# a headless Chromium of its own and drives it over the DevTools protocol
# (check/smoke.mjs): the demo is drawn, a key and a click reach the app, a resize draws
# the grid again, the title, the colour scheme, the frame check, the page without ?demo
# (the login screen, answers of a login by the browser); the service worker (step 17):
# what the build wrote into it, registration, an offline start, what it leaves alone, and
# with SMOKE_NEXT an update to a second build. Step 12's headless check grows from it.
#
#   nix-shell --run 'trunk build --release --cargo-profile web'
#   nix-shell --run 'check/smoke.sh [screenshot dir]'
#
# The session (step 11: login, reload, an offline start, soft logout, logout on the dev
# homeserver's test account) with SMOKE_SESSION_URL: the page as `trunk serve` serves it,
# with its proxy to the dev homeserver (web/Trunk.toml), e.g.
# SMOKE_SESSION_URL=http://127.0.0.1:8080/.
#
# The update from one build to the next: a second build of another version
# (check/next-build.sh), served at the same address once the first one runs.
#
#   nix-shell --run 'check/next-build.sh /tmp/next'
#   nix-shell --run 'SMOKE_NEXT=/tmp/next check/smoke.sh [screenshot dir]'
#
# Ports: SMOKE_HTTP_PORT (8093), SMOKE_OTHER_PORT (8094, another origin) and
# SMOKE_DEBUG_PORT (9233), on 127.0.0.1 only.
# Optional: SMOKE_OAUTH_HOMESERVER=https://127.0.0.1:8448 runs the OAuth login against
# check/oauth-servers.sh (Synapse + MAS, started separately), e.g. with SMOKE_ONLY=oauth.
# Optional: SMOKE_DOWNLOAD_DIST points to a build made with `--features smoke-download
# --public-url /download-check/` so the release dist/ stays free of test hooks while the
# download case still runs in the same Chromium session.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f dist/index.html ] || { echo "smoke: build first (trunk build)" >&2; exit 2; }
http_port="${SMOKE_HTTP_PORT:-8093}"
other_port="${SMOKE_OTHER_PORT:-8094}"
debug_port="${SMOKE_DEBUG_PORT:-9233}"
next="${SMOKE_NEXT:-}"
[ -z "$next" ] || [ -f "$next/sw.js" ] || { echo "smoke: SMOKE_NEXT has no build" >&2; exit 2; }
[ -z "$next" ] || next="$(cd "$next" && pwd)"
download_dist="${SMOKE_DOWNLOAD_DIST:-}"
[ -z "$download_dist" ] || [ -f "$download_dist/index.html" ] || { echo "smoke: SMOKE_DOWNLOAD_DIST has no build" >&2; exit 2; }
[ -z "$download_dist" ] || download_dist="$(cd "$download_dist" && pwd)"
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

# dist/ as GitHub Pages serves it, and the addresses of the checks (check/serve.py): the
# frame check, a page outside the worker's files, the homeserver's stand-in, another
# origin, the next build, and /download-check/ (SMOKE_DOWNLOAD_DIST).
python3 -I check/serve.py "$PWD/dist" "$http_port" "$other_port" "$next" "$download_dist" >/dev/null 2>&1 &
server=$!

# `plain.test` is this same server under a name that is not localhost: a page on plain
# http there is not a secure context, so `navigator.clipboard` is missing (the copy check).
# The OAuth part (SMOKE_OAUTH_HOMESERVER, check/oauth-servers.sh) talks to two https origins
# on 127.0.0.1 with a self-signed certificate: only then are certificate errors ignored.
tls_flags=()
[ -z "${SMOKE_OAUTH_HOMESERVER:-}" ] || tls_flags=(--ignore-certificate-errors)
chromium --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage "${tls_flags[@]}" \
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
SMOKE_DIST="$PWD/dist" SMOKE_NEXT="$next" SMOKE_OTHER="http://127.0.0.1:$other_port/" \
  SMOKE_FIXTURES="$fixtures" SMOKE_DOWNLOADS="$downloads" SMOKE_DOWNLOAD_URL="$download_url" \
  node check/smoke.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$shots" "${SMOKE_SESSION_URL:-}"
