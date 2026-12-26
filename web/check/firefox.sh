#!/usr/bin/env bash
# The round in Firefox (check/firefox.mjs): the main flows of the built page in playwright's
# Firefox, from outside, against a test homeserver. The other suite (check/smoke.sh) speaks
# Chrome's own protocol and runs in Chromium only.
#
#   nix-shell --run 'trunk build --release --cargo-profile web'
#   nix-shell check/firefox.nix --run 'check/firefox.sh dist 6167'
#
#   check/firefox.sh <dist> <homeserver port> [--only part,part] [--browser firefox|chromium]
#                    [--shots folder] [--port n] [--console]
#
# <dist> is a built page: trunk's dist/, or an unpacked release archive. The homeserver is
# scripts/dev-homeserver.sh on 127.0.0.1 with its registration token. The page is served on
# 127.0.0.1:<port> (8391), its accounts and rooms are made for the run. The script starts a
# screen that nobody sees, its keyboard layouts and a silent sound server by itself.
#
# The parts, in this order: start chat box keys accents mouse paste pictures media record tabs
# offline away drafts logout verify together. `keys`, `accents` and `paste` press real keys, through
# the window system and the browser's own input method.
#
# One line per check ("ok <part>: …", "FAILED <part>: …", "not run <part>: …"), the number of
# each at the end, exit code 1 if one failed. A check that fails here is run once more with
# `--browser chromium` to tell the app from the browser.
set -euo pipefail
cd "$(dirname "$0")/.."
# Nothing of the desktop that the script is started from.
unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY PULSE_SERVER
if [ -z "${PLAYWRIGHT:-}" ]; then
  echo "firefox: start it in its shell: nix-shell check/firefox.nix --run 'check/firefox.sh …'" >&2
  exit 2
fi
exec node check/firefox.mjs "$@"
