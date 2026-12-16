# For agents and scripts

Scripts and coding agents on your machine can write into a Matrix room and read what you answer, so an agent can ask you a question while you are away from the terminal. One process stays connected (`matrix-rat serve`); small commands talk to it over a private local socket.

---

## Commands

| Command | Does |
|---|---|
| `matrix-rat serve` | Runs the Matrix side without the screen on a profile that is already logged in, listening on a private socket. Stays in sync until `SIGTERM`, `SIGHUP`, or `Ctrl-C`. |
| `matrix-rat rooms` | Prints the rooms the account is in (`id`, `name`, `encrypted`, `direct`). |
| `matrix-rat send --room R TEXT…` | Sends a message (Markdown). A single `-` reads the text from stdin. Prints `{"event_id":"$…"}`. |
| `matrix-rat read --room R [--limit N] [--from @user:server]…` | Prints the latest messages (20 by default, 100 at most), oldest first. With `--from`: only what counts as that user's. |
| `matrix-rat listen --room R [--from @user:server]…` | Stays connected and prints messages as they arrive. With `--from`: only what counts as that user's. |
| `matrix-rat mcp --room R [--name N] [--from @user:server]…` | An MCP server for one agent, bound to one room. Without `--name`, reads the agent's name from `MATRIX_RAT_AGENT_NAME`. |

All commands accept `--profile`, and all except `serve` require a running `serve` on that profile. `R` is a room ID (`!…`), its exact name, or its address (`#…`); an ambiguous name or address is refused, while a room ID is always unambiguous. `--from` may be repeated once per account of the same person (`--from @you:example.org --from @you:example.com`); each account is verified on its own, and duplicates are refused. Options go before the text of `send`: everything after its first positional word is text.

### Output format and exit codes

Output is one JSON object per line:

```json
{"event_id":"$abc","sender":"@you:example.org","sender_name":"You","timestamp_ms":1763300000000,"kind":"text","body":"yes, merge it","edited":false,"own":false,"verified":true}
```

- `kind` is `text`, `notice`, `emote`, `image`, `file`, `video`, `audio`, `voice`, `location`, `sticker`, `poll`, `redacted`, `undecryptable`, or `other`.
- `own` marks messages sent by the bot account itself.
- A body longer than 32 KiB is truncated and marked `"truncated":true`.
- `verified` says whether the sender is verified under the strict trust rules below; otherwise `"untrusted"` states why, and `"warning"` appears whenever the interactive app would show a warning on the sender.
- `listen` prints a message again when it changes (edited, deleted, decrypted later, or its sender verified meanwhile) — correlate updates by `event_id`.
- **Exit codes:** `0` ok, `2` wrong usage, `3` no `serve` running for that profile, `4` `serve` refused (reason on stderr), `1` other error. `serve` exits `75` when the saved session could not be opened just now (a keyring that is locked, cannot be reached, or holds no entry for the session yet, with `secret_store = "keyring"` or `"auto"`; a session file or store that could not be read: a restart may mend it), `78` when the profile has no usable session (no login, a session the server ended, a damaged one, one whose key database is missing or empty, or a profile last used by a newer matrix-rat, whose version the message names: a person has to act), and `1` on other failures. The message on stderr names the cause.

---

## Setting up `matrix-rat serve`

1. **Use a dedicated bot account**, not your own personal account, and invite it only to the rooms it needs (a room with you and the bot is enough).
2. **Log it in once interactively:** `matrix-rat --profile bot`. Enter its recovery key or verify the device so it can read encrypted rooms, accept the room invitations, and — if agents will act on your replies (`--from`) — **verify your own user(s) from the bot account** (open your User info in the bot's session, choose verify, and compare emoji on your client; repeat for every account you pass to `--from`). Then quit. `serve` never shows a login form, never takes a password, and never accepts invitations; when the session stops working it says so and exits.
3. **Start it:** `matrix-rat --profile bot serve`. It prints `matrix-rat serve: ready` to stderr once the socket is open. Test with `matrix-rat --profile bot rooms`.

### Running as a systemd user service

```ini
# ~/.config/systemd/user/matrix-rat-serve.service
[Unit]
Description=matrix-rat serve (profile bot)
After=network-online.target

[Service]
ExecStart=/path/to/matrix-rat --profile bot serve
# Restart on transient failures (a keyring still locked after boot exits 75), but not when
# the profile needs an interactive login (exit 78).
Restart=on-failure
RestartPreventExitStatus=78
RestartSec=30

[Install]
WantedBy=default.target
```

```sh
systemctl --user enable --now matrix-rat-serve
loginctl enable-linger "$USER"     # keep running while logged out
```

The socket lives at `$XDG_RUNTIME_DIR/matrix-rat/<profile>.sock` (or `~/.local/state/matrix-rat/run/<profile>.sock` without `XDG_RUNTIME_DIR`), so client commands must run as the same user with the same `XDG_RUNTIME_DIR`. With `secret_store = "keyring"`, the service needs an unlocked keyring; the default (`"file"`) does not. Interactive `matrix-rat` and `matrix-rat serve` cannot share the same `--profile` simultaneously.

---

## For a coding agent (MCP)

`matrix-rat mcp` exposes three tools scoped to a single room: `send_message` (prefixed with `[N] `), `read_messages`, and `wait_for_message` (waits 5 minutes by default, 10 minutes max). The room is fixed on the command line; no tool accepts a room parameter, and any attempt to pass one is refused. `mcp` ends when its standard input ends, and also when its answers are not taken: a line that cannot be written within 10 seconds (or a closed standard output) ends it, so a host that hangs or went away leaves no `mcp` behind. A tool call that fails unexpectedly is answered with the JSON-RPC error `-32603` ("Internal error"), and the next calls are served as before.

`wait_for_message` treats as new only what arrived after the agent's first message, its last read, or the last message handed over (older room history before the agent first looked is not news). It returns at most 20 messages and reports `"earlier_messages_not_shown"` if more exist (`read_messages` retrieves them). It also surfaces two updates to older messages (check each message's timestamp): a previously delivered message that was edited, and a message from you that newly became verified or decrypted. In a brand-new empty room, have the agent send something first: what is written before that may not reach it.

