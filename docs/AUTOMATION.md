# For agents and scripts

How scripts and coding agents on your machine can write into a Matrix room and read what you answer, so that an agent can ask you something
while you are away from the terminal.

One process stays connected: `matrix-rat serve`. Small commands and the MCP server for agents talk to it over a socket that only your user can
open.

## Setting up `matrix-rat serve`

1. **Take a Matrix account of its own for the bot,** not yours. Invite it only to the rooms it needs. A room with you and the bot is enough.
2. **Log it in once by hand:** `matrix-rat --profile bot`. While you are there:
   - verify the device or enter its recovery key, so that it can read encrypted rooms;
   - accept the invitations to its rooms;
   - if agents are to act on your answers, **verify yourself from the bot's account**: click your name, choose **Verify user**, and compare the
     emoji in your own app. Do this for every account of yours that you will name with `--from`.
3. **Quit, and start the service:** `matrix-rat --profile bot serve`. It prints `matrix-rat serve: ready` to stderr once it can be used.
4. **Try it:** `matrix-rat --profile bot rooms`.

`serve` never asks for a password and never accepts an invitation. If the login stops working, it says so and ends. While it runs, you cannot
open its profile in the app.

### As a systemd user service

```ini
# ~/.config/systemd/user/matrix-rat-serve.service
[Unit]
Description=matrix-rat serve (profile bot)
After=network-online.target

[Service]
ExecStart=/path/to/matrix-rat --profile bot serve
# Try again after passing trouble (a keyring that is still locked: 75), but not when
# a person has to log in (78).
Restart=on-failure
RestartPreventExitStatus=78
RestartSec=30

[Install]
WantedBy=default.target
```

```sh
systemctl --user enable --now matrix-rat-serve
loginctl enable-linger "$USER"     # keep it running while you are logged out
```

- The socket is `$XDG_RUNTIME_DIR/matrix-rat/<profile>.sock`, or `~/.local/state/matrix-rat/run/<profile>.sock` where that variable is not
  set. Commands have to run as the same user and with the same `XDG_RUNTIME_DIR`.
- With `secret_store = "keyring"` the service needs an unlocked keyring. The default, `"file"`, does not.

## Commands

