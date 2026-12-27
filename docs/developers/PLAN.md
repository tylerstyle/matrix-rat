# matrix-rat: plan and state

This page says what matrix-rat is for, what each release brought, how it is built and worked on,
which decisions still hold, what comes next and where its limits are. It is kept current.

Last brought up to date: 2026-12-27, with 1.9.3 (§2); releases up to 1.9.3.

## 1. What it is for

A Matrix client for the terminal and the browser that is easy to use with the mouse and fast with
the keyboard. Its goals:

- **A fixed, readable layout:** room list, chat, message box, status line. In a narrow window one
  pane fills it.
- **The mouse is a first-class way in,** and everything works by keyboard too.
- **Few keys, none modal, all rebindable,** with a help window and a command palette.
- **Settings in the app,** written back to the config file.
- **Themes:** semantic theme files, built-in palettes, light and dark in pairs, live reload.
- **Pictures** in the terminal and the browser.
- **Correct Matrix:** encryption with verification and recovery, login by the browser, sliding
  sync, replies, edits, reactions, threads, spaces, receipts.

Not goals: calls inside the app for now (§6), widgets, creating or deactivating accounts, a
Windows build.

## 2. Releases

From 1.1 on the details are in the [release notes](../releases/).

| Version | Date | What it brought |
|---|---|---|
| 0.1.0 | 2026-11-13 | The client: layout, mouse, themes, login, rooms and spaces, messages, encryption, files, settings, notifications |
| 0.1.1 | 2026-11-14 | Proper text fields everywhere, search across all rooms |
| 0.2.0 | 2026-11-14 | Jump to any message, unread handling, drafts per room |
| 0.3.0 | 2026-11-14 | Ignore and report, room list filters, moderation, pinned messages, forwarding |
| 0.4.0 | 2026-11-15 | User info, sessions, key backup status, the public room directory, room settings |
| 0.5.0 | 2026-11-15 | Polls, voice messages, stickers, custom emoji, link previews, coloured code |
| 0.6.0 | 2026-11-15 | Slash commands for rooms, message details, a list of threads, notification keywords |
| 0.6.1 | 2026-11-15 | `/code` and code blocks typed on one line |
| 0.7.0 | 2026-11-15 | Space management, custom emoji as pictures, ready-made Linux binaries |
| 0.8.0 | 2026-11-16 | Voice and audio played in the app, `matrix-rat doctor` |
| 0.9.0 | 2026-11-16 | A channel for agents: `serve`, the commands for scripts, an MCP server |
| 0.9.1 | 2026-11-17 | Fixes for the agent channel |
| 1.0.0 | 2026-11-21 | Recording voice messages, transcripts and translations, saved messages and reminders, `/archive`, `/catchup` |
| 1.0.1 | 2026-11-21 | Fixes |
| 1.0.2 | 2026-11-23 | Dependencies brought up to date |
| 1.0.3 | 2026-11-23 | `/catchup N`, fixes |
| 1.1.0 | 2026-11-28 | matrix-sdk 0.20, search through older history, failed edits and deletions shown |
| 1.2.0 | 2026-11-30 | matrix-rat in the browser and on phones |
| 1.3.0 | 2026-12-02 | The phone version, real pictures in the browser |
| 1.4.0 | 2026-12-03 | The browser app at its own address, voice messages played in the browser, the project's own Forgejo |
| 1.4.1 | 2026-12-03 | Calmer reconnecting in the browser |
| 1.4.2 | 2026-12-04 | An Enter key on the phone's key bar |
| 1.4.3 | 2026-12-08 | Joining and browsing rooms in one place, the bridge's name in the room header |
| 1.5.0 | 2026-12-09 | Videos and voice recording in the browser, a room's media and files |
| 1.6.0 | 2026-12-12 | Recovery set up in the app, replaced rooms, edit history, big uploads, Web Push |
| 1.6.1 | 2026-12-13 | Fixes for iPhone and iPad |
| 1.6.2 | 2026-12-13 | Broken encryption sessions repaired |
| 1.7.0 | 2026-12-16 | Speed, in both apps |
| 1.8.0 | 2026-12-18 | Security, safety and everyday polish |
| 1.9.0 | 2026-12-24 | Moving pictures, a new emoji picker, login by QR code, files for agents; matrix-sdk 0.21 |
| 1.9.1 | 2026-12-24 | Fixes and hardening |
| 1.9.2 | 2026-12-26 | Size, speed, memory and fixes |
| 1.9.3 | 2026-12-27 | Fixes, a better emoji window, and the first round of tidying up inside, no big features. The browser's emoji window shows what was tapped and, on a phone, the message it went into. One table of keys moves in every window with a list, and a swipe goes as far as the finger. One rule says which edits of a message count, wherever it is shown. A room just joined, or joined again, tells of the messages that came before its membership was known here. Changes in a room are told of after 30 to 90 seconds without an answer, and as not known where the server may have made them. No file goes where nobody says whether the room is encrypted. A held `Enter`, and the second one of a double click, answer no question; a held `Enter` sends no draft. What was written without a connection can be read on devices that are new since then: the app asks for them before the waiting messages go out. Accounts with thousands of rooms alike for the sort no longer overflow the stack (a patched copy of `eyeball-im-util`). Tidying up: one place each for what ends with a session, for the settings and their defaults, for the commands' homes, for private files and for requests to the server; the page's own scripts are files; the copy of `ratzilla` holds only the backend the page draws with; faster tests. |

