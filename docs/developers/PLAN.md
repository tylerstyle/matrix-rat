# matrix-rat: plan and state

What matrix-rat is for, what each release brought, what comes next, and where its limits are. How it is
built is in [ARCHITECTURE.md](ARCHITECTURE.md), why it is as it is in [DECISIONS.md](DECISIONS.md).

Last brought up to date: 2027-01-02, with 1.9.8 (§2); releases up to 1.9.8.

## 1. What it is for

A Matrix client for the terminal and the browser that is easy to use with the mouse and fast with the
keyboard. Its goals:

- **A fixed, readable layout:** room list, chat, message box, status line. In a narrow window one pane
  fills it.
- **The mouse is a first-class way in,** and everything works by keyboard too.
- **Few keys, none modal, all rebindable,** with a help window and a command palette.
- **Settings in the app,** written back to the config file.
- **Themes:** semantic theme files, built-in palettes, light and dark in pairs, live reload.
- **Pictures** in the terminal and the browser.
- **Correct Matrix:** encryption with verification and recovery, login by the browser, sliding sync,
  replies, edits, reactions, threads, spaces, receipts.

Not goals: calls inside the app for now (§3), widgets, creating or deactivating accounts, a Windows
build. [DECISIONS.md](DECISIONS.md#not-wanted) has the longer list.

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
| 1.9.3 | 2026-12-27 | Fixes, a better emoji window, and the first round of tidying up inside |
| 1.9.4 | 2026-12-28 | Messages that waited in an ended session come back, changes no longer take back those of others, and the second round of tidying up |
| 1.9.5 | 2026-12-29 | What is sent goes out in order, waits where it should, and comes back when it cannot go |
| 1.9.6 | 2026-12-30 | Files on their way can be taken back, the question before leaving names what would be lost, and the code is divided by subject |
| 1.9.7 | 2026-12-31 | What waits and what was refused says so, errors stay in sight on small screens, and paging back in the browser no longer stands still |
| 1.9.8 | 2027-01-02 | Drafts are saved while you type and survive a session that ends at a bad moment, and on a phone the keyboard stays and a tap means what the finger touched |

Each release is a tag, a release with notes, archives for x86-64 and ARM64 Linux, the browser app's
archive with its checksums, and the packages in the NUR with a binary cache.

**How big it is.** About 729,000 lines of Rust with its tests (at 1.9.8).

At 1.9.8, 7311 tests run by themselves, and 193 only when they are asked for: 173 of these need a real
homeserver, 17 are measurements, and three have a use of their own. There are 106 tests of the browser
build's tools, 31 of the release workflow, 22 of the fuzz runner, 20 of the typing measurement, 755
headless browser checks (21 more around a deliberate crash) and 229 in Firefox, 8 scenarios of the
worker in a real browser, and 18 fuzz targets run 30 minutes each before the release.

**How a release is made.** On the commit that is to be released: the new version in `Cargo.toml`,
`scripts/check.sh`, the server tests on both homeservers, the checks in Firefox, the worker's scenarios
in a browser, the fuzzers and the Nix build. The pages for users are compared with what the app does.
Then comes the tag, and Forgejo builds the release from it.

## 3. What comes next

There are no dates.

**For 2.0**

- **Calls.** Today the app shows that a call runs or rings, can decline it, and opens the room's link in
  the browser. What was found for more: Tuwunel hands out LiveKit tokens itself (MSC4195) but still
  needs LiveKit and a TURN server beside it; Element Call could run as an embedded widget (matrix-sdk's
  `experimental-widgets`, to be tried in the browser build first), and the terminal's `V` would open
  that; LiveKit's own Rust SDK in the terminal was not pursued, as it brings a prebuilt WebRTC of over
  150 MB. Element Call cannot reach bridged contacts.
- **Search across all rooms in the browser** and on the phone (the index is native only today).
- **Sharing a photo from any Android app** into matrix-rat.
- **Custom tags, sorting and sections** in the room list.

**Later, or by demand**

- Gallery messages (MSC4274), server ACLs in the room settings, other languages.
- Converting HEVC videos in the browser (WebCodecs). Desktop Firefox and computers without HEVC hardware
  cannot play what an iPhone sends.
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

- The browser decoding avatars and custom emoji itself; then the Rust picture code can leave the wasm.
- A download of encrypted files that needs less memory, a leaner `serve`, moving the native store key
  off PBKDF2 (it cannot open an existing store, so only with the user's word).
- Moving the terminal-only code out of the engine.
- A room's preview reads its sender's profile even where no name is shown; skipping it needs our own
  conversion of the SDK's latest event.
- To watch: the stable form of sliding sync (MSC4186). Its answers no longer carry the server's
  notification counts, so what reads them has to be looked at when the SDK moves over.

What was turned down is in [DECISIONS.md](DECISIONS.md#not-wanted).

## 4. Known limits

**In use**

- A declined invitation that a late sync answer brings back is shown again: it cannot be told from a new
  one.
- Signing another session out, on a homeserver with an authentication service, goes through that
  service's page; the app only links there.
- Room keys cannot be exported or imported in the browser. There the history is unlocked with the
  recovery key or by verifying from another device.
- Resetting the whole encryption identity (every device and the recovery key lost) needs another client,
  such as Element.
- In the browser the page stops if loading older messages panics inside the SDK. In the terminal it is a
  failed load ([why](SDK-WORKAROUNDS.md#loading-messages-and-keeping-up-with-the-server)).
- Messages can stay on "sender not confirmed" in two cases: an encryption session that broke less than
  an hour ago waits until it is older, and the first message of a new session that cannot be decrypted
  while an old one exists is not noticed.

**The agent channel** ([what counts as new, and when an answer is not complete](../AUTOMATION.md))

- `matrix-rat listen` does not say when an answer that arrived during a gap in the sync is loaded later.
  In a room that shows no message within three pages when it begins, it can print loaded history as new,
  once. The MCP tools do neither.
- A long `wait_for_message` is a row of short ones. If `serve` stays away, the wait ends with "nothing
  new", and only the next call says what is wrong.

**Never tried for real**

- The ARM64 binary on ARM hardware (it ran under emulation), and running under WSL.
- Verification by another person in a direct chat between two real devices.