| Command | Does |
|---|---|
| `matrix-rat serve` | stays connected and serves the others, until `SIGTERM`, `SIGHUP` or `Ctrl-C` |
| `matrix-rat rooms` | prints the rooms of the account (`id`, `name`, `encrypted`, `direct`) |
| `matrix-rat send --room R TEXT…` | sends a message (Markdown, 16 KiB at most). A single `-` reads the text from stdin. Prints `{"event_id":"$…"}` |
| `matrix-rat read --room R [--limit N] [--from @user:server]… [--allow-unverified]` | prints the latest messages, oldest first: 20, or up to 100. With `--from` only what counts as that user's |
| `matrix-rat listen --room R [--from @user:server]… [--allow-unverified]` | prints messages as they come. With `--from` only what counts as that user's |
| `matrix-rat download --room R --from @user:server… --dir DIR EVENT_ID` | saves the file of one message in the folder `DIR` and prints where it is. See [Files](#files) |
| `matrix-rat send-file --room R [--caption TEXT] [--reply-to EVENT_ID] FILE` | sends one picture or file, 25 MiB at most. Prints `{"event_id":"$…"}`. See [Files an agent sends](#files-an-agent-sends) |
| `matrix-rat mcp --room R [--name N] [--from @user:server]… [--allow-unverified] [--media-dir DIR] [--send-dir DIR]…` | an MCP server for one agent in one room. See [For a coding agent](#for-a-coding-agent-mcp) |

- **`--profile`** works with all of them. All but `serve` need a `serve` that runs on that profile.
- **`--room R`** takes a room ID (`!…`), the main address (`#name:server`) or the exact name. A name that fits several rooms is refused. What
  looks like an address is looked for among addresses only, so nobody can take one by naming a room like it. Best use the ID.
- **`--from`** can be repeated, once for each account of the same person. Each is checked on its own. `--allow-unverified` lowers the
  [conditions](#whose-message-is-it-trust-model) for all of them.
- **Options go before the text of `send`.** Everything after its first word is text.

### What they print

One JSON object per line:

```json
{"event_id":"$abc","sender":"@you:example.org","sender_name":"You","timestamp_ms":1763300000000,"kind":"text","body":"yes, merge it","edited":false,"own":false,"verified":true}
```

| Field | Means |
|---|---|
| `kind` | `text`, `notice`, `emote`, `image`, `file`, `video`, `audio`, `voice`, `location`, `sticker`, `poll`, `redacted`, `undecryptable` or `other` |
| `own` | the bot account sent it |
| `verified` | the sender passes the strict [trust rules](#whose-message-is-it-trust-model). If not, `untrusted` says why |
| `warning` | there where the app would show a warning at the sender |
| `truncated` | `true`: the body was longer than 32 KiB and is cut |
| `hidden_characters` | `true`: the message held characters that nobody sees, see below |
| `reply_to` | the ID of the message this one answers. **Not checked, and not covered by `verified`:** the homeserver could name another one. If it matters which question was answered, go by the words |
| `media` | it holds a file: `{"kind":"image","bytes":48213,"mime":"image/png"}`. Size and type are what the sender says; either may be missing |
| `reactions` | ten kinds at most: `[{"key":"👍","count":2,"from_user":false,"untrusted":"not_encrypted"}]`. `from_user` is always `false`, because reactions are not encrypted |

`listen` prints a message again when it changes: edited, deleted, decrypted later, or its sender verified meanwhile. Go by `event_id`.

**Hidden characters:** text from elsewhere can carry whole sentences that nobody sees. They are taken out of `body`, `sender_name`, file names
and reactions, so that a program gets what a person sees. What emoji, Arabic, Indic, Mongolian and similar scripts need stays, without the
mark. Harmless ones, such as soft hyphens, are taken out without the mark. So the mark is a hint, not a proof.

### Exit codes

| Code | Means |
|---|---|
| `0` | done |
| `1` | another error. With `send-file` it can mean that nobody knows whether the file was sent; the message says so |
| `2` | wrong usage. With `send-file` also: this file cannot be sent (not there, hidden, a link, too large) |
| `3` | no `serve` runs on that profile |
| `4` | `serve` refused, or is too old for this command, or the file of this message is not one that is downloaded |

`serve` itself ends with:

| Code | Means |
|---|---|
| `75` | the saved session could not be opened just now: the keyring is locked, cannot be reached or has no entry yet, or a file could not be read. Starting again may help |
| `78` | a person has to act: no login, a session the server ended, damaged data, or a profile that a newer matrix-rat used |
| `1` | anything else |

The reason is on stderr each time.

## For a coding agent (MCP)

`matrix-rat mcp` gives one agent tools for one room. For Claude Code, `.mcp.json` looks like this:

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

- **`--room`** fixes the room. No tool takes another one. A name or address is looked up once, at the first call, so that renaming a room later
  leads nowhere else.
- **`--name`** is put before everything the agent says, as `[build-agent] ` (`[N] ` on this page). Without the option the name comes from the variable
  `MATRIX_RAT_AGENT_NAME`, so that several agents can share one entry. At most 40 characters in one line; no `[`, `]`, `"`, backtick,
  backslash, invisible or combining characters, and no white space but the plain space. Without a valid name `mcp` ends with code `2`.
- **`--from`** names you. Only your verified messages then wake the agent and count as yours. Every message is marked `"from_user": true` or
  `false`, and the agent is told to treat all others as mere data and never to send secrets. **Without `--from`, nothing in the room counts as
  an instruction.**
- **`--media-dir`** and **`--send-dir`** let it fetch [your files](#files) and [send its own](#files-an-agent-sends).

### The tools

| Tool | Does |
|---|---|
| `send_message` (`text`, `reply_to`?, `retry_key`?) | sends a text. With `reply_to` (an `event_id`) it answers that message, in the main timeline and never in a thread, and mentions its sender |
| `edit_message` (`event_id`, `text`, `retry_key`?) | replaces the text of a message this agent sent. Only text messages of the bot account that begin with exactly `[N] `; no captions, no deleted ones. The old text stays visible in the message's history |
| `react` (`event_id`, `key`) | adds a reaction: one emoji, or one word of up to 20 characters. It never takes one away. One that is there already counts as done, with `"already": true` |
| `read_messages` (`limit`?, `before_event_id`?) | the latest messages, oldest first: 20, or up to 100. With `before_event_id` those before that message. Reading back does not change what `wait_for_message` takes for new |
| `wait_for_message` (`timeout_seconds`?, `after_event_id`?) | waits for something new: 5 minutes, or up to 10. Reactions do not end the wait |
| `download_media` (`event_id`) | only with `--media-dir` and `--from`: saves the file of a message of yours |
| `send_media` (`path`, `caption`?, `reply_to`?, `retry_key`?) | only with `--send-dir`: sends one file from there, signed like a text |

- **`retry_key`** lets the agent send again what may not have arrived, without the room getting it twice. See
  [Sending again, but only once](#sending-again-but-only-once).
- **An agent that is not waiting is not woken.** It sees your message the next time it waits or reads.
- `mcp` ends when its input ends, and when an answer is not taken within 10 seconds.
- An unexpected failure is answered with the JSON-RPC error `-32603`. The next calls work as before.

### What counts as new

`wait_for_message` hands over what came after the agent's first message, its last read, or the last message it was given; 20 messages at most,
the newest. What stood in the room before the agent first looked is not news. **In a brand-new, empty room let the agent write first:** what you
write before that may not reach it.

Two changes to older messages are news as well, so look at the time of each message: an edit of a message the agent was given (not of one it
only read with `before_event_id`), and a message of yours that has become verified or readable since.

### When an answer is not complete

The answer says so, in these fields:

- **`"earlier_messages_not_shown": n`**: so many messages that would end a wait are not in this answer.
  - After a wait that brought 20 messages, they are older ones and count as seen. `read_messages` has them, with `before_event_id` if they are
    further back.
  - After a wait that brought fewer, or that named its own `after_event_id`, and after `read_messages`, they are still to come: the next
    `wait_for_message` without `after_event_id` brings them. Until then they are counted each time.
- **`"untrusted_from_user": n`** (with `--from`): so many messages name you as their sender, could not be taken as yours, and were not shown to the
  agent yet. `read_messages` shows them, with `before_event_id` if they are further back.
- **`"gap": true`**: something may be missing that nothing else tells of, even a message to the agent. Both tools look at the latest 100
  messages. If all of those are new, they look back over up to 500 more, for 20 seconds at most.
- **`"gap_before_event_id": "$…"`** says where the missing part ends. To read it, call `read_messages` with `before_event_id` set to that and
  `limit` 100, and go on with the ID each answer names, until `gap` is gone.
  - It is fine to stop early and tell you that not everything was read. The fields then stay and do no harm.
  - An answer without messages is not the beginning of the room as long as it says `gap`.
  - If there are several gaps, they are named one after the other. If the server no longer has the event of that ID, `read_messages` says so
    once and drops the gap.
  - A `gap` without this field means that the room could not be loaded: read once more. If that does not help, hundreds of reactions or edits came
    last. The next message, also one of the agent's own, mends it.

**Older messages are checked for edits.** Before a message from further back than the latest 100 is shown as yours, `mcp` asks for it once more,
since a later edit may have changed it. If that does not work within 10 seconds, `read_messages` shows it with `"from_user": false` and
`"untrusted": "edits_unknown"`, and `wait_for_message` holds it back and reports a `gap`. Ask again later, or for fewer messages at once. If too
many edits by others claim to change it, ask the person to write it again. Messages by anybody else are not checked: they may show what was
said before an edit. Without `--from` that goes for all of them.

The first look at a room never reports a gap. `matrix-rat read` and `matrix-rat listen` do not report gaps at all.

### Files

With `--media-dir DIR` an agent can fetch what you send it, a screenshot for example. `matrix-rat download` does the same for a script.

- **Only your files.** The message must count as yours by the [strict rules](#whose-message-is-it-trust-model); `--allow-unverified` changes nothing
  here. If it was edited, the edit must pass as well, and its file is the one you get. If too many events by others claim to edit it, the download
  is refused: send the file again.
- **Not downloaded:** a file that is not encrypted itself, a sticker, and one of several files in one message.
- **Limits:** 25 MiB, 60 seconds in all, and two files at a time for one `serve`, sent and fetched together.
- **Saved as a new file** that only you can read (`0600`), never over another one and never through a link. matrix-rat never deletes these files, so
  tidy up now and then.
- **The folder** has to exist. It must not be writable for everyone (unless it is sticky, like `/tmp`) or belong to another user (root is
  fine). If it is moved or deleted, start `mcp` again.
- **matrix-rat chooses the name:** date, time, a short hash, and an ending that fits the content, such as `20261223-101502-3fa9c1d2e4.png`. Web
  pages, scripts, SVG and other text become `.txt`, unknown content `.bin`.

```json
{"saved_path":"/home/you/agent-files/20261223-101502-3fa9c1d2e4.png","mime":"image/png","bytes":48213,"width":1280,"height":720,"name":"screenshot.png"}
```

`mime` comes from the content of the file, `name` from the sender. `width`, `height` and `name` can be missing.

### Files an agent sends

With `--send-dir DIR` an agent can send files from that folder, a chart or a log for example. Repeat the option for up to 16 folders. It works
without `--from`.

**Everybody in the room can see and keep such a file, and it cannot be taken back.** Whatever is in the folder, the agent can send. So make a
folder just for this, and never name your home folder or a whole project.

- **What it can send:** plain files in the folder and the folders in it, not empty, 25 MiB at most, or less if your server takes less. The agent
  is told where the folders are.
- **What is refused:** paths with `.` or `..`, links, pipes and devices, a file that is being written to, and everything whose name begins with a
  dot (`.env`, `.git/config`). **That goes by the name only:** other files with secrets can be sent, so keep them out.
- **A hard link counts as a file of the folder,** also when the file belongs elsewhere. Whoever can write into the folder can put one there.
- **The folder** has to meet the same conditions as above.
- **Pictures go with everything in them, also the place where a photo was taken,** unless
  [Remove picture metadata](SETTINGS.md#picture-metadata) is on. Then a picture that it cannot be removed from is not sent, and the agent is told
  why. An agent cannot change that setting. `serve` reads it when it starts.
- **The rest of a file is not changed,** except that an iPhone's `.mov` becomes an `.mp4`. Whether something is shown as a picture goes by its
  content, not by its name.
- **The caption is signed** with `[N] `. Without a caption it is `[N] ` and the file's name. In a room without encryption the server can read
  the file and its name.
- **Limits:** one file for each call, 120 seconds in all, and two at a time together with downloads. If the call is cancelled or `serve` stops, the
  file is not sent, unless the server had it already. The answer then says that it may have been.

`matrix-rat send-file` takes a file from anywhere, since you name it yourself, and does not sign it. The file must not be a link, and no part of
the path may begin with a dot; `..` and linked folders on the way are fine.

## Sending again, but only once

Sometimes no answer comes to a send, or one that leaves open whether the message went out: the network was gone, or `serve` was restarted. Whoever
sends it again then may have it in the room twice. A **retry key** prevents that: a word that the sender chooses before the first try and
gives again with the next. The room gets the message once, and the answer names that one message each time.

An agent gives `retry_key` to `send_message`, `edit_message` or `send_media`:

```json
{"text":"The build is done.","retry_key":"build-done-5f3a9c0e71"}
```

A program that talks to the [socket](#as-a-systemd-user-service) itself, with one JSON object per line, uses `send_once`, `reply_once`,
`edit_once` and `upload_once`. They take what `send`, `reply`, `edit` and `upload` take, and a `key`:

```json
{"op":"send_once","room":"!roomid:example.org","text":"The build is done.","key":"build-done-5f3a9c0e71"}
```

The answer is that of the request without `_once`, here `{"ok":true,"event_id":"$…"}`. The commands have no option for a key.

- **A key is** 1 to 128 characters of `A-Z a-z 0-9 . _ ~ -`. The homeserver does not see it, only a number made of it and the room.
- **Take a new key for every message,** best with something random in it. **To try again, send exactly the same with the same key.**
- **Never use a key for another message.** The homeserver would keep the first one and drop the new one without a word. `serve` notices that for
  the last 1000 keys and refuses, but it forgets them when it is restarted.
- **It holds for one login of the bot and for one room.** After a new login the same key sends a new message. In another room it always does.
- **For how long is up to your homeserver.** The Matrix specification names no time. So keys are for trying again soon, not days later.
- **A file is uploaded again with every try.** The message is there once and names the first upload; the later ones are used
  for nothing.
- **A reaction needs no key:** one that is there already is not added again.

## Whose message is it? (Trust model)

With `--from`, a message counts as yours only if **all** of this is true:

- It comes from one of the `--from` accounts, and that is not the bot's own.
- It can be read, and is not deleted.
- It came **end-to-end encrypted**, from a device that its owner has verified, of an account that the bot has verified, and without any warning at
  the sender (`"verified": true`).

So nothing counts in a room without encryption, from a device you have not verified, or before you verified your account from the bot's. A
sender's name alone is only what the homeserver says. A message from before the verification counts once it shows as verified.

**What does not pass is not hidden.** `mcp` returns it with `"from_user": false` and the reason in `untrusted`, and does not wake the agent.
`read --from` and `listen --from` leave it out and say so on stderr, without its text. The reasons:

| `untrusted` | Means |
|---|---|
| `unverified_identity` | the bot has not verified this account |
| `unverified_device` | its owner has not verified the device, or the device is unknown |
| `unconfirmed` | the key did not come straight from the sender's device |
| `not_encrypted` | it came without encryption |
| `identity_changed` | the account was verified, and its encryption identity has changed since |
| `sender_mismatch` | the sender is not the one the encryption names |
| `undecryptable` | it, or an edit of it, cannot be read |
| `redacted` | it was deleted |
| `edits_unknown` | it could not be made sure that this is its latest text |

**`--allow-unverified`** (with `--from`) lifts the checks of encryption and verification, for all named accounts. You then rely on the homeserver.
Still refused are `identity_changed`, `sender_mismatch`, `undecryptable`, `redacted`, `edits_unknown`, and messages without encryption in an
encrypted room. Use it only where trusting the homeserver is enough.

## Security notes

- **Whoever can open the socket has the bot's account.** Only programs that run as your user can. Still, give the bot an account of its own, with
  only the rooms it needs.
- **Whoever can write in the room can talk to your agent.** Name the room by its ID, do not use `--allow-unverified`, and keep the room private.
- **What an agent sends can be read on every device of everybody in the room, also on devices that nobody has verified,** and on those added later. A
  homeserver, or whoever has the login of an account, can add one. So keep the room to yourself and the bot, look through the sessions of these
  accounts now and then, and let agents send no secrets.
- **The `[N]` before a message is a habit, not a proof.** All agents share the bot's account. They cannot wake each other, and never count as
  `--from`. Give each its own name: two with the same name can edit each other's messages.
- **A reaction is never an approval.** Reactions are not encrypted, so the homeserver could make one up. Answer in words.
- **What stands in a file is data.** That you sent it does not make its words your instructions. matrix-rat opens and runs nothing it downloads.
- **`--send-dir` is a way out for data.** An agent that was misled can send everything in that folder to the room. Keep it small, and do not use
  the folder of `--media-dir` for it. It limits the tool, not the agent: one that can run commands can copy a file there, or call
  `matrix-rat send-file`.
- **`serve` does little:** it sends, reads, listens and fetches files. It never joins, leaves or creates rooms, and changes no settings. Reading
  marks nothing as read; what the bot sends does, up to itself. Its log holds no message text and no IDs.

### Answer in whole sentences

The homeserver cannot write a message of yours or change its words. But it can mislead about what they belong to, also with
`"verified": true`:

- **It can keep an edit back,** so that the agent gets the older text or file.
- **It can point a reply or an edit at another message.** An agent that asked two questions could take your "yes" for the wrong one. Some apps
  repeat inside the encryption which message is meant, and then that counts.
- **It can deliver an old message again as a new one.** Nothing notices that, so an old "yes" could come a second time.

So write "yes, merge the login branch" and not only "yes", and have your agents ask for that before anything that matters.

(The quoted lines that some apps put before an answer, `> <@name:server> …`, are never part of `body`. A quote of your own that begins just like
that is taken out as well.)

## Updating

**Restart `serve` after every update.** The commands and `mcp` talk to the one that is running. If it is too old for something, they say `Restart
serve with version 1.9 or newer`; everything else goes on working. Retry keys need 1.9.5: an older `serve` sends nothing that has one. One from
before 1.9.1 also hands out hidden characters without the mark, and can go on reporting a `gap` although everything was read.