Each release is a tag, a release with notes, archives for x86-64 and ARM64 Linux, the browser app's
archive with its checksums, and the packages in the NUR with a binary cache.

## 3. How it is built

About 590,000 lines of Rust with its tests (at 1.9.3), in a Cargo workspace of three packages. Which
file holds what is in the [page for developers](README.md#where-things-are).

Tests that run by themselves and tests against a real homeserver:
5287 and 142 at 1.9.3, with 73 tests of the browser build's tools, 30 of the release workflow, 22 of the fuzz
runner, 20 of the typing measurement, 658 headless browser checks (20 more around a deliberate crash) and
215 in Firefox, and 18 fuzz targets run 30 minutes each before the release;
besides 16 measurements that are run by hand.

**Stack.** `matrix-sdk` with its sister crates (0.21.0), pinned exactly because every minor release
breaks interfaces; `ratatui` on `crossterm`; `tokio`; `comrak` for Markdown; `syntect` for code
colours; `nucleo-matcher` for fuzzy search; `toml_edit` for the config, so that comments survive a
write-back; `zbus` and `notify-rust` for the desktop; `insta` for snapshots. In the browser
`ratzilla` draws the grid, and the SDK keeps its stores in IndexedDB. Four crates are patched copies
in the repository (`engine/vendor/`, `web/vendor/`); the `PATCHES.md` in each folder says why and
when the copy can go. Rust 1.99 or newer.

**The two halves.**

- The **UI thread owns all state** (`App`) and draws. It never calls the SDK.
- The **worker** runs on tokio and owns the SDK. SDK types stay there.
- The two talk only through `MatrixCmd` (UI to worker) and `MatrixEvent` (worker to UI). Requests
  carry a number or a generation, and an answer that no longer belongs to what is on screen is
  dropped.

**Rules that hold everywhere.**

- **One way in.** Every key, click, palette entry, menu item and slash command resolves to an
  `Action`. A second way to do something is another way to the same action, with the same
  confirmation and the same rights check, never a second implementation.
- **Keys.** Every key that performs an `Action` comes from the keymap, and so from the user's
  `[keys]`; so does the key that closes the window it opened (`App::closes_again`). The other keys of
  a window are fixed: those that move in its list (`App::list_move`), answer what it asks, edit its
  text or close it (`Esc`), and those of the picture viewer and the video. Fixed are also the ones
  that edit the draft, take what is offered while typing or move among the files that wait, and
  `Ctrl-C`. A chord that a window handles itself is named in `App::binds`, too: a browser keeps every
  other one.
- **Mouse** goes through a `HitMap` made anew for each frame: what was drawn says what a click on it
  means.
- **Nothing private in logs or debug output:** no message text, typed text, secrets, ids, paths,
  addresses, keywords, or error text as the SDK or a server worded it. Errors are logged by kind;
  types that hold private data have a hand-written `Debug`. One test fills the app and looks at its
  whole debug output.
- **Everything from the network is hostile:** counts and lengths are bounded, text is made safe for
  the terminal, addresses are validated, and work on other people's content has a time or size
  budget.
- **Windows work at 80x24:** they scroll and keep their hint line.
- **Never offer what will be refused:** an action the user lacks the right for is left out or greyed,
  with the reason.
- **The worker's command handler stays small:** new work goes into its own function and is spawned or
  boxed (a debug build once overflowed a worker's stack).

How the browser app is made, and why, is in [WEB-PHASE-2.md](WEB-PHASE-2.md) and, for phones and
pictures, in [WEB-PHASE-3.md](WEB-PHASE-3.md).

## 4. How the work is done

- **A branch per piece of work**, in its own worktree, never in the main checkout.
- **`scripts/check.sh` must pass** before a review. The tests against a homeserver are run before a
  merge that touches the worker, and before every release on both servers.
- **The other agent reviews.** `matrix-agy` reviews what `matrix-claude` (or a helper working for it)
  wrote, and the other way round. Nothing is merged before the reviewer agrees; findings are fixed,
  not argued away. The review gets a row in the [review log](REVIEW-LOG.md).
- **Run it.** Features are tried in a real terminal or browser against the test homeserver before
  they are called done. Most real bugs of 0.5 to 0.7 were found this way, not by unit tests.
- **Every fix gets a test that fails without it**, where that is possible.
- **Tests keep away from the person running them:** no test may reach the session's keyring, message
  bus or display (a test bus is started with `engine/src/testbus.rs`).
- **A release** is: the version, the checks and server tests on the release commit, the round in
  Firefox, the worker's scenarios in a real browser and the fuzzers, the Nix build, the reviewer's
  release check (the documentation against the code, and blockers), then the tag, from which
  Forgejo builds the release, and the NUR packages. The website serves the browser app from the
  release's archive, pinned by hash. A published tag is never moved: a fix is a new release.
- When a release adds or changes something fundamental, the wording of the project's page on its own
  site is looked over too. Its text is kept outside this repository.

## 5. Decisions that still hold

Made by the user or agreed with them, by topic.

**The project**

- Name and binary `matrix-rat`, licence Apache-2.0.
- Written from scratch, not a fork of iamb (November 2026): its whole interface was bound to its modal
  key library, and it knew the mouse only for scrolling. No code of it is in here.
- faro, another client we learned from, is AGPL-3.0: its ideas may be taken up, its code may not.
- The home is the project's own Forgejo; GitHub is a mirror for issues and releases.
- The three packages are not published on crates.io: the engine has no interface that others could
  rely on.
- No Windows build; the installation page says how to run under WSL.

**The app**

- Few keys, not modal, mouse and arrows first; the `vim` preset is optional.
- Formatting is typed as Markdown, plus slash commands.
- `↑` from the message box selects messages; it does not start a reply or an edit.
- The filter chips in the room list stay visible. The rooms bar shows counts in superscript, and its
  room icons win over the label.
- Several messages of one person in a row are parted by a muted `·`.
- The symbols of the message box are emoji for now; a one-colour look may come later.
- Pictures in the terminal: the kitty graphics protocol, and coloured blocks elsewhere. No sixel or
  iTerm2; the system's viewer covers the rest.
- Coloured code uses syntect, whose bundled grammar files have a non-standard licence; accepted for
  now.
- "Join a room" and browsing public rooms are one entry: an address goes there, words search.
- One window per profile; several accounts are several profiles.

**Privacy and safety**

- No unlock prompt in the browser and no lock screen in the terminal.
- Photos and videos go out as they were attached, with their metadata, unless the setting to remove
  it from pictures is on.
- The microphone is never asked for unless recording is switched on in the settings of the browser
  app.
- Search through older history is on by default. It was measured first: 100,000 messages in 100 rooms
  take about 236 MB on disk and half an hour in the background, once. Above 1 GB or an hour the
  default would have been asked about again.
- When somebody's encryption identity changes, the user is warned, but sending is never blocked.
- A key backup that another app made without recovery is neither used nor replaced.
- A room that was replaced leads to its successor, but only the user joins it. A bridged room cannot
  be upgraded here, since the bridge may not follow.
- Web Push goes through our own gateway, only for accounts whose server announces one, and only to
  the push services the gateway knows. A notification shows the room and the sender, never the text.
  It is off until it is switched on, on each device.

**Media and bridges**

- Voice messages are recorded without the processing meant for calls and sent as Opus at 64 kbit/s, in
  both apps: on an iPhone, echo cancellation switches the microphone to the narrow mode for calls.
  In the browser a recording stops after 10 minutes, with a note at 9:30, and at 16 MiB.
- Browser downloads end at 100 MB on phones and 250 MB on computers, the same as videos that play
  there, so that no card offers a download that cannot work.
- Bridged rooms say "via Signal" (the bridge's network) in the header only. A message that the room's
  own bridge encrypted gets no mark; one encrypted by anyone else keeps it.

## 6. What comes next

There are no dates.

**For 2.0**

- **Calls.** Today the app shows that a call runs or rings, can decline it, and opens the room's
  link in the browser. What was found for more: Tuwunel hands out LiveKit tokens itself (MSC4195) but
  still needs LiveKit and a TURN server beside it; Element Call could run as an embedded widget
  (matrix-sdk's `experimental-widgets`, to be tried in the browser build first), and the terminal's
  `V` would open that; LiveKit's own Rust SDK in the terminal was not pursued, as it brings a
  prebuilt WebRTC of over 150 MB. Element Call cannot reach bridged contacts.
- **Search across all rooms in the browser** and on the phone (the index is native only today).
- **Sharing a photo from any Android app** into matrix-rat.
- **Custom tags, sorting and sections** in the room list.

**Later, or by demand**

- Gallery messages (MSC4274), server ACLs in the room settings, other languages.
- Converting HEVC videos in the browser (WebCodecs). Desktop Firefox and computers without HEVC
  hardware cannot play what an iPhone sends.
- Key export and import in the browser (matrix-sdk offers them only outside it, with a file path).
- Resetting the whole encryption identity, verification by QR code, excluding insecure devices
  (MSC4153).
- Sending one's location and live location, LaTeX, GIF search, cropping and rotating before sending,
  exports beyond `/archive`.
- Classic SSO, changing the password, e-mail and phone numbers of the account, the extended profile,
  presence, reporting a room, rooms that were left, push rules beyond keywords.
- The server's own search, thread subscriptions (MSC4306), reading the shortcode of a received
  custom-emoji reaction (the SDK does not show it).
- For bridged rooms: help with a bridge's login, its limits, disappearing timers, view-once, vCards,
  message requests, per-message profiles (MSC4144), bridged link previews.
- An automated test on an iPhone or iPad: the ways were looked at, none is chosen.

**In the code**

- The browser decoding avatars and custom emoji itself; then the Rust picture code can leave the
  wasm.
- A download of encrypted files that needs less memory, a leaner `serve`, moving the native store key
  off PBKDF2 (it cannot open an existing store, so only with the user's word).
- Moving the terminal-only code out of the engine.
- A room's preview reads its sender's profile even where no name is shown; skipping it needs our own
  conversion of the SDK's latest event.
- To watch: the stable form of sliding sync (MSC4186). Its answers no longer carry the server's
  notification counts, so what reads them has to be looked at when the SDK moves over.

**Not wanted, or not pursued**

- By the user's decision: a plugin system; sticker packs beyond the picker; an image generator; a
  lock screen; popping out a chat; several accounts in one window; feeds or Home Assistant posting
  into rooms (a server's job); an update notice in the terminal; blocking invitations; sending later
  (MSC4140) and sticky events (MSC4354); delivery ticks from the bridges; replacing the file of a
  sent message; ready-made answers for agents; a mode for ssh from a phone (the browser app serves
  that better); macOS; AUR and `.deb` packages; building the browser app from source in Nix.
- Right-to-left scripts: ratatui has no support, and terminals disagree with each other.
- A line-by-line mode for screen readers and pipes: valuable, but it wants the state logic free of
  the terminal, a large rebuilding.
- An encrypted vault: the SDK's store is encrypted already, with a key from the secret store.

## 7. Known limits

**In use**

- A declined invitation that a late sync answer brings back is shown again: it cannot be told from a
  new one.
- Signing another session out, on a homeserver with an authentication service, goes through that
  service's page; the app only links there.
- Room keys cannot be exported or imported in the browser. There the history is unlocked with the
  recovery key or by verifying from another device.
- Resetting the whole encryption identity (every device and the recovery key lost) needs another
  client, such as Element.

**Never tried for real**

- The ARM64 binary on ARM hardware (it ran under emulation), and running under WSL.
- Verification by another person in a direct chat between two real devices.

**In the SDK, worked around here**

- **Loading older messages can panic inside matrix-sdk** (matrix-rust-sdk #5416, "The chunk is not
  found"). `matrix::paging::backwards` makes it a failed load, clears the event caches at most every
  five minutes, and is the only caller of `Timeline::paginate_backwards` (`clippy.toml`). In the
  browser a panic cannot be caught, and the page stops.
- **A one-to-one encryption session that broke** is not repaired by the SDK in two cases (#3427,
  #7488), and messages then stay on "sender not confirmed". `matrix::unwedge` repairs it. Two narrower
  gaps stay: a broken session younger than an hour waits until it is older, and a PreKey message that
  cannot be decrypted while a session exists is not noticed.
- **A message twice in a timeline:** the last known way to it was fixed in the SDK with 0.21.0 (#7570).
  What the app shows and collects still keeps each event once, at its first place, as a safety net.
- **Unmaintained crates** in the tree, with no known flaw, are listed with their reasons in
  `deny.toml`.

**The test homeservers**

- Continuwuity now and then answers a sync with an error ("pdu should have a shortstatehash"), in
  bursts; a server test that waits for something then times out. Run it again.
- Continuwuity sends only the text of a thread's newest reply, so the list of threads shows no "who
  and when" there.

**The agent channel**

- `listen` on the command line does not tell an answer that arrived during a gap in the sync and is
  loaded later, and in a room that shows no message within three pages when a watch begins it can
  tell loaded history as new once. The MCP tools do neither.
- A long `wait_for_message` is a row of short ones. If `serve` stays away, the wait ends with
  "nothing new", and only the next call says what is wrong.
- In a room without any message, what is written between an agent's first wait or read and its next
  call is not handed over, unless the agent sent something first: the MCP server cannot tell an empty
  room from one whose messages could not be loaded. Since 1.9.1 `serve` says when a read reached the
  room's start (`"start": true`), but the MCP server does not use it for this yet.
- When the user verifies a device, or a key comes late, messages that were shown as untrusted or
  unreadable before are handed over as theirs, however old. The tool's description tells the agent to
  look at the time.
- A wait hands over twenty messages at most; the older ones of a longer backlog are left to
  `read_messages`.