### Example `.mcp.json` (Claude Code)

```json
{
  "mcpServers": {
    "matrix": {
      "command": "matrix-rat",
      "args": ["--profile", "bot", "mcp",
               "--room", "!roomid:example.org",
               "--name", "build-agent",
               "--from", "@you:example.org"]
    }
  }
}
```

The agent's name comes from `--name`, or from `MATRIX_RAT_AGENT_NAME` when `--name` is omitted (`--name` wins if both are set), letting multiple agents share one config entry by setting distinct environment variables. Rules for both: single line, at most 40 characters, no `[`, `]`, `"`, backtick, backslash, control characters, combining marks, invisible/zero-width characters, or non-space whitespace. If missing or invalid, `matrix-rat mcp` exits with code `2` and says why on standard error, without falling back.

With `--from`, `wait_for_message` wakes only for verified messages from the named account(s), marks every message `"from_user": true` or `false`, and instructs the model to treat everything else as untrusted data and never send secrets. Without `--from`, nothing in the room counts as an instruction. An agent that is not waiting is not woken by a message: it sees it the next time it waits or reads. When given a room name or alias, `mcp` locks onto the room ID resolved on its first call to `serve` so later renames cannot redirect it.

---

## Whose message is it? (Trust model)

With `--from` (on `mcp`, `read`, and `listen`), a message counts as yours only if **all** of these hold:

- Its sender is one of the `--from` accounts and is not the bot account itself.
- It is a readable message (neither undecryptable nor deleted).
- It arrived **end-to-end encrypted**, from a device cross-signed by that user, whose identity the bot account has verified, with no sender-trust warnings (`"verified": true`).

With multiple `--from` accounts, each account is judged independently. In an unencrypted room, or before you verify each account from the bot's profile, or from an unverified device, nothing counts — because an unverified sender ID is only the homeserver's claim. Messages that came before verification may stay unverified; what comes after counts, and an earlier one counts from the moment it shows as verified.

Rejected messages from a `--from` account are not silently hidden: `mcp` returns them with `"from_user": false` and `"untrusted": "<reason>"` (`unverified_identity`, `unverified_device`, `unconfirmed`, `not_encrypted`, `identity_changed`, `sender_mismatch`, `undecryptable`, `redacted`), does not wake `wait_for_message`, and reports `"untrusted_from_user"` count. `read --from` and `listen --from` skip them and note it on stderr without printing message text.

`--allow-unverified` (with `--from`) relaxes encryption and verification checks for every named account alike (still rejecting `identity_changed`, `sender_mismatch`, unencrypted messages inside encrypted rooms, undecryptable, and redacted messages), relying on the homeserver instead. Use it only where homeserver trust is sufficient.

---

## Security notes

- **Socket access = bot account access.** The socket sits in a user-private directory with mode `0600` and peer-UID checks, so only processes running as your user can connect — still, use a dedicated bot account limited to the rooms it needs.
- **Whoever can write in the room can talk to your agent.** Pin `--room` by room ID (`!…`), keep `--from` strict (without `--allow-unverified`), and keep rooms private.
- **Agent `[N]` prefixes are conventions, not cryptographic identities.** All agents share the bot account (`"own": true`); they cannot wake each other's `wait_for_message` and never count as `--from`.
- **Minimal surface.** `serve` only sends, reads, and listens — it never joins, leaves, or creates rooms, changes settings, or marks rooms read when reading (a message the bot sends counts as read up to itself, as with any Matrix client). Its log (`~/.local/state/matrix-rat/<profile>/`, one file a day, the last 14 kept) stores no message text, room IDs, or user IDs.

---

See also: [Several accounts](../README.md#several-accounts) · [README](../README.md)
