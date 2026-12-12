# matrix-rat 1.6.0

Key backup and recovery are set up in the app now, in both apps, and a lost recovery key is
replaced from a verified device. A room says when someone's encryption identity changes. A
replaced room leads to the room it continues in, and a room can be upgraded. Tables line up,
Message details lists the earlier versions of an edited message, voice and audio messages
play at up to twice the speed, the emoji picker grows with the window, and notices from
bridges and bots stand out (`/notice` sends one). The browser sends files of up to 100 MiB,
from a phone as from a computer, and notifies while it is closed where your server runs the
new `matrix-rat push-gateway`.

## Before you upgrade

- **The terminal app: nothing changes in your profile.** 1.6.0 reads and writes the profile
  as 1.5.0 did (`matrix-sdk` is still 0.20.0, so its stores are not migrated); going back
  to 1.5.0 with the same profile works. One file is new: `recent-emoji.json` in the
  profile's data folder (`~/.local/share/matrix-rat/<profile>/recent-emoji.json`), the
  emoji picker's recently used row, readable by you alone and removed at logout; 1.5.0
  leaves it alone. The Matrix library's own store of the login keeps two more things: that
  you put the offer to set up recovery away ("Not now"), and the new identities you accept.
- **One new setting, `audio_speed`** (`"1x"` by default, `"1.25x"`, `"1.5x"` or `"2x"`),
  which 1.5.0 ignores; the browser's new one, `push_when_closed`, is read and ignored by
  the terminal app. New actions: `audio_speed` (`X` in the messages pane), and without a
  default key `go_to_new_room`, `go_to_old_room`, `identity_changes`, `accept_identity`,
  `withdraw_verification` and `send_notice`. A key you give one of them under `[keys]` is
  skipped by 1.5.0 with a warning.
- **`X` in the messages pane is taken now**, by `audio_speed`. A key `X` that your config
  gives another action of the messages pane (under `[keys.timeline]`, or under `[keys]` for
  an action that lives there) still wins, but the app starts with "Key bindings: 1
  problem(s), see the log", the log says
  `[keys.timeline].<action>: 'X' overrides 'audio_speed' in Messages` (or `[keys].<action>`
  for the flat table), and
  `matrix-rat doctor` counts it under **Key bindings in the config** and names **Audio
  playback speed** under **Without a key**. Giving `audio_speed` a key of its own in the
  same file (or `"none"`) ends the warning; the speed is also on the audio bar and in the
  settings. A key `X` under `[keys.global]` gives no warning: it keeps working in the room
  list, but in the messages pane `X` now changes the playback speed.
- **The browser app: nothing to do.** The page offers the update in its status line as
  always. Notifications when closed stay off, and the page never subscribes for pushes,
  until you switch them on in the settings, on that device (see **New**). The site's
  security policy does not change: the page's question to your server about push
  (`/.well-known/matrix/client`) and a big file's upload go to `https:` addresses, which
  its `connect-src` allows since 1.2. The page's service worker, which comes with the
  update, now shows the pushes too.
- **For those who run a homeserver.** Two things are yours to do, if you want them. The
  browser sends up to 100 MiB of one file only where the server takes that much: it reads
  the server's limit (`m.upload.size`) and holds to it where it is smaller. Tuwunel 2.1 sets
  it with `max_request_size` under `[global.http]`, Continuwuity under `[global]`, as
  `scripts/dev-homeserver.sh` does (a reverse proxy in front has to let such a request
  through too). And notifications while the browser app is closed need a push gateway on
  your server and an entry in its `.well-known` (see **New**, and `docs/PUSH-GATEWAY.md`,
  also in the archive); without them the setting is greyed, with the reason.
- **For packagers:** `matrix-sdk`, `matrix-sdk-ui` and `matrix-sdk-base` stay pinned at
  `=0.20.0`, and so does `matrix-sdk-indexeddb` in the browser build. The terminal app's
  binary gets a subcommand, `push-gateway`, and with it two new crates, RustCrypto's `p256`
  0.14 and `aes-gcm` 0.11, which bring 12 more of their kin (see **Dependencies**); the
  browser build does not use them. `cargo deny` accepts them all. Nothing new is needed to
  build or to run. The browser build turns on a few more `web-sys` features (`Blob`,
  `File`, `ProgressEvent`, `XmlHttpRequest` and their kin), for big uploads.

