#!/usr/bin/env bash
# Tidies the accounts of the local test homeserver (scripts/dev-homeserver.sh) before a
# run of the server-backed tests: every test logs in as a new device and several create
# rooms, and neither goes away by itself. Hundreds of stale devices make every encrypted
# message slow to send, and the tests begin to time out.
#
# Removes all devices of the test users except the one this script logs in with (which
# it logs out at the end), leaves and forgets every room that is not the shared
# "Test Lounge", and turns down every invitation still waiting (a run of the agent's
# server test leaves one; piled up, they push the lounge off the first screen of the
# browser's checks). On a new server (a fresh data folder) it first registers the test users
# the tests log in as (alice and bob, with the registration token) and makes the shared
# "Test Lounge" (a public room of alice's that bob joins), which some tests wait for.
# It also takes away their key backup and secret storage (recovery), as a new server has
# neither: one run that set them up (an Enter on the app's offer to) would otherwise make
# every later start of the app ask for a recovery key that no test has.
# Only ever point this at the throwaway test server.
set -euo pipefail
hs=${MATRIX_RAT_TEST_HOMESERVER:-http://127.0.0.1:6167}
case "$hs" in
  http://127.0.0.1:*|http://localhost:*) ;;
  *) echo "refusing to clean $hs: not a local test server" >&2; exit 1 ;;
esac
python3 - "$hs" <<'PY'
import json, os, sys, urllib.parse, urllib.request, urllib.error

hs = sys.argv[1]
# From the environment, not the command line: a token of one's own stays out of `ps`.
reg_token = os.environ.get("MATRIX_RAT_TEST_REG_TOKEN", "devtoken")

def q(room):
    """A room id as one part of a path."""
    return urllib.parse.quote(room, safe="")

def call(method, path, token=None, body=None):
    request = urllib.request.Request(hs + path, method=method,
        data=None if body is None else json.dumps(body).encode())
    request.add_header("Content-Type", "application/json")
    if token:
        request.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(request, timeout=60) as answer:
            return answer.status, json.load(answer)
    except urllib.error.HTTPError as err:
        try:
            return err.code, json.load(err)
        except Exception:
            return err.code, {}

def register(user, password):
    """Registers `user` with the registration token; True when the account is new."""
    body = {"username": user, "password": password, "inhibit_login": True}
    status, answer = call("POST", "/_matrix/client/v3/register", body=body)
    if status == 401 and "session" in answer:
        body["auth"] = {"type": "m.login.registration_token", "token": reg_token,
                        "session": answer["session"]}
        status, answer = call("POST", "/_matrix/client/v3/register", body=body)
    return status == 200

lounge = None  # Alice's Test Lounge, the one both are in, once she has (or made) it.

