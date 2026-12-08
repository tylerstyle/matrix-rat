#!/usr/bin/env bash
# Runs a throwaway local Matrix homeserver (continuwuity or tuwunel) for testing, on
# http://127.0.0.1:6167 (or MATRIX_RAT_DEV_PORT) with server name "localhost".
#
# Usage:
#   scripts/dev-homeserver.sh                # continuwuity (default; data in target/dev-homeserver)
#   scripts/dev-homeserver.sh continuwuity   # continuwuity (data in target/dev-homeserver)
#   scripts/dev-homeserver.sh tuwunel        # tuwunel (data in target/dev-homeserver-tuwunel)
#   scripts/dev-homeserver.sh tuwunel-2.1    # tuwunel 2.1 from nixos-26.11, before this host's
#                                            # channel has it (data in target/dev-homeserver-tuwunel-2.1)
#
# MATRIX_RAT_HOMESERVER selects the server when no argument is given. Each server keeps
# its own RocksDB directory so one-way schema migrations never collide (2.1 migrates a
# 2.0 database for good, so the two never share one); all can be deleted at any time.
# Registration needs the token "devtoken".
set -euo pipefail
cd "$(dirname "$0")/.."
server="${1:-${MATRIX_RAT_HOMESERVER:-continuwuity}}"
port="${MATRIX_RAT_DEV_PORT:-6167}"
# The package set: the host's channel, unless a server needs a newer one.
nixpkgs=()

case "$server" in
  continuwuity)
    dir="$PWD/target/dev-homeserver"
    pkg="matrix-continuwuity"
    bin="conduwuit"
    ;;
  tuwunel)
    dir="$PWD/target/dev-homeserver-tuwunel"
    pkg="matrix-tuwunel"
    bin="tuwunel"
    ;;
  tuwunel-2.1)
    # The user's server follows nixpkgs; nixos-26.11 has 2.1.0 (checked 2026-12-08).
    dir="$PWD/target/dev-homeserver-tuwunel-2.1"
    pkg="matrix-tuwunel"
    bin="tuwunel"
    nixpkgs=(-I nixpkgs=channel:nixos-26.11)
    ;;
  *)
    echo "usage: $(basename "$0") [continuwuity|tuwunel|tuwunel-2.1]" >&2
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

cmd=$(printf '%q -c %q' "$bin" "$dir/config.toml")
exec nix-shell "${nixpkgs[@]}" -p "$pkg" --run "$cmd"