## New

- **Key backup and recovery, set up here** (both apps). **Settings → Key backup** opens
  **Key backup and recovery**, which says what the server has, as before. There `s` sets up
  key backup and recovery on an account that has neither: your message keys are backed up
  on the server, encrypted, and you get a recovery key, with which a new device reads your
  encrypted history and is trusted at once. An account without an encryption identity gets
  one on the way: the server may ask for your account password ("Your server asks for your
  account password to create your encryption identity."), or, with an account service, for
  your approval on its web page. `r` makes a **new recovery key** on a verified device that
  has all of your keys: the old key stops working on every device, and your backup and
  your signing keys stay as they are. `k` enters the key on a device that needs it, as
  before.
  - **The key is shown once**, in groups of four, with **Copy** (`c`), **Save as .txt…**
    (`s`) and **I've saved it**, the only way to close it. The terminal app writes
    `matrix-rat-recovery-key-<date>.txt`, readable by you alone, into the download folder
    unless you name another place, and never over a file that is there (that one gets a
    number); the browser downloads it. Until you choose **I've saved it**, neither quitting
    nor the browser's Reload throws the key away ("Save your recovery key first, then
    choose “I've saved it”: it is not shown again."). While the key is being made, the
    first Quit (or Reload) waits and says so; a second one within 5 seconds leaves anyway,
    without the key.
  - **Offered once after login**: an account that has neither recovery nor a key backup on
    the server gets **Set up recovery** with **Set up** and **Not now**, once nothing else is
    open and you are not typing. "Not now" (or `Esc`) puts it away for that login. `serve`
    never offers it.
  - Both are in the command palette too ("Set up key backup and recovery…", "Reset
    recovery key…"), greyed with the reason where they cannot be done ("set up already",
    "this device is not verified", "a backup from another app is there" and the like).
  - **What it leaves alone**: an account that has recovery already is not set up again
    (enter its key, or make a new one from a verified device). A key backup that another
    app made without recovery is neither used nor replaced: connect it in that app
    (Element: Settings → Encryption), or verify this device with one that uses it. Setting
    up needs this device to hold all of the account's signing keys. Resetting your whole
    encryption identity, when every device and the recovery key are lost, is still done in
    another app, such as Element.
- **When someone's encryption identity changes** (they reset it, or someone may be listening
  in), the open room says so above its messages, in an encrypted room: "⚠ Bob's identity
  changed" with **Accept**, or for someone you had verified "⚠ Bob's verified identity
  changed" with **Withdraw verification**. With several people it is "⚠ 3 people's
  identities changed" with **Details**, a list in which `Enter` accepts or withdraws for
  the one selected and `i` (or a click on the name) shows their details. Their details say
  it too, under **Security**, with **Accept new identity** or **Withdraw verification**.
  Nothing is held back meanwhile: matrix-sdk 0.20 shares a room's keys with all of a
  person's devices, so your messages still reach them. Ask them another way first; then
  accept the new identity or verify them again. Accepting only stops the warning, and it
  counts for the person, in every room at once; it does not verify them. The list names at
  most 50 people (the rest are counted). The palette offers the same while a room warns
  (actions `identity_changes`, `accept_identity`, `withdraw_verification`, no default
  keys). In an old, replaced room the warning and the replaced room's banner each have a
  row.
- **A replaced room leads on** (both apps). A room that was upgraded has a banner, "This
  room continues in Garden" (or "in a new room") with **Go to new room**; one closed without
  a successor says "This room was closed", with its reason where it gives one. Only that
  button joins the new room, never anything by itself; it asks the server of whoever closed
  the old room first. Once you are in the new room, the old one leaves the room list, unless
  something of yours is still on its way there (a recording, files waiting to be sent, a
  message the server has not answered yet); a link to it, or **Go to old room**, brings it
  back. The new room's first line leads back: "↖ Go to the old room". Both ways are in the
  command palette too (actions `go_to_new_room` and `go_to_old_room`, no default keys).
