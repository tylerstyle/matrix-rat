#!/usr/bin/env bash
# Throwaway servers for the headless OAuth check (check/smoke.sh, part "oauth"): Synapse
# delegating its logins to the Matrix Authentication Service (MAS), as matrix.org does.
# Both on 127.0.0.1 only, each on its own https origin with one self-signed certificate
# (the page's content security policy allows https: only; Chromium is started with
# --ignore-certificate-errors for this check), plus plain-http listeners on 127.0.0.1 for
# the two servers' own calls to each other. One test account: oauthuser.
#
#   nix-shell -p postgresql matrix-synapse matrix-authentication-service openssl \
#     'python3.withPackages (p: [ p.pyyaml ])' --run 'check/oauth-servers.sh <dir>'
#
# Runs in the foreground until stopped (Ctrl-C or SIGTERM), then stops all three and
# deletes <dir>. Prints "oauth servers ready" once both answer. Test data only.
#
# Ports (127.0.0.1): 8448 Synapse (https, the homeserver the page logs in to), 8008
# Synapse (http, for MAS), 8443 MAS (https, the account service the page is sent to),
# 8081 MAS (http, for Synapse).
set -euo pipefail
dir="${1:?usage: oauth-servers.sh <empty work dir>}"
mkdir -p "$dir"
dir="$(cd "$dir" && pwd)"
[ -z "$(ls -A "$dir")" ] || { echo "oauth-servers: $dir is not empty" >&2; exit 2; }
cd "$dir"

pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  pg_ctl -D "$dir/pg" -m fast stop >/dev/null 2>&1 || true
  cd / && rm -rf "$dir"
}
trap cleanup EXIT
trap 'exit 0' INT TERM

openssl req -x509 -newkey rsa:2048 -nodes -keyout tls.key -out tls.crt -days 2 \
  -subj "/CN=127.0.0.1" -addext "subjectAltName=IP:127.0.0.1,DNS:localhost" 2>/dev/null

initdb -D pg -U mas --auth=trust >/dev/null
pg_ctl -D pg -o "-k $dir -c listen_addresses=''" -l pg.log -w start >/dev/null
createdb -h "$dir" -U mas mas

shared="$(openssl rand -hex 32)"
mas-cli config generate > mas-generated.yaml 2>/dev/null
SHARED="$shared" DIR="$dir" python3 -I - <<'EOF'
import os, yaml
d, shared = os.environ["DIR"], os.environ["SHARED"]
cfg = yaml.safe_load(open(f"{d}/mas-generated.yaml"))
web = ["discovery", "human", "oauth", "compat", "graphql", "assets"]
cfg["http"] = {
    "public_base": "https://127.0.0.1:8443/",
    "issuer": "https://127.0.0.1:8443/",
    "trusted_proxies": ["127.0.0.1/8"],
    "listeners": [
        {"name": "web", "resources": [{"name": n} for n in web],
         "binds": [{"address": "127.0.0.1:8443"}],
         "tls": {"certificate_file": f"{d}/tls.crt", "key_file": f"{d}/tls.key"}},
        {"name": "internal", "resources": [{"name": n} for n in ["health", "discovery", "oauth"]],
         "binds": [{"address": "127.0.0.1:8081"}]},
    ],
}
cfg["database"]["uri"] = f"postgresql:///mas?host={d}&user=mas"
cfg["matrix"] = {"kind": "synapse", "homeserver": "localhost",
                 "endpoint": "http://127.0.0.1:8008/", "secret": shared}
# The page is served from http://127.0.0.1:<port>/ by the check: a web client on a
# loopback address, which MAS's default policy refuses (https only, client_uri's host).
cfg["policy"] = {"data": {"client_registration": {
    "allow_insecure_uris": True, "allow_host_mismatch": True, "allow_missing_contacts": True}}}
cfg["passwords"]["minimum_complexity"] = 0
yaml.safe_dump(cfg, open(f"{d}/mas.yaml", "w"))

hs = {
    "server_name": "localhost",
    "pid_file": f"{d}/synapse.pid",
    "public_baseurl": "https://127.0.0.1:8448/",
    "listeners": [
        {"port": 8448, "bind_addresses": ["127.0.0.1"], "type": "http", "tls": True,
         "resources": [{"names": ["client"], "compress": False}]},
        {"port": 8008, "bind_addresses": ["127.0.0.1"], "type": "http", "tls": False,
         "resources": [{"names": ["client"], "compress": False}]},
    ],
    "tls_certificate_path": f"{d}/tls.crt",
    "tls_private_key_path": f"{d}/tls.key",
    "database": {"name": "sqlite3", "args": {"database": f"{d}/synapse.db"}},
    "media_store_path": f"{d}/media",
    "signing_key_path": f"{d}/signing.key",
    "report_stats": False,
    "trusted_key_servers": [],
    "suppress_key_server_warning": True,
    "macaroon_secret_key": os.urandom(32).hex(),
    "form_secret": os.urandom(32).hex(),
    "matrix_authentication_service": {
        "enabled": True, "endpoint": "http://127.0.0.1:8081/", "secret": shared},
    "rc_message": {"per_second": 1000, "burst_count": 1000},
    "rc_login": {"address": {"per_second": 1000, "burst_count": 1000},
                 "account": {"per_second": 1000, "burst_count": 1000}},
}
yaml.safe_dump(hs, open(f"{d}/homeserver.yaml", "w"))
EOF
rm mas-generated.yaml

synapse_homeserver -c homeserver.yaml --generate-keys >/dev/null 2>&1
synapse_homeserver -c homeserver.yaml > synapse.log 2>&1 &
pids+=("$!")
mas-cli server -c mas.yaml > mas.log 2>&1 &
pids+=("$!")

up() { curl -sfk -o /dev/null --max-time 2 "$1"; }
for _ in $(seq 1 120); do
  if up https://127.0.0.1:8448/_matrix/client/versions && up https://127.0.0.1:8443/.well-known/openid-configuration; then
    break
  fi
  sleep 1
done
up https://127.0.0.1:8448/_matrix/client/v1/auth_metadata || {
  echo "oauth-servers: Synapse does not delegate to MAS" >&2
  tail -n 20 synapse.log mas.log >&2
  exit 1
}
mas-cli manage register-user -c mas.yaml --yes --ignore-password-complexity \
  --password oauthpass oauthuser >/dev/null 2>&1
echo "oauth servers ready"
wait -n "${pids[@]}"
echo "oauth-servers: a server stopped" >&2
tail -n 20 synapse.log mas.log >&2
exit 1
