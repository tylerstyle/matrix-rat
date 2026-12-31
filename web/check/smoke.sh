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
# Optional: SMOKE_DIST (default: dist) selects another built output directory, e.g. for
# the opt-in real-panic smoke build (`check/crash-panic.sh`, `--features test-crash-hook`).
# On a full run (no SMOKE_ONLY, no custom SMOKE_DIST, and SMOKE_SKIP_CRASH_HOOK unset),
# smoke.sh automatically builds `--features test-crash-hook` into a temp dir and runs
# `check/crash-panic.sh` at the end. SMOKE_ONLY=crash-note-panic alone (no custom
# SMOKE_DIST) does that hooked build and run only.
# Optional: SMOKE_PARALLEL=1 (full run only, ignored when SMOKE_ONLY or SMOKE_DIST is set)
# splits the suite into non-overlapping browser shards that share this build, each with its
# own Chromium and serve.py (isolated /__requests logs), running offline shards and the
# crash-panic build in parallel with the live homeserver shards.
set -euo pipefail
cd "$(dirname "$0")/.."
custom_dist="${SMOKE_DIST:-}"

# Disjoint full-run shards for SMOKE_PARALLEL=1 (verified against smoke.mjs in test_tools.py).
# Live parts that share the test homeserver's alice/bob accounts stay serialized in LIVE_MAIN;
# live parts that register their own throwaway accounts run alongside them in LIVE_PHONE.
SMOKE_SHARD_OFFLINE_A="plain,leftovers,demo,emoji-tap,gif-browser,touch,keybar,viewport,field"
SMOKE_SHARD_OFFLINE_B="kb,desktop-typing,listeners,framed,scheme,links,files,push,worker"
SMOKE_SHARD_LIVE_MAIN="doctor,session,leftovers-live,avatars,decode,playback,video-poster,send-memory,big-upload,download-memory,picture-metadata,video,emoji-web,voice,crash-note,browser-crash-safety,session-end"
SMOKE_SHARD_LIVE_PHONE="old-logins,olm-unwedge,wake,phone-live,new-chat,first-room,older-messages,held-keys"

# The part crash-note-panic needs the hooked build, which dist/ is not: asked for alone, it
# is built into a temp dir as at the end of a full run, and check/crash-panic.sh runs it
# (and this script again, with SMOKE_DIST set). In a list with other parts it would run
# against dist/ and fail in every step, so such a list is refused.
case ",${SMOKE_ONLY:-}," in
  ,crash-note-panic,) ;;
  *,crash-note-panic,*)
    if [ -z "$custom_dist" ]; then
      echo "smoke: crash-note-panic needs a build of its own: ask for it alone (SMOKE_ONLY=crash-note-panic)" >&2
      exit 2
    fi ;;
esac
if [ "${SMOKE_ONLY:-}" = crash-note-panic ] && [ -z "$custom_dist" ]; then
  crash_work="$(mktemp -d)"
  trap 'rm -rf "$crash_work"' EXIT
  trunk build --release --cargo-profile web --locked --features test-crash-hook --dist "$crash_work/dist-crash"
  SMOKE_DIST="$crash_work/dist-crash" check/crash-panic.sh "$@"
  exit 0
fi

dist_dir="${custom_dist:-dist}"
[ -f "$dist_dir/index.html" ] || { echo "smoke: build first (trunk build)" >&2; exit 2; }
dist_dir="$(cd "$dist_dir" && pwd)"
http_port="${SMOKE_HTTP_PORT:-8093}"
other_port="${SMOKE_OTHER_PORT:-8094}"
debug_port="${SMOKE_DEBUG_PORT:-9233}"
next="${SMOKE_NEXT:-}"
[ -z "$next" ] || [ -f "$next/sw.js" ] || { echo "smoke: SMOKE_NEXT has no build" >&2; exit 2; }
[ -z "$next" ] || next="$(cd "$next" && pwd)"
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
# The OAuth part (SMOKE_OAUTH_HOMESERVER, check/oauth-servers.sh) talks to two https origins
# on 127.0.0.1 with a self-signed certificate: only then are certificate errors ignored.
tls_flags=()
[ -z "${SMOKE_OAUTH_HOMESERVER:-}" ] || tls_flags=(--ignore-certificate-errors)