- **Upgrade a room** (both apps): **Room settings** in the room info (`F4`) have
  **Upgrade room…**, which shows the room's version ("version 10 · upgrade…"). It asks
  first: "This makes a new room and closes this one for good." The server makes a room of
  its current room version with this room's name, topic, settings and permissions; the
  messages stay in the old room; members have to follow by themselves (the old room shows
  them the way), and bots and integrations have to be added again. Then the new room
  opens. It is greyed, with the reason, for those whose permissions do not allow it, in a
  bridged room ("A bridged room can't be upgraded here.": a bridge may follow or may not,
  and that cannot be tried without a real chat), and while the room's permissions have not
  arrived yet.
- **Notices stand out** (both apps). An `m.notice`, as bridges send their error and status
  messages and bots their answers, shows in the muted colour with `· notice` after the
  sender's name and time, in the room and in its threads; a sender's notices and
  ordinary messages are not gathered under one header. `/notice <text>` sends one, with
  Markdown and mentions as any message; an edit keeps it a notice. **Send a notice** in the
  command palette (`Ctrl-P`; action `send_notice`, no default key) puts `/notice ` into the
  message box, keeping what you had typed for later, as **Jump to date** does with
  `/goto `. A server notice (`m.server_notice`) shows as a notice too.
- **Tables line up** (both apps). A table in a message (as matrix-rat sends your Markdown
  tables, and as other clients send theirs) draws as a grid with box-drawing borders, each
  column aligned as the table says, its cells wrapped inside their columns, when the pane
  is wide enough. Where even that is too narrow (on a phone, say), each row becomes a short
  block of `Header: value` lines. Until now a row's cells stood on one line, joined by
  ` │ `. A table is bounded as all remote input: 32 columns, 200 rows (400 in one
  message), 4096 bytes and 32 lines in a cell; what is left out is named in a muted line,
  such as `… (12 more rows, 3 more columns omitted)`.
- **Edit history** (both apps): **Message details** (`i`) of an edited message lists its
  versions under **History**, newest first, each with its time to the second, the newest
  marked `· latest` and the first `· original`. Only edits that the chat itself would
  accept count (by the message's sender, checked with the Matrix library's rules), each
  with a warning where its encryption is not fully trusted. At most 50 versions; a long
  one is cut at 8 lines (`v` shows the whole source). They are asked of the server page by
  page, at most 10 pages and 10 seconds, and where that stops short the list says so.
