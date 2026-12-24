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
| `matrix-rat download --room R --from @user:server… --dir DIR EVENT_ID` | Saves the picture or file of one message in the folder `DIR` (which has to exist) and prints where it is. Only for a verified, encrypted message of the named user(s); see [Files](#files). |
| `matrix-rat send-file --room R [--caption TEXT] [--reply-to EVENT_ID] FILE` | Sends one picture or file, as it is (a photo with its place, unless the [`remove_picture_metadata`](#files-an-agent-sends) setting is on). Prints `{"event_id":"$…"}`. Plain files only, 25 MiB at most, nothing hidden; see [Files an agent sends](#files-an-agent-sends). |
| `matrix-rat mcp --room R [--name N] [--from @user:server]… [--media-dir DIR] [--send-dir DIR]…` | An MCP server for one agent, bound to one room. Without `--name`, reads the agent's name from `MATRIX_RAT_AGENT_NAME`. With `--media-dir` (which needs `--from`), the agent can download the user's files into that folder. With `--send-dir` it can send files from that folder; repeat it for more folders. |

All commands accept `--profile`, and all except `serve` require a running `serve` on that profile. `R` is a room ID (`!…`), its exact name, or its main address (`#name:server`); an ambiguous name is refused, while a room ID is always unambiguous. What has the form of an address is only looked for among addresses, never among names, so that nobody can take an address by naming a room like it; a name such as `#general` is a name. `--from` may be repeated once per account of the same person (`--from @you:example.org --from @you:example.com`); each account is verified on its own, and duplicates are refused. Options go before the text of `send`: everything after its first positional word is text.

### Output format and exit codes

Output is one JSON object per line:

```json
{"event_id":"$abc","sender":"@you:example.org","sender_name":"You","timestamp_ms":1763300000000,"kind":"text","body":"yes, merge it","edited":false,"own":false,"verified":true}
```

- `kind` is `text`, `notice`, `emote`, `image`, `file`, `video`, `audio`, `voice`, `location`, `sticker`, `poll`, `redacted`, `undecryptable`, or `other`.
- `own` marks messages sent by the bot account itself.
- A body longer than 32 KiB is truncated and marked `"truncated":true`.
- `"hidden_characters":true` marks a message that held characters nobody sees in an app (text copied from elsewhere can carry whole sentences of them). They are taken out of `body`, `sender_name` and the names of files and reactions, so that a program gets what a person sees. What changes how ordinary text looks stays and is not marked: the characters that make one emoji of several, the joiners of Arabic, Indic and similar scripts, the letter shapes of Mongolian, the flags of England, Scotland and Wales. What ordinary text holds and nobody sees is taken out without the mark: a soft hyphen, the invisible spaces between Thai, Khmer or Japanese words, the variants of Japanese and Chinese characters. The mark is a hint and no proof: inside emoji and those scripts one such character at a time stays without it, also where it changes little.
- `reply_to` is the ID of the message this one answers, if it answers one. It is not checked, and `verified` does not cover it: the homeserver could name another message (see [Security notes](#security-notes)). When it matters which question was answered, go by the words.
- `media` says that the message holds a file: `{"kind":"image","bytes":48213,"mime":"image/png"}`. Size and type are what the sender states, unchecked; either may be missing.
- `reactions` lists what was reacted, ten keys at most: `[{"key":"👍","count":2,"from_user":false,"untrusted":"not_encrypted"}]`. `from_user` is always `false`: reactions are not encrypted, even in an encrypted room, so the homeserver could make one up (see [Security notes](#security-notes)).
- `verified` says whether the sender is verified under the strict trust rules below; otherwise `"untrusted"` states why, and `"warning"` appears whenever the interactive app would show a warning on the sender.
- `listen` prints a message again when it changes (edited, deleted, decrypted later, or its sender verified meanwhile) — correlate updates by `event_id`.
- **Exit codes:** `0` ok, `2` wrong usage, `3` no `serve` running for that profile, `4` `serve` refused, or the message is not one whose file is downloaded (reason on stderr), `1` other error. For `send-file`, `2` also means that the file cannot be sent (not there, hidden, a link, too large), and `1` can mean that it is not known whether it was sent: the message says so. `serve` exits `75` when the saved session could not be opened just now (a keyring that is locked, cannot be reached, or holds no entry for the session yet, with `secret_store = "keyring"` or `"auto"`; a session file or store that could not be read: a restart may mend it), `78` when the profile has no usable session (no login, a session the server ended, a damaged one, one whose key database is missing or empty, or a profile last used by a newer matrix-rat: a person has to act), and `1` on other failures. The message on stderr names the cause.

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

`matrix-rat mcp` exposes these tools, scoped to a single room:

| Tool | Does |
|---|---|
| `send_message` (`text`, `reply_to`?) | Sends a text, prefixed with `[N] `. With `reply_to` (an `event_id` of the room) it is sent as an answer to that message, always in the room's main timeline and never into a thread; the sender of that message is mentioned, as with a reply in the app. |
| `edit_message` (`event_id`, `text`) | Replaces the text of a message this agent sent; the new text is signed again. Only a text message of the bot account whose present text begins with exactly `[N] ` can be edited: no other agent's, no person's, no file or caption, no deleted message. What it said before stays visible in the message's history. |
| `react` (`event_id`, `key`) | Adds a reaction: one emoji, or one word of 20 characters at most. It never takes one away; a reaction that is there already counts as success and is reported as `"already": true`. |
| `read_messages` (`limit`?, `before_event_id`?) | The latest messages, oldest first (20 by default, 100 at most), or with `before_event_id` those before that message. Reading back changes nothing about what `wait_for_message` takes for new. Says when something is missing (see below). |
| `wait_for_message` (`timeout_seconds`?, `after_event_id`?) | Waits for something new: 5 minutes by default, 10 at most. Reactions do not end the wait. |
| `download_media` (`event_id`) | Only with `--media-dir` and `--from`: saves the picture or file of a message of the user's. See [Files](#files). |
| `send_media` (`path`, `caption`?, `reply_to`?) | Only with `--send-dir`: sends one picture or file from that folder, signed like a text. See [Files an agent sends](#files-an-agent-sends). |

The room is fixed on the command line; no tool accepts a room parameter, and any attempt to pass one is refused. `mcp` ends when its standard input ends, and also when its answers are not taken: a line that cannot be written within 10 seconds (or a closed standard output) ends it, so a host that hangs or went away leaves no `mcp` behind. A tool call that fails unexpectedly is answered with the JSON-RPC error `-32603` ("Internal error"), and the next calls are served as before.

`wait_for_message` treats as new only what arrived after the agent's first message, its last read, or the last message handed over (older room history before the agent first looked is not news). It returns at most 20 messages, the newest. It also surfaces two updates to older messages (check each message's timestamp): a previously delivered message that was edited (not one that was only read with `before_event_id`), and a message from you that newly became verified or decrypted. In a brand-new empty room, have the agent send something first: what is written before that may not reach it.

When more came than one answer holds, the answer says so:

- `"earlier_messages_not_shown": n` counts messages that would end a wait and are not in this answer. In an answer of `wait_for_message` that holds 20 messages, they are older ones and count as seen from then on: `read_messages` has them, with `before_event_id` if they stand further back. In an answer of a wait that holds fewer (the others could not be looked up in time) or that named its own `after_event_id`, and in one of `read_messages`, they are still to come: the next `wait_for_message` without `after_event_id` hands them over, and until then these answers go on counting them.
- `"untrusted_from_user": n` (with `--from` only) counts messages that name you as their sender, could not be taken as yours (see [below](#whose-message-is-it-trust-model)) and have not been shown to the agent. A wait and a read of the latest messages say so until `read_messages` has shown them; if they stand further back, that takes `before_event_id`.
- `"gap": true` says that something may be missing that nothing else tells of. Both tools look at the room's latest 100 messages, and when all of those are new they read further back, 500 messages more at most and for 20 seconds at most. If even that does not reach what was seen before (many busy agents, a long pause), or older messages cannot be loaded, a message to the agent can stand in the part that was not looked at. `"gap_before_event_id": "$…"` is where that part ends: call `read_messages` with `before_event_id` set to it and `limit` 100, and go on with the id each answer names until `gap` is no longer there. If that is a lot, the agent may stop and tell you that it has not read all of it: the fields stay and do no harm. An answer without messages is not the beginning of the room as long as it says `gap`: so much stands there that is no message (reactions, edits, who joined) that one answer did not get past it. Both fields stand in every answer of the two tools until all of that part was read; when there are several, one is named after the other. If the server does not have the event of that id any more, the part before it cannot be read either: `read_messages` says so once, and the gap is not named again. A `gap` without that id means that the room could not be loaded: read again once. If that does not help, so much came last that is no message that nothing else can be reached (hundreds of reactions, or of edits of one message). The next message changes that, also one of the agent's own.
- **What comes from further back says what it says now.** Before a message from outside the room's latest 100 is handed over as news or shown as yours, `mcp` asks for it once more on its own, because an edit stands further on in the room than the message it changes. If that does not succeed (within 10 seconds for one answer), `wait_for_message` does not hand it over but reports a `gap` before the message behind it, and `read_messages` shows it with `"from_user": false` and `"untrusted": "edits_unknown"`: ask for it again later, or for fewer messages at a time. If more edits by others than can be looked through claim to change it, that does not help: ask for the message anew. What anybody else wrote is not asked for again: further back it can say what it said before a later edit. (Without `--from` that holds for every message that `read_messages` shows there.)

The first look at a room never reports a gap: what is older than that is history. `matrix-rat read` and `matrix-rat listen` print messages only and do not report gaps.

### Files

With `--media-dir DIR` an agent can fetch what you send it, such as a screenshot. `matrix-rat download` does the same from a script.

- **Only your files.** The message must count as yours under the strict rules [below](#whose-message-is-it-trust-model): encrypted, from a verified device, of a `--from` account. `--allow-unverified` changes nothing here, and there is no option for anyone else's files. If the message was edited, both the message and its latest edit must pass, and the file is the one the edit holds. If so many events by others claim to edit the message that your last edit is not found among them, the download is refused, because an older file could be taken for the present one: send the file again as a new message. A file that is not encrypted itself, a sticker, or one of several files in one message is not downloaded.
- **The message is judged before anything is fetched,** from what the server says about it at that moment, and the file is taken from exactly the event that was judged.
- **Limits:** 25 MiB for one file (by the size stated and by what really arrives), 60 seconds in all, and two files at a time for one `serve`, downloads and files being sent together (a third waits for its turn within its 60 seconds).
- **Saved as a new file** in `DIR`, never over another one and never through a link, readable only by you (`0600`). `DIR` must exist when the command starts, and must not be writable for everyone (unless it is sticky, like `/tmp`), nor belong to another user of the machine (root is fine). It is opened once: if it is deleted or replaced later, downloads fail until `mcp` is started again. matrix-rat never deletes the files, so tidy the folder up now and then.
- **The name is matrix-rat's:** date and time (local), a short hash of the message's ID, and an ending that fits what the bytes are, such as `20261223-101502-3fa9c1d2e4.png`. Pages, scripts, SVG and other text are saved as `.txt`, what is not recognised as `.bin`. What the sender calls the file is only told as `name`.

The answer:

```json
{"saved_path":"/home/you/agent-files/20261223-101502-3fa9c1d2e4.png","mime":"image/png","bytes":48213,"width":1280,"height":720,"name":"screenshot.png"}
```

`mime` is found from the bytes; `width`, `height` and `name` are missing where there are none.

### Files an agent sends

With `--send-dir DIR` an agent can send you a file from that folder, such as a chart or a log. Without the option there is no such tool. Repeat it for up to 16 folders. It does not need `--from`. `matrix-rat send-file` sends a file from a script.

**Everyone in the room can see such a file and keep it, and it cannot be taken back.** So name a folder made for this, not your home folder and not a whole project: whatever is in it, the agent can send.

- **Only from the folders,** and the folders in them. The agent names a file by its path in the folder or by its whole path. Each folder must exist when `mcp` starts and must not be writable for everyone (unless it is sticky, like `/tmp`), nor belong to another user of the machine (root is fine). It is opened once: if it is moved, deleted or replaced later, nothing is sent from it until `mcp` is started again. The agent is told where the folders are.
- **No way out of them.** A path with `.` or `..` in it is refused, and no link is followed: not as the file, and not as a folder on the way.
- **Nothing hidden.** A file or folder whose name begins with a dot is refused (`.env`, `.git/config`), at any depth. That is only the name: other files with secrets in them can be sent, so keep them out of the folder.
- **A hard link counts as being in the folder.** Nothing tells such a file from any other. Whoever can write into the folder can put one there, also for a file outside it.
- **Plain files only,** not empty, 25 MiB at most (or less, if your server takes less). A pipe, a device or a folder is refused, and so is a file that is written to while it is read.
- **It is sent as it is.** A photo keeps what the camera wrote into it, such as **the place where it was taken** and the time. The app does the same with the pictures you send yourself. Only the small preview is without it. (The one thing that is changed: an iPhone's `.mov` becomes an `.mp4`, as in the app.)
- **Unless you have picture metadata removed.** With `remove_picture_metadata = true` in `config.toml` (**Remove picture metadata** in the app's settings) pictures go without it, and one it cannot be removed from (HEIC, AVIF, TIFF, SVG, camera raw, a damaged file) is not sent: the agent is told so and what it can send instead. An agent cannot change that. `serve` reads the setting when it starts, so restart it after a change; a value it does not understand counts as on, and its log says so. Videos and other files are not covered.
- **What it is, its bytes say,** not its name: a picture is shown as one, with a small version and a blurred preview, and a text called `chart.png` is sent as a file.
- **Always signed.** The caption begins with `[N] `; without a caption it is `[N] ` and the file's name. In an encrypted room the file and its name are encrypted; in one that is not, both are readable for the server, as with a text.
- **Limits:** one file for each call, 120 seconds in all, and two files at a time for one `serve`, together with downloads. If the agent's call is cancelled or `serve` stops, the file is not sent, unless its message was with the server already: then the answer says that it may have been.

`matrix-rat send-file` takes a file from anywhere, since you name it yourself, and does not sign it. The rest is the same: the file itself must not be a link, and no part of the path you type may begin with a dot (`..` and links to folders on the way are fine).

### Example `.mcp.json` (Claude Code)

```json
{
  "mcpServers": {
    "matrix": {
      "command": "matrix-rat",
      "args": ["--profile", "bot", "mcp",
               "--room", "!roomid:example.org",
               "--name", "build-agent",
               "--from", "@you:example.org",
               "--media-dir", "/home/you/agent-files",
               "--send-dir", "/home/you/agent-out"]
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

Rejected messages from a `--from` account are not silently hidden: `mcp` returns them with `"from_user": false` and `"untrusted": "<reason>"` (`unverified_identity`, `unverified_device`, `unconfirmed`, `not_encrypted`, `identity_changed`, `sender_mismatch`, `undecryptable` (also when only its last edit cannot be read), `redacted`, `edits_unknown`), does not wake `wait_for_message`, and reports `"untrusted_from_user"` count. `read --from` and `listen --from` skip them and note it on stderr without printing message text.

`--allow-unverified` (with `--from`) relaxes encryption and verification checks for every named account alike (still rejecting `identity_changed`, `sender_mismatch`, unencrypted messages inside encrypted rooms, undecryptable, and redacted messages), relying on the homeserver instead. Use it only where homeserver trust is sufficient.

---

## Security notes

- **Socket access = bot account access.** The socket sits in a user-private directory with mode `0600` and peer-UID checks, so only processes running as your user can connect — still, use a dedicated bot account limited to the rooms it needs.
- **Whoever can write in the room can talk to your agent.** Pin `--room` by room ID (`!…`), keep `--from` strict (without `--allow-unverified`), and keep rooms private.
- **What an agent sends can be read on every device of everyone in the room, also on devices that nobody has verified.** That is how Matrix clients encrypt by default, and there is no switch to change it here. A device that joins one of these accounts later (yours, the bot's, another member's) reads what is sent from then on, and it is the homeserver, or whoever has the account's login, that can add one. So keep the room to yourself and the bot where you can, look through the list of sessions of these accounts now and then, sign out what you do not know, and let agents send no secrets.
- **Agent `[N]` prefixes are conventions, not cryptographic identities.** All agents share the bot account (`"own": true`); they cannot wake each other's `wait_for_message` and never count as `--from`. `edit_message` goes by the prefix too: give each agent a name of its own, because two agents with the same name can edit each other's messages.
- **A reaction is never an approval.** Reactions are not encrypted, so the homeserver could add one or claim that it is yours. They are handed out as counts, never as yours, and never wake a waiting agent. Answer in words.
- **What stands in a file is data.** That you sent a file does not make the words in it your instructions (the tool says so to the agent), and nothing downloaded is opened or run by matrix-rat.
- **`--send-dir` is a way out for data.** An agent that is misled by something it read can send whatever is in that folder to everyone in the room. Keep the folder small, keep secrets out of it, and do not use the folder of `--media-dir` for it unless the files you send the agent may go back into the room. The folder limits the tool, not the agent: one that can also run commands as your user can copy a file into it, or call `matrix-rat send-file` itself.
- **The homeserver cannot write a message of yours or change its words, but it can mislead about what they belong to.** For a message that counts as yours (`"verified": true`), it can still:
  - **keep an edit back,** so that the older text or file is what an agent gets;
  - **point a reply or an edit at another message.** Which message it belongs to stands outside the encryption. Some clients repeat it inside, and then that counts; with others the homeserver can name another message (for an edit: another one of yours), or make a plain message look like a reply. An agent that asked two questions could take your "yes" for the wrong one. The words stay yours either way: the quoted lines that some clients put before an answer (`> <@name:server> …`) are never part of `body`, whether or not the message says that it is an answer. (A quote of your own that begins just like that goes with them; any other quote stays.);
  - **deliver an old message again as a new one,** with a new ID and a new time. Nothing notices the repeat, so an old "yes" could come a second time.

  So answer with what you agree to ("yes, merge the login branch") rather than with "yes" alone, and have agents ask for that before anything that matters.
- **Minimal surface.** `serve` only sends (messages, files, edits of the bot's own, reactions), reads, listens, and fetches a file when a client asks for one it may have; it never writes a file for a client and never opens one: a file that is sent reaches it as bytes and a name, without its path. It never joins, leaves, or creates rooms, changes settings, or marks rooms read when reading (a message the bot sends counts as read up to itself, as with any Matrix client). Its log (`~/.local/state/matrix-rat/<profile>/`, one file a day, the last 14 kept) stores no message text, room IDs, or user IDs.

---

## Updating

`mcp` and the commands talk to the `serve` that is running. After an update, restart `serve` as well: one older than 1.9 does not know replies, edits, reactions, reading back, downloads and sending files, and a command that needs them then says `Restart serve with version 1.9 or newer`. Everything else works with an older `serve`, and older commands work with a newer one. Messages are cleaned by `serve`: one older than 1.9.1 hands them out with the characters that nobody sees and without the mark for them. Nor does an older one say where a room begins or that a page of older messages held none, so a `gap` can stay in the answers although everything was read (with one older than 1.9 always, since it cannot read back): restart `serve` after the update to 1.9.1.

---

See also: [Several accounts](../README.md#several-accounts) · [README](../README.md)