server=""
bg_pids=()
# Chromium's helpers may write to the profile for a moment after it ends; a failed rm
# must not turn the check's own result into a failure.
cleanup() {
  for pid in ${bg_pids[@]+"${bg_pids[@]}"} ${server:+"$server"}; do
    kill "$pid" 2>/dev/null || true
  done
  for pid in ${bg_pids[@]+"${bg_pids[@]}"} ${server:+"$server"}; do
    wait "$pid" 2>/dev/null || true
  done
  for _ in 1 2 3 4 5; do
    rm -rf "$work" 2>/dev/null && return 0
    sleep 0.5
  done
  echo "smoke: the temporary browser profile could not be removed" >&2
}
trap cleanup EXIT

wait_ready() {
  local port="$1"
  local hport="$2"
  local oport="$3"
  for _ in $(seq 100); do
    if node -e "fetch('http://127.0.0.1:$port/json/version').then(() => process.exit(0), () => process.exit(1))" &&
      node -e "fetch('http://127.0.0.1:$hport/').then(() => process.exit(0), () => process.exit(1))" &&
      node -e "fetch('http://127.0.0.1:$oport/').then(() => process.exit(0), () => process.exit(1))"; then
      return 0
    fi
    sleep 0.2
  done
  echo "smoke: browser ($port) or server ($hport/$oport) did not become ready" >&2
  return 1
}

if [ "${SMOKE_PARALLEL:-0}" = 1 ] && [ -z "${SMOKE_ONLY:-}" ] && [ -z "$custom_dist" ]; then
  shard_names=(offline-a offline-b live-main live-phone)
  shard_parts=("$SMOKE_SHARD_OFFLINE_A" "$SMOKE_SHARD_OFFLINE_B" "$SMOKE_SHARD_LIVE_MAIN" "$SMOKE_SHARD_LIVE_PHONE")
  shard_pids=()
  shard_logs=()
  shard_browsers=()
  shard_servers=()
  port_base=$(( (http_port > other_port ? http_port : other_port) + 1 ))
  shard_idx=0
  for i in "${!shard_names[@]}"; do
    sname="${shard_names[$i]}"
    sparts="${shard_parts[$i]}"
    sport=$((debug_port + shard_idx))
    if [ "$shard_idx" -eq 0 ]; then
      shttp="$http_port"
      sother="$other_port"
    else
      shttp=$((port_base + (shard_idx - 1) * 2))
      sother=$((port_base + (shard_idx - 1) * 2 + 1))
    fi
    shard_idx=$((shard_idx + 1))
    sprofile="$work/profile-$sname"
    sdown="$work/downloads-$sname"
    slog="$work/shard-$sname.log"
    mkdir -p "$sprofile" "$sdown"
    # Each shard gets its own serve.py so /__requests logs never mix across shards.
    python3 -I check/serve.py "$dist_dir" "$shttp" "$sother" "$next" >/dev/null 2>&1 &
    srvpid=$!
    bg_pids+=("$srvpid")
    shard_servers+=("$srvpid")
    chromium --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage "${tls_flags[@]}" \
      --use-fake-device-for-media-stream --use-fake-ui-for-media-stream \
      --host-resolver-rules="MAP plain.test 127.0.0.1" \
      --remote-debugging-address=127.0.0.1 --remote-debugging-port="$sport" \
      --user-data-dir="$sprofile" about:blank >/dev/null 2>&1 &
    bpid=$!
    bg_pids+=("$bpid")
    shard_browsers+=("$bpid")
    (
      began=$SECONDS
      wait_ready "$sport" "$shttp" "$sother"
      rc=0
      SMOKE_ONLY="$sparts" SMOKE_DIST="$dist_dir" SMOKE_NEXT="$next" \
        SMOKE_OTHER="http://127.0.0.1:$sother/" \
        SMOKE_FIXTURES="$fixtures" SMOKE_DOWNLOADS="$sdown" \
        node check/smoke.mjs "http://127.0.0.1:$shttp/" "$sport" "$shots" "${SMOKE_SESSION_URL:-}" ||
        rc=$?
      # The run takes as long as its slowest shard: what a new split has to be judged by.
      echo "shard $sname took $((SECONDS - began)) s"
      exit "$rc"
    ) >"$slog" 2>&1 &
    spid=$!
    bg_pids+=("$spid")
    shard_pids+=("$spid")
    shard_logs+=("$slog")
  done

  # Build the hooked crash-panic bundle in parallel with the shards (the crash-panic run
  # itself waits until the live shard finishes so it never contends on shared accounts).
  crash_build_pid=""
  crash_build_log="$work/crash-build.log"
  if [ -z "${SMOKE_SKIP_CRASH_HOOK:-}" ]; then
    trunk build --release --cargo-profile web --locked --features test-crash-hook \
      --dist "$work/dist-crash" >"$crash_build_log" 2>&1 &
    crash_build_pid=$!
    bg_pids+=("$crash_build_pid")
  fi

  overall=0
  total_pass=0
  total_fail=0
  for i in "${!shard_names[@]}"; do
    sname="${shard_names[$i]}"
    rc=0
    wait "${shard_pids[$i]}" || rc=$?
    kill "${shard_browsers[$i]}" "${shard_servers[$i]}" 2>/dev/null || true
    wait "${shard_browsers[$i]}" "${shard_servers[$i]}" 2>/dev/null || true
    echo "=== smoke shard: $sname (exit $rc) ==="
    cat "${shard_logs[$i]}"
    summary=$(grep -E '^[0-9]+ passed, [0-9]+ failed$' "${shard_logs[$i]}" | tail -n 1 || true)
    if [ -n "$summary" ]; then
      p=$(printf '%s' "$summary" | awk '{print $1}')
      f=$(printf '%s' "$summary" | awk '{print $3}')
      total_pass=$((total_pass + p))
      total_fail=$((total_fail + f))
    fi
    if [ "$rc" -ne 0 ]; then
      overall=1
    fi
  done
  echo "=== parallel shards total: $total_pass passed, $total_fail failed ==="

  if [ -n "$crash_build_pid" ]; then
    crc=0
    wait "$crash_build_pid" || crc=$?
    if [ "$crc" -ne 0 ]; then
      echo "=== crash-panic build failed (exit $crc) ===" >&2
      cat "$crash_build_log" >&2
      overall=1
    else
      SMOKE_DIST="$work/dist-crash" check/crash-panic.sh ${shots:+"$shots"} || overall=1
    fi
  fi
  exit "$overall"