- **Playback speed** for voice and audio messages (both apps): `X` in the messages pane
  steps through 1× → 1.25× → 1.5× → 2× → 1×, as does a click on the speed on the audio
  bar, or **Playback speed** in the settings (`audio_speed` in the config); the pitch
  stays. With mpv it changes while the message plays; with ffplay from the next play (its
  `atempo` filter); with other players (`pw-play`, `paplay`, `aplay`, or a command of your
  own that is neither mpv nor ffplay) and over SSH it is greyed, with the reason ("needs
  mpv or ffplay"). The browser changes it while the message plays, and its lock screen's
  progress keeps pace.
- **A larger emoji picker** (both apps). `Alt-E`, or `r` on a message, opens a picker that
  takes 60% of the window, from 48×15 at 80×24 up to 84×30 (it was 44 columns wide at
  most); on a touch screen it is up to 72 columns and 24 rows, with larger cells. A
  **recently used** row comes first (after the ten quick reactions when you react), custom
  emoji included. A category bar (All, 😀 👋 🐾 🍎 🚗 ⚽ 💡 🔣 🏁, and ★ for your custom
  emoji where you have some) is clicked, or stepped through with `Alt-←` `Alt-→` (or
  `Shift-←` `Shift-→`); typing searches all of them. The recently used list holds at most 24 emoji, never
  message text, for your account on this device only (`recent-emoji.json`, see **Before
  you upgrade**; `mr.recent_emoji` in the browser's storage), and is removed at logout.
- **Files of up to 100 MiB from the browser, on a phone as on a computer.** The browser
  sends one file of up to 100 MiB, or your server's limit where that is smaller (1.5: 64 MB
  from a phone or tablet, 100 MB from a computer). A file over 50 MB is never held whole in
  the page: it is read in slices, encrypted as they come in an encrypted room (with the
  Matrix library's own encryption for attachments), gathered outside the app's memory, and
  uploaded on its own, around the send queue; then its message goes through the queue as
  any other. Its place at the end of the chat says "◌ encrypting…" and then "◌ uploading
  45%". What you write meanwhile goes out at once, and the file lands when it is done.
  `Del` on it, or **Cancel upload** in its menu, stops it and sends nothing; if it had just
  finished uploading, it is sent all the same, and the app says so ("holiday.mp4: the file
  had finished uploading; it was sent"). A file of 50 MB or less goes through the send
  queue as before.
  - **While the page is open only**: a big upload lives as long as the page, and the
    browser asks before you leave it. One that failed can be tried again (`Enter` on it,
    or **Try sending again**) while the page is open; after a reload, attach the file again
    (its message says so).
  - **Over the limit**, a file is refused before it is read: "film.mkv is 150 MB, too large
    to send from the browser (limit 104 MB). Send it with the terminal app instead." (100
    MiB are 104,857,600 bytes, see **Fixed**.) Where the server's limit is the smaller, the
    server's is named. Playing a video on a phone stays limited to 100 MB.
  - In headless Chromium a 70 MB file went up in one upload while the page's WebAssembly
    memory grew by about 2.2 MB, and another session decrypted it whole.
    Not yet tried on a real iPhone or iPad.
- **Notifications while the browser app is closed** (Web Push), where your account's server
  offers them. **Settings → Notifications when closed** (in the command palette too: type
  `push`) is off until you switch it on, on each device. It is offered only where your
  account's server names a push gateway for this app in its `/.well-known/matrix/client`
  (asked when the app starts with your account); elsewhere it is greyed: "Your server
  offers no push for this app". People on other servers get no push, and the gateway never
  sees anything of them.
  - Switching it on asks the browser to allow notifications (where it has not yet) and to
    subscribe at its push service (Apple's, Google's, Mozilla's or Microsoft's); then the
    app tells your homeserver to hand this device's notifications to the gateway. With
    push on, the subscription's address and keys go to your homeserver, which keeps them
    as this device's pusher.
  - **What a notification shows**: the room's name (or the sender's) and "New message from
    Bob", **never the message**, which the gateway never gets. One per room, replaced by
    the next, and gone when you open the room; a tap opens the app in that room. The unread
    count goes on the app's icon where the browser can show one. Your homeserver's push
    rules decide what is pushed (mentions, direct chats, …); the app's own Notifications
    and Do not disturb switches apply to the open page only.
  - Switching it off, logging out, or taking back the site's permission for notifications
    removes the subscription and tells the homeserver to stop.
  - **On iPhone and iPad** it needs iOS 16.4 or later and the app on the Home Screen
    (Share → Add to Home Screen); in Safari the setting says so ("Home Screen app only").
    Tried so far in headless Chromium against the gateway, not yet on a real phone or
    through a real push service.
  - The browser's doctor has a line for it, **Notifications when closed**.
- **`matrix-rat push-gateway`, for those who run a homeserver.** A homeserver does not push
  to a browser itself: it hands a notification to a push gateway, which passes it on to the
  browser's push service. `matrix-rat push-gateway` is such a gateway, in the same binary,
  for the browser app's pushers (app id `de.tergelius.matrix_rat.web`). It passes on who
  wrote in which room: the room's id and name, the event's id, the sender's display name
  and the unread count (names cleaned and cut to 64 columns). The message itself (the
  notification's `content`, in an encrypted room its ciphertext) is left behind unread,
  and a notification that brings only new counts is answered and not sent on (iOS takes a
  subscription away after a few pushes that show nothing). Each push is encrypted for that
  one browser (RFC 8291), so the push service sees only its size and time, and signed
  with the gateway's key (VAPID, RFC 8292).
  1. `matrix-rat push-gateway keygen /var/lib/matrix-rat-push/vapid.key` makes the key in a
     new file that only you can read (`0600`; an existing file is never overwritten) and
     prints its public key; `matrix-rat push-gateway public-key FILE` prints it again. Keep
     the file: with a new key, the subscriptions made for the old one stop working.
  2. `matrix-rat push-gateway run --listen 127.0.0.1:8787 --key FILE --subject
     mailto:you@example.org` serves until SIGTERM or `Ctrl-C` (then lets open requests
     finish, 15 seconds at most). It needs no login, no profile and no folder, so it can
     run as a user of its own (a systemd `DynamicUser`, the key handed over by
     `LoadCredential`); when its server fails it ends with a non-zero exit, for
     `Restart=on-failure`. `--subject` is how a push service can reach you: a `mailto:`
     address or an `https:` URL.
  3. Let your reverse proxy pass `https://<your server>/_matrix/push/v1/notify` to that
     address, **for the homeserver's own address only**. Homeservers refuse a gateway on a
     private or loopback address (Tuwunel's `ip_range_denylist`, Synapse's list of blocked
     ranges), so it has to be reached at a public HTTPS address; and whoever can post to
     it can have it send pushes signed with your key. With Caddy, a `remote_ip` matcher.
  4. Announce it in your server's `/.well-known/matrix/client`, beside `m.homeserver`:

     ```json
     "de.tergelius.matrix_rat.push": {
       "url": "https://matrix.example.org/_matrix/push/v1/notify",
       "vapid_public_key": "<the public key keygen printed>"
     }
     ```

  It sends only to Apple's, Google's, Mozilla's and Microsoft's push services. It tells the
  homeserver to drop the pushers the push service no longer knows (404, 410), and keeps
  those whose push service refuses the gateway's token (401, 403), so that a wrong key file
  never has every pusher deleted. Its log holds counts and kinds only, never an id, a name,
  an address or a key. `docs/PUSH-GATEWAY.md` has the rest (the limits on requests and
  answers).

## Changed

- **Sending from the browser: 100 MiB a file on a phone or tablet as on a computer**, or
  the server's limit where that is smaller (see **New**). The terminal app is unchanged.
- **For contributors.** Tuwunel 2.0 is retired from `scripts/dev-homeserver.sh`, as no
  NixOS channel carries it any more: `tuwunel` and `tuwunel-2.1` both run Tuwunel 2.1 from
  the host's nixpkgs, with their data in `target/dev-homeserver-tuwunel-2.1` (a 2.0
  folder, `target/dev-homeserver-tuwunel`, is never migrated, and can be deleted). The
  server tests run against Continuwuity and Tuwunel 2.1. The script prints the server's
  version, and both servers take uploads of up to 100 MiB. `scripts/dev-homeserver-clean.sh`
  also removes the test users' key backups and blanks their secret storage, so that no
  earlier run leaves a recovery key behind that no test has. The headless check puts the
  recovery popups away after every login without accepting one, and the poll server
  test's sticker shows a picture that is on the server. CI runs cargo-deny 0.22.3.
- **Bug reports and wishes** go to the issues of the GitHub mirror (the README's **Home
  and bug reports**), where the releases are too.

## Fixed

- **"Unlock encrypted history" no longer opens in the middle of typing.** When the app found
  that this device needs the recovery key, it opened the popup that asks for it at once,
  and what you typed went into its key field; an Enter tried it as the key. Now it waits
  until you pause typing (2 seconds) and until no other popup and no help is open, and its
  Enter counts only from 0.7 seconds after it opened. Opened by hand, it is there at once,
  as before. In both apps.
- **A file just over a limit no longer reads as the limit.** A refusal named both sizes
  rounded the same way, so a file a few bytes over a limit could read "is too large: 21 MB,
  the server takes up to 21 MB". Now the file's size is rounded up and the limit down: 100
  MiB reads "104 MB", and a file just over it "105 MB". In both apps.
- **A room's own custom emoji win over its spaces'.** When a room's own emoji pack loaded a
  moment after its spaces' packs, it was put after them, so a space's shortcode took the
  place of the room's own. A room's late packs now go before its spaces' (after the packs
  you use in all rooms), as the Matrix library orders them. 1.5 had this too.