for user in ("alice", "bob"):
    password = user + "pass"
    ident = {"type": "m.id.user", "user": user}
    login_body = {"type": "m.login.password", "identifier": ident, "password": password,
                  "initial_device_display_name": "test server cleanup"}
    status, login = call("POST", "/_matrix/client/v3/login", body=login_body)
    # A new server knows no test users yet: the tests expect these two (Continuwuity
    # says 404 for an unknown account, Tuwunel 403).
    if status in (403, 404):
        if register(user, password):
            print(f"{user}: registered")
            status, login = call("POST", "/_matrix/client/v3/login", body=login_body)
        else:
            print(f"{user}: could not register: a new Continuwuity takes the configured "
                  "token only after its first account, made with the one-time token it "
                  "printed at start")
    if status != 200:
        print(f"{user}: could not log in ({status})")
        continue
    token, own = login["access_token"], login["device_id"]

    _, listed = call("GET", "/_matrix/client/v3/devices", token)
    stale = [d["device_id"] for d in listed.get("devices", []) if d["device_id"] != own]
    removed = 0
    for at in range(0, len(stale), 100):
        batch = stale[at:at + 100]
        status, answer = call("POST", "/_matrix/client/v3/delete_devices", token,
            {"devices": batch})
        if status == 401 and "session" in answer:
            status, answer = call("POST", "/_matrix/client/v3/delete_devices", token,
                {"devices": batch, "auth": {"type": "m.login.password",
                 "identifier": ident, "password": password,
                 "session": answer["session"]}})
        if status == 200:
            removed += len(batch)

    _, joined = call("GET", "/_matrix/client/v3/joined_rooms", token)
    left = 0
    rooms = joined.get("joined_rooms", [])
    names = {room: call("GET", f"/_matrix/client/v3/rooms/{q(room)}/state/m.room.name",
                        token)[1].get("name") for room in rooms}
    if user == "alice":
        lounge = next((room for room in rooms if names[room] == "Test Lounge"), None)
        if lounge is None:
            # Public, so bob joins it below (he may not be registered yet to be invited).
            status, made = call("POST", "/_matrix/client/v3/createRoom", token,
                {"name": "Test Lounge", "preset": "public_chat"})
            if status == 200:
                lounge = made["room_id"]
                print("alice: made the Test Lounge")
    elif lounge is not None and lounge not in rooms:
        status, _ = call("POST", f"/_matrix/client/v3/join/{q(lounge)}", token, {})
        print("bob: joined the Test Lounge" if status == 200 else
              f"bob: could not join the Test Lounge ({status})")
    for room in rooms:
        # Alice's lounge stays (any room so named, if she has none); others named so go.
        if room == lounge or (lounge is None and names[room] == "Test Lounge"):
            continue
        # Not every room may be left (a new Tuwunel's admin room, for its first user).
        status, _ = call("POST", f"/_matrix/client/v3/rooms/{q(room)}/leave", token, {})
        if status == 200:
            call("POST", f"/_matrix/client/v3/rooms/{q(room)}/forget", token, {})
            left += 1

    # Key backup and secret storage: each backup version goes (the server names the
    # newest; a few at most). Account data cannot be deleted, so the default key of the
    # secret storage is overwritten with an empty one, which the Matrix SDK takes for no
    # secret storage. The cross-signing identity stays: no request takes it away.
    backups = 0
    for _ in range(10):
        status, backup = call("GET", "/_matrix/client/v3/room_keys/version", token)
        version = backup.get("version") if status == 200 else None
        if not isinstance(version, str):
            break
        status, _ = call("DELETE", f"/_matrix/client/v3/room_keys/version/{q(version)}", token)
        if status != 200:
            print(f"{user}: could not remove a key backup ({status})")
            break
        backups += 1
    default_key = f"/_matrix/client/v3/user/{q(login['user_id'])}/account_data/m.secret_storage.default_key"
    status, current = call("GET", default_key, token)
    storage = status == 200 and bool(current)
    if storage:
        status, _ = call("PUT", default_key, token, {})
        storage = status == 200
        if not storage:
            print(f"{user}: could not reset the secret storage ({status})")

    # Invitations still waiting: a minimal sync names them (no timeline, no state), and
    # leaving one turns it down. Several syncs at most, as a big pile may come in parts.
    declined = 0
    no_events = {"limit": 0}
    sync_filter = json.dumps({"presence": {"types": []}, "account_data": {"types": []},
        "room": {"timeline": no_events, "state": {"types": []}, "ephemeral": {"types": []},
                 "account_data": {"types": []}, "include_leave": False}})
    for _ in range(5):
        status, synced = call("GET", "/_matrix/client/v3/sync?timeout=0&filter="
                              + urllib.parse.quote(sync_filter, safe=""), token)
        # A server may send null for a part it has nothing in.
        rooms = (synced.get("rooms") or {}) if status == 200 and isinstance(synced, dict) else {}
        invited = [room for room in (rooms.get("invite") or {}) if room != lounge]
        if not invited:
            break
        turned_down = 0
        for room in invited:
            status, _ = call("POST", f"/_matrix/client/v3/rooms/{q(room)}/leave", token, {})
            if status == 200:
                call("POST", f"/_matrix/client/v3/rooms/{q(room)}/forget", token, {})
                turned_down += 1
        declined += turned_down
        if turned_down == 0:
            break

    call("POST", "/_matrix/client/v3/logout", token, {})
    print(f"{user}: removed {removed} of {len(stale)} stale devices, left {left} rooms, "
          f"turned down {declined} invitation(s), "
          f"removed {backups} key backup(s){', reset the secret storage' if storage else ''}")
PY