fi

# dist/ as GitHub Pages serves it, and the addresses of the checks (check/serve.py): the
# frame check, a page outside the worker's files, the homeserver's stand-in, another
# origin, and the next build.
python3 -I check/serve.py "$dist_dir" "$http_port" "$other_port" "$next" >/dev/null 2>&1 &
server=$!

chromium --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage "${tls_flags[@]}" \
  --use-fake-device-for-media-stream --use-fake-ui-for-media-stream \
  --host-resolver-rules="MAP plain.test 127.0.0.1" \
  --remote-debugging-address=127.0.0.1 --remote-debugging-port="$debug_port" \
  --user-data-dir="$work/profile" about:blank >/dev/null 2>&1 &
browser=$!
bg_pids+=("$browser")

wait_ready "$debug_port" "$http_port" "$other_port"
SMOKE_DIST="$dist_dir" SMOKE_NEXT="$next" SMOKE_OTHER="http://127.0.0.1:$other_port/" \
  SMOKE_FIXTURES="$fixtures" SMOKE_DOWNLOADS="$downloads" \
  node check/smoke.mjs "http://127.0.0.1:$http_port/" "$debug_port" "$shots" "${SMOKE_SESSION_URL:-}"

# Full runs also verify the real Wasm panic hook end-to-end against an isolated
# `--features test-crash-hook` build inside `$work` (cleaned up on exit) and check that
# `tools/check_dist.py` refuses it as a release artifact.
if [ -z "${SMOKE_ONLY:-}" ] && [ -z "$custom_dist" ] && [ -z "${SMOKE_SKIP_CRASH_HOOK:-}" ]; then
  kill "$browser" "$server" 2>/dev/null || true
  wait "$browser" "$server" 2>/dev/null || true
  trunk build --release --cargo-profile web --locked --features test-crash-hook --dist "$work/dist-crash"
  SMOKE_DIST="$work/dist-crash" check/crash-panic.sh ${shots:+"$shots"}
fi