- **A popup's left border** was missing on rows where an emoji or another wide character
  stood just left of it; that character is blanked now. In both apps.
- **Voice messages encoded by ffmpeg** (the terminal app, where `opusenc` is not installed)
  used Opus's mode for calls (`-application voip`); they use its general mode now, as 1.5
  meant for all voice messages (no processing meant for calls).

## Good to know (the browser)

- **What only the terminal app does**: search across all rooms (`Ctrl-G`), converting HEVC
  videos, local transcripts, translations and catch-up summaries, writing in `$EDITOR`,
  opening a picture or file in the system's viewer (`O`; the browser downloads the
  original), theme files of your own, exporting and importing room keys to a file
  (matrix-sdk 0.20 offers them only outside the browser, with a file path; unlock your
  history with the recovery key or by verifying from another device), and `serve`, `mcp`
  and `push-gateway`. Setting up key backup and recovery, and a new recovery key, work in
  the browser as in the terminal app.
- **Push needs your server's side**: a gateway and a `.well-known` entry (see **New**). On
  servers that do not announce one, the setting stays greyed.
- **A big upload needs the page**: it goes while the page is open, and a reload loses the
  file (attach it again). Small files keep the send queue's retries.
- **Not yet**: calls, and converting HEVC videos in the page; both moved to a later
  version.
