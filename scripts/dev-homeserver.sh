#!/usr/bin/env bash
# Runs a throwaway local Matrix homeserver (continuwuity or tuwunel) for testing, on
# http://127.0.0.1:6167 (or MATRIX_RAT_DEV_PORT) with server name "localhost".
#
# Usage:
#   scripts/dev-homeserver.sh                # continuwuity (default; data in target/dev-homeserver)
#   scripts/dev-homeserver.sh continuwuity   # continuwuity (data in target/dev-homeserver)
#   scripts/dev-homeserver.sh tuwunel        # tuwunel 2.1 from host nixpkgs (data in target/dev-homeserver-tuwunel-2.1)
#   scripts/dev-homeserver.sh tuwunel-2.1    # alias for tuwunel (same 2.1 data folder)
#   scripts/dev-homeserver.sh tuwunel-oidc   # tuwunel 2.1 with its own login server (OAuth): login by the browser
#                                            # and by QR code (data in target/dev-homeserver-tuwunel-oidc)
#   scripts/dev-homeserver.sh continuwuity-oauth
#                                            # continuwuity, its own login server reachable: the same logins
#                                            # (data in target/dev-homeserver-continuwuity-oauth)
#
# MATRIX_RAT_HOMESERVER selects the server when no argument is given. Each server keeps
# its own RocksDB directory so one-way schema migrations never collide (Tuwunel 2.1 keeps
# `target/dev-homeserver-tuwunel-2.1` so an older 2.0 `target/dev-homeserver-tuwunel`
# folder is never migrated silently); all can be deleted at any time.
# Registration needs the token "devtoken".
set -euo pipefail
cd "$(dirname "$0")/.."
server="${1:-${MATRIX_RAT_HOMESERVER:-continuwuity}}"
port="${MATRIX_RAT_DEV_PORT:-6167}"

case "$server" in
  continuwuity)
    dir="$PWD/target/dev-homeserver"
    pkg="matrix-continuwuity"
    bin="conduwuit"
    ;;
  continuwuity-oauth)
    # The same server, which always offers OAuth, but by default at https://localhost/,
    # where nothing answers. In a folder of its own, like Tuwunel's below.
    dir="$PWD/target/dev-homeserver-continuwuity-oauth"
    pkg="matrix-continuwuity"
    bin="conduwuit"
    ;;
  tuwunel|tuwunel-2.1)
    # Host nixpkgs ships Tuwunel 2.1; keep the 2.1 data folder for both names so an
    # older 2.0 `target/dev-homeserver-tuwunel` directory is never migrated one-way.
    dir="$PWD/target/dev-homeserver-tuwunel-2.1"
    pkg="matrix-tuwunel"
    bin="tuwunel"
    ;;
  tuwunel-oidc)
    # The same server, set up to offer OAuth. In a folder of its own: with OAuth it
    # announces other ways to log in, which the other suites do not expect.
    dir="$PWD/target/dev-homeserver-tuwunel-oidc"
    pkg="matrix-tuwunel"
    bin="tuwunel"
    ;;
  *)
    echo "usage: $(basename "$0") [continuwuity|continuwuity-oauth|tuwunel|tuwunel-2.1|tuwunel-oidc]" >&2
    exit 2
    ;;
esac

mkdir -p "$dir/db"
cat > "$dir/config.toml" <<CONF
[global]
server_name = "localhost"
database_path = "$dir/db"
address = "127.0.0.1"
port = $port
allow_registration = true
registration_token = "devtoken"
allow_federation = false
trusted_servers = []
new_user_displayname_suffix = ""
log = "warn"
CONF

# Uploads up to 100 MiB (by default Continuwuity takes 20 MiB, Tuwunel 2.1 24 MiB), what
# the browser sends of one file at most: its big-upload checks send a 70 MB one. The key
# is in [global] on Continuwuity and in [global.http] on Tuwunel 2.1.
upload_limit=104857600
if [ "$bin" = "tuwunel" ]; then
  cat >> "$dir/config.toml" <<CONF

[global.http]
max_request_size = $upload_limit
CONF
else
  # Still in [global]: nothing but that table is written above.
  echo "max_request_size = $upload_limit" >> "$dir/config.toml"
fi

if [ "$bin" = "tuwunel" ]; then
  # Tuwunel 2.x enforces Synapse-style per-account login rate limits by default
  # (burst 5, then ~1 per 5.5 min), which trips repeated logins in the test suite.
  cat >> "$dir/config.toml" <<'CONF'

[global.rate_limiting.login.account]
per_second = 0
burst_count = 0

[global.rate_limiting.login.address]
per_second = 0
burst_count = 0

[global.rate_limiting.login.failed]
per_second = 0
burst_count = 0
CONF
fi

if [ "$server" = "continuwuity-oauth" ]; then
  # Two devices that wait for each other ask once a second each, and its default is 30
  # requests a minute for all of an address: a few codes in a row end with a 429.
  echo "unauthenticated_request_ratelimit = 100000" >> "$dir/config.toml"
  # The address its login server gives out: one that browsers and clients reach it by.
  cat >> "$dir/config.toml" <<CONF

[global.well_known]
client = "http://localhost:$port"
CONF
fi

if [ "$server" = "tuwunel-oidc" ]; then
  # Its login server needs an address that browsers and clients reach it by, and offers
  # the login by QR code (the device code grant and the rendezvous, MSC4388) with it.
  # Its limits have settings of their own; a test run logs in many times a minute.
  # MATRIX_RAT_DEV_RENDEZVOUS says how a new device, which is not logged in yet, can meet
  # the other one when it is the one that shows the code: `open` (the default here) as
  # MSC4388 has it; `tuwunel` as Tuwunel does unless told otherwise, only in the older way
  # (MSC4108); `off` not at all, so there is no login by a code.
  case "${MATRIX_RAT_DEV_RENDEZVOUS:-open}" in
    open) rendezvous="authenticated_only = false" ;;
    tuwunel) rendezvous="authenticated_only = true" ;;
    off) rendezvous="enable = false" ;;
    *)
      echo "MATRIX_RAT_DEV_RENDEZVOUS is open, tuwunel or off" >&2
      exit 2
      ;;
  esac
  cat >> "$dir/config.toml" <<CONF

[global.well_known]
client = "http://localhost:$port"

[global.authentication.oidc]
native_auth = true
rc_per_second = 1000
rc_burst_count = 1000

[global.rendezvous]
$rendezvous
rc_per_second = 1000
rc_burst_count = 1000
CONF
fi

export MATRIX_RAT_DEV_BIN="$bin"
export MATRIX_RAT_DEV_PORT="$port"
export MATRIX_RAT_DEV_DIR="$dir"
exec nix-shell -p "$pkg" --run '
  ver=$("$MATRIX_RAT_DEV_BIN" --version 2>/dev/null || printf "%s" "$MATRIX_RAT_DEV_BIN")
  printf "dev-homeserver: %s on 127.0.0.1:%s (data: %s)\n" "$ver" "$MATRIX_RAT_DEV_PORT" "$MATRIX_RAT_DEV_DIR"
  exec "$MATRIX_RAT_DEV_BIN" -c "$MATRIX_RAT_DEV_DIR/config.toml"
'