- **Size**: the first visit loads about 7.38 MiB compressed (7.06 MiB for the 18.23 MiB
  WebAssembly module; 18.76 MiB uncompressed across 16 published files); later visits
  start from the browser's cache.
- **Testing**: 2,761 unit tests (`matrix-rat` 7, `matrix-rat-engine` 2,575, `matrix-rat-web`
  179, plus 3 unit and 6 doc-tests in vendored `ratzilla`), 92 tests against a real
  homeserver (the whole server suite passing in one run on Continuwuity 26.11 and in one on
  Tuwunel 2.1), 37 browser-tool tests and 28 tests of the release workflow, and 367 headless
  Chromium checks (0 CSP violations, 0 console errors). Not yet tried on a real iPhone or
  iPad: push and big uploads.
  New among them: notices drawn at 80 and 40 columns, and `/notice` sent and edited; tables at every width from 2 to 80 columns, with hostile cells; the
  edit history's validity rules; the recently used emoji's file; the upgrade and the
  replaced rooms' list; identity warnings in many rooms at once; the recovery key's
  steps, its file and its leave guard; the push gateway against RFC 8291's own example and
  a fake push service; a big file's slices, their encryption and the cancel; and the
  refusals' rounding at and just over each limit.

## Dependencies

- `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base` and `matrix-sdk-indexeddb` stay pinned
  at `=0.20.0`.
- **ratatui-image 12.0.0** (from 11.1.0). Pictures are still sent to kitty inline, as
  before; each placement now names its size in cells.
- **New, for `matrix-rat push-gateway`** (the terminal app's binary only): RustCrypto's
  `p256` 0.14.0 (ECDH and ECDSA on P-256) and `aes-gcm` 0.11.1, which bring `crypto-bigint`,
  `ecdsa`, `elliptic-curve`, `ff`, `ghash`, `group`, `polyval`, `primefield`,
  `primeorder`, `rfc6979`, `sec1` and `wnaf`. `axum` 0.8.9 serves the gateway's one route;
  the engine names it now, and it was in the tree already (the SDK's login server).
  `hkdf`, `sha2`, `base64` and `getrandom` are named for the terminal build too, at the
  versions the tree has.
- **The lock file was refreshed** within the declared ranges: 38 crates move to a newer
  version (39 with ratatui-image), among them serde 1.0.230, comrak 1.4.0, rustls 0.23.49,
  hyper 1.13.1, jiff 1.1.1, chrono 0.4.46, tracing-core 0.1.37, unicode-segmentation
  1.14.0, and pxfm 0.2.1 and r-efi 7.2.0 through crates that took them (r-efi is for UEFI,
  never built). No crate leaves the tree. `serde_json` stays at 1.0.157.
- CI checks the dependencies with cargo-deny 0.22.3 (from 0.22.2), its download checked by
  its SHA-256.
