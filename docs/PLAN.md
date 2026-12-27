# matrix-rat: plan and state

A mouse-friendly, themeable Matrix client for the terminal and (since 1.2.0) the browser, built
on ratatui.

This file says where the project stands, how it is built and worked on, what was decided, and
what comes next. It is kept current. Two things that used to live here have their own files:

- the plan as written before any code existed: [`docs/history/original-plan.md`](history/original-plan.md);
- the log of every review: [`docs/REVIEW-LOG.md`](REVIEW-LOG.md), with the reviews in
  [`docs/reviews/`](reviews/).

Last brought up to date: 2026-12-27, with 1.9.3 (§2); releases up to 1.9.3 (the plan of 1.7 is §6.1). The plans of 0.8 and
0.9 moved to [`docs/history/`](history/) on 2026-11-20, the road to 1.0 on
2026-11-21, the plan of 1.1.0 on 2026-11-28, the plan of 1.2.0 on 2026-11-30, the plan of
1.3.0 on 2026-12-02, the plan of 1.4.0 on 2026-12-04, the plan of 1.5.0 on 2026-12-11, the plan of
1.6 on 2026-12-16.

## 1. What it is for

| Goal | State |
|---|---|
| A fixed, readable layout: room list, chat, composer, status line | Done. Below 60 columns, or with `Ctrl-B`, one pane fills the window. |
| The mouse is a first-class way in; everything also works by keyboard | Done. Every click and every key resolves to the same actions. |
| Few keys, none modal, all rebindable; a help overlay and a command palette | Done. A `vim` preset exists. |
| Settings in the app, written back to the config file | Done. |
| Themes: semantic theme files, built-in palettes, a theme that follows the terminal, dark/light pairing, live reload, templates for wallpaper-driven tools | Done: thirteen built-in themes, templates for Noctalia, matugen, wallust, pywal. |
| Pictures in the terminal | Done for the kitty graphics protocol, with coloured blocks elsewhere. Other protocols: decided against for now (§5). |
| Correct Matrix: encryption with verification and recovery, browser login, sliding sync, replies, edits, reactions, threads, spaces, receipts, typing | Done, with the limits listed in §7. |

Not goals: calls, widgets, creating or deactivating accounts, a Windows build.

## 2. Releases

| Version | Date | What it brought |
|---|---|---|
| 0.1.0 | 2026-11-13 | The client: layout and mouse, themes, password and browser login, room list with spaces, timeline with replies, edits, reactions and threads, Markdown composer with completions, encryption (verification, recovery key), pictures and files both ways, settings, key-binding editor, command palette, notifications. |
| 0.1.1 | 2026-11-14 | Proper text inputs everywhere, search across all rooms, install from the NUR with a binary cache. |
| 0.2.0 | 2026-11-14 | Jump to a message that is not loaded (Matrix links, replied-to messages, search hits), unread handling with a "new" line, a notification click opens its room, drafts per room. |
| 0.3.0 | 2026-11-14 | Ignore and report, room list filters, moderation basics, pinned messages, forwarding, the window comes to the front after a notification click, `↑` from the composer selects messages. |
| 0.4.0 | 2026-11-15 | User info and own profile, sessions (rename, verify, sign out), key backup status, key export and import, reasons for undecryptable messages, the public room directory with previews, room settings for admins. |
| 0.5.0 | 2026-11-15 | Polls, voice messages, audio and video (played by the system), places, stickers, custom emoji as text, link previews, coloured code blocks, copying one code block, writing in `$EDITOR`, the icon and a launcher entry. |
| 0.6.0 | 2026-11-15 | Room commands (`/join`, `/kick`, `/topic`, …), message details with the event source, a list of a room's threads, notification keywords, do not disturb, pasting a picture from the clipboard, `NO_COLOR`, a high-contrast theme. Logs no longer hold raw error text. |
| 0.6.1 | 2026-11-15 | A code block typed on one line keeps its code; `/code`. |
| 0.7.0 | 2026-11-15 | Space management, custom emoji as pictures and in reactions, `O` for the system's viewer, `Ctrl-B` for the room list, ready-made Linux binaries, running under WSL described. A room that was left stays gone; a muted room shows as muted at once. The rest of the debug output is free of private data. |
| 0.8.0 | 2026-11-16 | `Esc` closes one layer at a time, down to "no chat open"; voice and audio messages played inside the app (a player on the system, pause and seek with mpv); `matrix-rat doctor`; unread count in the window title; a config with one bad value still starts. |
| 0.9.0 | 2026-11-16 | A channel for agents: `matrix-rat serve` without the screen on a bot account, `rooms`/`send`/`read`/`listen` for scripts, and an MCP server bound to one room with which a coding agent asks a question and waits for the answer (only a verified sender counts unless told otherwise). A playing message shows as playing in its thread too, and a long file name goes on over its rows; the doctor keeps key names in one piece. Build checks: no blocking call without a stated reason, `cargo deny` in CI. |
| 0.9.1 | 2026-11-17 | `serve` ends with exit code 78 when the profile needs a login, so a service can restart after a real failure; a `wait_for_message` that is already waiting finds an answer loaded late; a first read no longer keeps unverified history for later. |
| 1.0.0 | 2026-11-21 | Voice messages recorded in the composer (listened to before sending), a rooms bar above the chat while the room list is out of sight, local transcripts (`W`) and translations (`L`) under messages, saved messages and reminders (`b`, `B`), `/archive` to Markdown, `/catchup` through a summary command of your own, `--from` once for each account of the user, `MATRIX_RAT_AGENT_NAME` for `mcp`. The passes of 6.2: fewer threads, open files and wakeups, memory that levels off over a day, timeline changes and drawing many times faster; a swarm review of the whole code with every verified finding fixed; people who share a name told apart (colours follow the account); paging that never stalls and no hidden history; no wildcard matches on our own enums. |
| 1.0.1 | 2026-11-21 | No more quitting two seconds after opening a room (a repaint asked the terminal for its cursor while the event stream held its reader); an error exit shuts the worker down first. Nothing lights up under the mouse pointer any more, and the terminal reports only clicks, the wheel and drags. comrak 1.0, clap 4.6.8, zeroize 1.9.2; the release workflow on checkout v7, upload-artifact v7, download-artifact v8. |
| 1.0.2 | 2026-11-23 | Dependencies brought up to date: url 2.5.9 (RUSTSEC-2026-0592), comrak 1.2.0 (slow parsing of some tables, autolinks and strikethrough runs fixed), zbus 6.5, clap 4.6.9 and 37 more compatible updates (one crate fewer); `cargo deny` looks for unmaintained crates in the whole tree again (cargo-deny 0.22 in CI). |
| 1.0.3 | 2026-11-23 | `/catchup N` summarises the last N messages of the open room (1 to 300), read or not, and moves no read marker. Over ssh, where themes come down to 256 colours, the room cursor shows again: each colour goes to the nearest of cube and grey ramp, shades that differed stay apart, and a `›` marks the cursor while the room list has focus. A message that matrix-sdk-ui 0.19.1 delivered twice is collected once, at its first place, so the newest of a summary are the newest. Every settings hint is whole in its two lines (nine were cut, the translate and summary commands' privacy notes among them). No half emoji box before the read marker; a custom emoji picture that failed is tried again after a pause; names stop at the 255 bytes a server takes. |
| 1.1.0 | 2026-11-28 | matrix-sdk 0.20 (pinned exactly again; the stores are migrated, so no way back to 1.0.x; search lists the newest matches first) and every dependency up to date (Rust 1.99, notify 9, signal-hook 0.4). Search history: every room fetched back about three months in the background, so search across all rooms finds older messages (on by default; for 100,000 messages about 230 MB and half an hour, once; later starts read the store in seconds; what a quit left unsearchable is made searchable at the next start). An edit, a deletion or a reaction that could not be sent shows "✕ … not sent" (a ✕ on a reaction), `Enter` tries it again and `Del` throws it away (a failed deletion keeps the message); what waits behind it says "◌ waiting". A deleted message says why and who deleted it; "Delete with a reason…". A muted `·` parts the messages of one person in a row. A device verified without the signing keys says so and offers "Verify again" or the recovery key; the Compare screen asks for the old device first. The log keeps the libraries out. Fixed: your name for one room before the sync has the room's state, and after a rename elsewhere; the SDK's panic while loading older messages. |
| 1.2.0 | 2026-11-30 | matrix-rat in the browser and on phones at https://tylerstyle.github.io/matrix-rat/ (built from the tag by CI, its checksums published): the same app, keys and themes, as WebAssembly drawn by ratzilla; the session and its encrypted stores stay in the browser; log in by password or by the browser (OAuth); it starts offline, offers each update in a bar, notifies while the page is open, lets one tab hold the session (**Use here** hands it over) and installs as an app; pictures in half blocks, picture avatars. On phones a key bar (Paste, Esc, Tab, Ctrl, Alt, the arrows, the palette), a Send block, typing through the phone's own keyboard, and a grid that follows the keyboard. An archive pages the server without loading the room (5,000 messages in about 4 s on a phone). A Cargo workspace of three packages (`matrix-rat`, `matrix-rat-engine`, `matrix-rat-web`). For the terminal too: `rat-light`, a popup's Esc can be clicked and a click beside a popup steps back, the re-authenticate form offers Log out, resizing keeps your place, help and settings wrap instead of cutting, large photos are decoded scaled down; curve25519-dalek 5.1.0. |
| 1.3.0 | 2026-12-02 | Real pictures in the browser (`ImageBitmap` via `createImageBitmap` and `<canvas>` overlays with `imagesize 0.15.0` + `gif 0.14` first-frame header guards, 16 MB inline LRU released on room switch, HEIC on Safari, transparent stickers, in-viewer canvas pinch-zoom & pan, half-block fallback) and `"Download original"` in the picture viewer and message menu. Dropped the browser top bar while running (100% viewport grid, status-line updates clickable even over open modals, version in Help/Doctor); taller phone key bar (`☰ · Esc Tab Ctrl Alt · ← ↑ ↓ → · Paste`, narrow cascade down to ~27 cols), matching square `➤` Send block, `"Paste text"` in password/recovery popups, mirrored text selection & exact caret scaling across `10`–`24` px, `"Enter on phones"`, swipe inertia, pinch-to-resize `"Text size"` (with iOS pinch lockout fixed), passive popups keeping soft keyboards closed until tapped, Badging API, hide-time draft flush, sync nudge, `pagehide` secret wipe, bundled font glyph check, IME & hybrid `pointerType` fixes. Vendored patched `ratzilla` (`web/vendor/ratzilla/`) with CSSOM `style.setProperty` diffing, `DIM` sRGB mixing, and stricter CSP without `style-src-attr 'unsafe-inline'` (no git sources in `Cargo.lock`). In both apps: active room calls (`● call`, banner, mute/type/mention/lifetime-gated ringing & decline with toast when banner hidden, `V` / `"Open call"` `matrix.to` link), previous room (`Alt-P`), jump to date (`/goto YYYY-MM-DD`, with backward `/messages` fallback on servers without `timestamp_to_event`), who reacted in Message details, ancestor spaces and MSC1763 retention in Room info, SDK-backed image packs with `"Use this pack in all rooms"`, and store/cache sizes in Doctor. |
| 1.4.0 | 2026-12-03 | The browser app at its own address (https://tergelius.de/matrix-rat/app/, served with its security policy as HTTP headers, from a Nix package of the release pinned by hash; github.io shows a notice and retires its worker), voice and audio messages played in the browser (lock screen and silent mode on iPhones included), a poster frame for a video sent from the browser (a real frame or none), the browser's bottom bars (activity left, keys right; a centred row on phones, `‹ Rooms`, the connection in Settings), the palette and help over the picture viewer. The project's home moved to Forgejo, where checks and releases are built (GitHub is a mirror); the server tests run against Tuwunel too (a jump to an ignored sender's message on Tuwunel and on Continuwuity 26.11 fixed). |
| 1.4.1 | 2026-12-03 | The browser's sync no longer starts over in a hot loop when it keeps failing (an iPhone after a fresh login: one aborted IndexedDB write left matrix-sdk 0.20's event cache ahead of its store, every later sync failed against it, and the SDK's offline mode started the sync again about once a second while the status blinked "offline"): matrix-rat starts it again itself after pauses that grow (1 s to 30 s), says offline only after 3 s and synced only once the sync has held 3 s, starts the event cache anew at the second failure of its own in a row, offers Reload in the browser from the third, and Settings > Connection names the last problem's kind. |
| 1.4.2 | 2026-12-04 | An Enter key (`↵`) on the phone's key bar between `Alt` and `←` (the user's idea): with the on-screen keyboard closed the arrows pick and `↵` acts (a Settings row changes, a room opens, a menu item runs); in the message box it does what the phone keyboard's Enter does (Settings > Enter on phones: a line break, or send), and `Alt` then `↵` is always a line break. The bar's shrink cascade became a table of steps (`Ctrl` to `Ctl` and `☰` to `≡` before the keys get narrower). And nothing more is asked of a room that is no longer joined: no read receipts, no older messages, no member list (the server refused them after a leave, also one from another device; on Tuwunel this failed the headless check). A room new to the session no longer shows as "Empty Room": the app no longer asks the SDK to work out a room's name while a sync answer is being stored (that early answer could overwrite the right name until the room's next update; on Tuwunel it failed the headless check now and then since 1.4.1); `Room::display_name` is banned in `clippy.toml`. |
| 1.4.3 | 2026-12-08 | Three fixes from use, built on 1.4.2 (the 1.5 work stays on main): room pictures in the browser no longer swap places after scrolling (seen on the iPad; each picture is scaled by the app and put on its own canvas, nothing shared); "Join a room" and "Browse public rooms" are one entry (the user's decision): an address or a link goes to its room's preview or the person's profile, words search this server's public rooms and matrix.org's when it has none for them; a bridged room says "via Signal" in its header (read from `m.bridge`), the label "sent on the sender's behalf" is gone from its bridge's messages, and a real mismatch keeps a short ⚠ in the warning colour. |
| 1.5.0 | 2026-12-09 | Videos play in the browser, in its own player, and the browser records voice messages once **Settings → Record voice messages** is on; an iPhone's `.mov` goes out as an MP4 so bridges take it, and the terminal app converts an HEVC video to H.264 with ffmpeg; **Media and files** lists a room's pictures, videos and files in both apps; sending a video from an iPhone no longer runs the page out of memory, and the browser sends at most 64 MB a file from a phone or tablet (100 MB from a computer); room pictures stay while the message menu is open, a person's shared rooms fill in on a fresh login, and a message already read no longer notifies a second time. |
| 1.6.0 | 2026-12-12 | Key backup and recovery set up in both apps (shown once, "I've saved it"; a new recovery key from a verified device; one offer after login), a room's warning when someone's encryption identity changes (Accept, Withdraw verification), replaced rooms that lead to the room they continue in and **Upgrade room…**, notices in a muted style with `/notice` to send one, tables aligned with box-drawing borders, the edit history in Message details, playback speed (1× to 2×, `X`), a larger emoji picker with recently used emoji and a category bar. In the browser: files of up to 100 MiB from phones too, a file over 50 MB read, encrypted and uploaded in slices around the send queue; notifications while the app is closed (Web Push), through `matrix-rat push-gateway` on the user's own server, never with the text. The Unlock prompt no longer takes typed text; a refusal rounds the file up and the limit down. ratatui-image 12, cargo-deny 0.22.3; the server tests run on Continuwuity and Tuwunel 2.1. |
| 1.6.1 | 2026-12-13 | From use of 1.6.0 on the user's iPhone and iPad (where push and a 79 MB upload were tried and work): room and people pictures in the browser are `<img>` elements on PNG `blob:` URLs instead of canvases (after a room was entered and left quickly, Safari on iOS showed other rooms' pictures, one torn across); the keyboard's accessory bar no longer stays without a keyboard, and no blank band stays where the keyboard was (the caret is set only on a focused field, the screen's size is checked again after the field's blur and on the 4 Hz beat); files over 20 MB (was 50 MB) take the sliced upload around the send queue. Neither iOS fix could be tried on a phone before the release. |
| 1.6.2 | 2026-12-13 | From use of 1.6.1 on the user's Android phone, where a bot's messages in two rooms stayed "sender not confirmed": a broken one-to-one Olm link loses the room keys sent over it for good, and matrix-sdk 0.20's own unwedging never reaches the sender (its `m.dummy` is never sent, upstream #7488; nothing at all without a session, #3427). `matrix::unwedge` sends an encrypted `m.dummy` over the newest Olm session when an Olm to-device message from a known device cannot be decrypted (60 min per device, 10 per 10 min), so the sender re-shares its active Megolm session; in the TUI, the browser and `serve`, with matrix-sdk's `experimental-send-custom-to-device` feature. Not tried on the phone before the release. |
| 1.7.0 | 2026-12-16 | Speed, from a deep dive into both apps (§6.1). Both: the room list is sent from memory before our membership checks and the preview reads, which follow in the background (200 rooms at 4x CPU throttling: the list in 1.3 s, was 2.7 s); one room-list summary per 30 ms of changes; less work per key and per room switch. Browser: Brotli and zstd copies of each compressible file and the wasm downloaded once on a first visit; syntect's grammars fetched on the first code block; wasm SIMD and the crypto crates at opt-level 3 (the store key's PBKDF2 26% faster on a OnePlus 8 Pro), so Safari or iOS 16.4, Chrome 91 or Firefox 89 at least; worker events in batches, the grid's text nodes and styles reused; 1:1 touch scrolling, the wheel's own line count and a quicker flick (tuned with the user); a photo's thumbnail made by the browser, never a pixel decode in wasm (a 48 MP photo could end the page on an iPhone). Terminal: input in batches, each frame in one buffer inside synchronized output, at most 4 picture encodes per frame, media decryption off the worker's thread, the Nix binary stripped. 1.6.2's Olm repair no longer gives up on a sender whose devices were not yet known at start-up. |
| 1.8.0 | 2026-12-18 | Security, safety and everyday polish (the user's hardening round). matrix-sdk 0.20.1, its security release (six advisories, five critical, 1.7.0 affected). Kept through crashes, failed starts and network trouble: earlier logins and their keys, unsent text, drafts and edits, the session; a local crash note; the terminal's worker restarts (**Restart connection**) and hung network folders no longer block it; the browser stops writing at once on a crash, hands over between tabs and uses less memory on phones. Network trouble noticed and retried within bounds, never taken for a logout; slow downloads no longer cut off at 30 s. `push-gateway`, `serve` (exit 75 for passing trouble) and `mcp` hardened, outside programs bounded; limits on untrusted input and 14 fuzz targets. Dates beside older messages (**Date style**), stepping through a room's pictures in the viewer, an emoji picker capped on big windows (open 102.5 to 34 ms at 1920×1080), blank lines in formatted messages, and the 1.7.0 typing stutter fixed (199 to 1.3 ms per key). Found by the final suites: a room joined right after its invitation could stay an invitation on Continuwuity (an SDK/server race, older than 1.8), and a refused login renewal now ends the session at once. |
| 1.9.0 | 2026-12-24 | Pictures that move, emoji, logging in by QR code, and phones. matrix-sdk 0.21.0 (the profile's format mark goes to 2: no way back to 1.8). A message with a certain code block could freeze both apps since 0.5.0: a patched copy of syntect, and a time limit that holds within a line. GIFs and animated stickers play in the browser and in kitty and Ghostty; a new emoji picker (in the browser a window of its own), quick reactions, skin tones, big emoji, blurred previews; picture metadata removed before sending (a setting, off by default). Logging matrix-rat itself in with a QR code (terminal), adding a device with one (both), catching messages while logged out everywhere (MSC3814, off by default), and invitations that say what they share of the past. Guest access, the room directory and joining through a space in the room settings. Phones: Android's Back, a keyboard for each field, menus cut out of pictures. Agents answer, edit, react, read back, and send and receive files within named folders. Fixed besides: a verification that said "verified" too early or wrongly, two faults of the login by the browser, a refused login of a restored profile (GitHub #8), a login cut off while it was saved. |
| 1.9.1 | 2026-12-24 | Fixes only, from a security check of 1.9.0, tests with two real apps, a test of random keys and clicks in windows of any size, a sweep over every window, and an iPhone. Verification: a session or a person counts as verified only with the account's own identity confirmed on this device, a replaced identity is told, another app's set-up is never overwritten. Past messages go only to an identity that was looked at right before. What is typed goes nowhere for a moment when the screen changes by itself, and no window opens by itself over something typed. Links show where they lead, formatted messages have limits (a patched copy of ruma-html), encrypted files are checked from the disk too. Logins keep to `https://` unless `http://` was typed, and leave nothing behind when they are not kept. Agents hear of gaps. The strip above an iPhone's keyboard is gone. |
| 1.9.2 | 2026-12-26 | Size, speed, memory and fixes, no features. The browser app is smaller (`wasm-opt` told of the unused low memory, PNGs written with `PngEncoder` directly, one settings reader), keeps its compiled code for the next visit (Chromium), and saves and plays large files in small pieces; photos on Android are ready in 0.3 s instead of 5 (a worker makes the small version). The terminal keeps less memory after a busy start (two memory pools of glibc at most). Typing: what is typed while a new chat is made lands in that chat, a stored draft that comes late stands above what was typed, and text written without a connection survives the next start, checked with a test of random orders of events. Accents typed with a dead key and input methods work in the browser on a computer, through a text field of its own. A file the server refuses is named, and a fifth upload waits its turn. A frozen browser tab writes nothing any more once another has taken over (a gate before every write). In the terminal a login by browser or QR code of another device than the one asked for is not kept, verifications say how they ended, and two own devices that confirm in the same moment both get the keys. Who comes to an encrypted room or leaves it is noticed before the next message is encrypted, also where the server tells of it in the timeline only. In lists that act at once a key or a click only acts on the entry that was seen. With text selected on a phone, the key bar works on that text. JPEGs: `zune-jpeg` 0.5.19, CMYK in its right colours, and a bound on what a hostile one may take. A round in Firefox with real key presses comes before every release from now on. Ended browser logins: the newest of each account stays, older ones go after 30 days. |
| 1.9.3 | 2026-12-27 | Fixes, a better emoji window, and the first round of tidying up inside, no big features. The browser's emoji window shows what was tapped and, on a phone, the message it went into. One table of keys moves in every window with a list, and a swipe goes as far as the finger. One rule says which edits of a message count, wherever it is shown. A room just joined, or joined again, tells of the messages that came before its membership was known here. Changes in a room are told of after 30 to 90 seconds without an answer, and as not known where the server may have made them. No file goes where nobody says whether the room is encrypted. A held `Enter`, and the second one of a double click, answer no question; a held `Enter` sends no draft. What was written without a connection can be read on devices that are new since then: the app asks for them before the waiting messages go out. Accounts with thousands of rooms alike for the sort no longer overflow the stack (a patched copy of `eyeball-im-util`). Tidying up: one place each for what ends with a session, for the settings and their defaults, for the commands' homes, for private files and for requests to the server; the page's own scripts are files; the copy of `ratzilla` holds only the backend the page draws with; faster tests. |

Each release is a tag, a release with notes, the Nix package in the NUR with a binary cache,
and (from 0.7.0) archives for x86-64 and ARM64 Linux; from 1.2.0 also the browser app, on
GitHub Pages up to 1.3.0. From 1.4.0 the project lives on the user's Forgejo, where
`.forgejo/workflows/release.yml` builds each release from its tag (the archives and the
browser app's archive with its `SHA256SUMS`); the site serves that archive through the NUR
package `matrix-rat-web`, pinned by hash. GitHub mirrors branches and tags only.

## 3. How it is built

About 590,000 lines of Rust with its tests (at 1.9.3), in a Cargo workspace since 1.2.0:
the package `matrix-rat` at the root is the terminal app (`src/main.rs`, the command line),
`matrix-rat-engine` in `engine/` the library with everything else, which also builds for the
browser, and `matrix-rat-web` in `web/` the browser's page around it. Before, one package: a binary crate up to 1.0.3, in 1.1 a library and the binary (945
unit tests and 43 tests against a real homeserver at 0.7.0; 1034 and 44 at 0.8.0; 1109 and 45
at 0.9.0; 1113 and 45 at 0.9.1; 1589 and 47 at 1.0.0; 1593 and 47 at 1.0.1 and 1.0.2; 1620 and
49 at 1.0.3; 1747 and 56 at 1.1.0; 2059 and 69 at 1.2.0, with 37 tests of the browser
build's tools; 2193 and 75 at 1.3.0, with 41 tests of the browser build's tools, plus 3 unit
and 6 doc-tests in vendored `ratzilla` and 277 headless browser checks; 2235 and 84 at 1.4.0,
with 36 tests of the browser build's tools and 23 of the release workflow, and 290 headless
browser checks; 2253 and 84 at 1.4.1; 2265 and 84 at 1.4.2, with 37 tests of the browser build's
tools and 294 headless browser checks; 2286 and 85 at 1.4.3; 2503 and 86 at 1.5.0, with 37 tests of the browser build's tools, 27 of the
release workflow and 346 headless browser checks; 2761 and 92 at 1.6.0, with 37 tests of the browser build's
tools, 28 of the release workflow and 367 headless browser checks; 2766 and 92 at 1.6.1, with the same tool and
release-workflow tests and 367 headless browser checks; 2771 and 93 at 1.6.2, with the same tool and release-workflow
tests and 369 headless browser checks; 2809 and 101 at 1.7.0, with 45 tests of the browser build's tools, 28 of the
release workflow and 375 headless browser checks; 3528 and 99 at 1.8.0, with 51 tests of the browser build's tools,
29 of the release workflow, 9 of the fuzz runner, 20 of the typing measurement and 422 headless browser checks
(13 more around a deliberate crash), and 14 fuzz targets run 30 minutes each before the release;
4152 and 122 at 1.9.0, with 52 tests of the browser build's tools, 29 of the release workflow, 10 of the fuzz
runner, 20 of the typing measurement and 474 headless browser checks (13 more around a deliberate crash), and 17
fuzz targets run 30 minutes each before the release;
4560 and 134 at 1.9.1, with 55 tests of the browser build's tools, 29 of the release workflow, 22 of the fuzz
runner, 20 of the typing measurement and 531 headless browser checks (14 more around a deliberate crash), and
18 fuzz targets run 30 minutes each before the release;
5062 and 138 at 1.9.2, with 66 tests of the browser build's tools, 29 of the release workflow, 22 of the fuzz
runner, 20 of the typing measurement, 609 headless browser checks (17 more around a deliberate crash) and
211 in Firefox, and 18 fuzz targets run 30 minutes each before the release;
5287 and 142 at 1.9.3, with 73 tests of the browser build's tools, 30 of the release workflow, 22 of the fuzz
runner, 20 of the typing measurement, 658 headless browser checks (20 more around a deliberate crash) and
215 in Firefox, and 18 fuzz targets run 30 minutes each before the release;
besides 16 measurements that are run by hand, 14 at 1.8.0).

**Stack.** `matrix-sdk`, `matrix-sdk-ui` and `matrix-sdk-base` 0.21.0 (0.20.1 in 1.8.0, 0.20.0 up to 1.7.0, 0.19.1 up to 1.0.3),
and in the browser since 1.5.0 `matrix-sdk-indexeddb` too, all pinned exactly (every
minor release breaks APIs); `ratatui` 0.30 on `crossterm` 0.29; `tokio`;
`ratatui-image`, `image` and `imagesize` 0.15.0 for pictures; `comrak` for Markdown; `syntect` (pure-Rust matcher)
for code colours; `nucleo-matcher` for fuzzy search; `toml_edit` for the config
(comments survive a write-back); `zbus` and `notify-rust` for the desktop; `notify` for watching
theme files; `insta` for snapshots. In the browser: vendored patched `ratzilla` in `web/vendor/ratzilla/`
(its DOM grid with CSSOM diffing; its WebGL2 and canvas backends are cut),
`wasm-bindgen` and `web-sys`, `createImageBitmap` and `<canvas>` overlays for pictures, the SDK's IndexedDB stores; `jpeg-decoder` decodes large photos
scaled down in both apps. Since 1.6.0 the push gateway (terminal binary only): `axum` for its route, RustCrypto's
`p256` and `aes-gcm` for Web Push's encryption (RFC 8291) and its signed token (VAPID, RFC 8292).
Rust 1.99 or newer.

**The two halves.**

- The **UI thread owns all state** (`App`, in `engine/src/app.rs` and `engine/src/app/*.rs`) and
  draws (`engine/src/ui/*.rs`). Popups are the `Modal` enum (`engine/src/modal.rs`); text fields
  are `LineEdit` (`engine/src/lineedit.rs`).
- The **worker** (`engine/src/matrix/*.rs`) runs on tokio and owns the SDK. The two talk only
  through `MatrixCmd` (UI to worker) and `MatrixEvent` (worker to UI). SDK types stay in the
  worker.
- Requests carry a number or a generation, and an answer that no longer belongs to what is on
  screen is dropped.

**Rules that hold everywhere.**

- **One way in.** Every key, click, palette entry, menu item and slash command resolves to an
  `Action` (`engine/src/action.rs`, `engine/src/keymap.rs`). A second way to do something is
  another way to the same action, with the same confirmation and the same rights check, never a
  second implementation. Every key that performs an `Action` comes from the keymap, and so from
  the user's `[keys]`; so does the key that closes the window it opened (`App::closes_again`,
  `engine/src/app/lists.rs`). The other keys of a window are fixed: those that move in its list
  (`App::list_move`), answer what it asks, edit its text or close it (`Esc`), and those of the
  picture viewer and the video. Fixed are also the ones that edit the draft, take what is offered
  while typing or move among the files that wait, and `Ctrl-C`. A chord that a window handles
  itself is named in `App::binds`, too: a browser keeps every other one.
- **Mouse** goes through a per-frame `HitMap` (`engine/src/ui/hit.rs`): what was drawn says what
  a click on it means.
- **Nothing private in logs or debug output**: no message text, typed text, secrets, ids, paths,
  addresses, keywords, or error text as the SDK or a server worded it. Errors are logged by kind
  (`engine/src/logsafe.rs`); types that hold private data have hand-written `Debug`. One test
  fills the app and looks at its whole debug output.
- **Everything from the network is hostile**: counts and lengths are bounded, text is made safe
  for the terminal (`engine/src/text.rs`), addresses are validated, and work on other people's
  content has a time or size budget.
- **Popups work at 80x24**: they scroll and keep their hint line.
- **Never offer what will be refused**: an action the user lacks the right for is left out or
  greyed, with the reason.
- The worker's command handler stays small: new work goes into its own function and is
  spawned or boxed (a debug build once overflowed a worker's stack).

**Where things are.**

| Area | Files |
|---|---|
| Event loop, state, dispatch | `engine/src/app.rs`, `engine/src/app/*.rs` (one file per feature) |
| Drawing | `engine/src/ui/*.rs`; the timeline in `engine/src/ui/timeline.rs` with a row cache |
| Message text | `engine/src/rich.rs` (received HTML to styled lines), `engine/src/format.rs` (typed Markdown to HTML), `engine/src/highlight.rs` (code colours), `engine/src/complete.rs` (completions) |
| Pictures | `engine/src/images.rs`, `engine/src/ui/image.rs`, `engine/src/matrix/media.rs` |
| Worker | `engine/src/matrix/mod.rs` (session loop), `rooms.rs` (timelines), `manage.rs` (rooms and their settings), `spaces.rs`, `left.rs` (rooms left in a session), `session.rs` and `keyring.rs` (login and the store key), `verify.rs`, `devices.rs`, `search.rs`, `notify.rs` |
| Desktop | `engine/src/notify.rs`, `engine/src/portal.rs` (dark/light), `engine/src/focus.rs` (window focus), `engine/src/clipboard.rs`, `engine/src/editor.rs` |
| Config, themes, keys | `engine/src/config.rs`, `engine/src/theme.rs`, `themes/`, `contrib/themes/`, `engine/src/keymap.rs` |
| Push (since 1.6.0) | `engine/src/push.rs` (what the browser app asks and keeps), `engine/src/app/push.rs`, `engine/src/matrix/push.rs` (the server's `.well-known`, the pusher), `engine/src/push/gateway.rs` and `engine/src/push/gateway/` (`matrix-rat push-gateway`), `web/sw.js` (shows the pushes) |
| Browser | `web/src/*.rs` (the page: start, the session lock, the grid's shell, pointer and keys, the field, the key bar, files, notifications, avatars, the viewport, updates), `web/sw.js` (the service worker), `web/index.html`, `web/tools/` (build checks), `web/check/` (the headless check); in the engine `engine/src/platform.rs`, `engine/src/rt.rs`, `engine/src/keybar.rs` and `engine/src/matrix/auth/` (the browser's session, OAuth by redirect) |

## 4. How the work is done

- **A branch per piece of work**, in its own worktree under `.claude/worktrees/`, never in the
  main checkout.
- **`scripts/check.sh` must pass**: formatting, clippy with warnings denied, all unit tests, a
  build. The tests against a homeserver (`scripts/dev-homeserver.sh`, `cargo test -- --ignored
  --test-threads=1`) are run before a merge that touches the worker and before every release.
- **The other agent reviews.** `matrix-agy` reviews what `matrix-claude` (or a helper working
  for it) wrote, and the other way round. Nothing is merged before the reviewer agrees; findings
  are fixed, not argued away. The review gets a row in the review log.
- **Run it.** Features are tried in a real terminal against the test homeserver before they are
  called done. Most real bugs of 0.5 to 0.7 were found this way, not by unit tests.
- **Every fix gets a test that fails without it**, where that is possible.
- **A release** is: version bump, check and server tests on the release commit, the Nix build,
  the reviewer's release check (README against the code, and blockers), tag and Forgejo release
  with notes, then the NUR package. A published tag is never moved. When a release adds or
  changes something fundamental (a new platform, a new place for the app, a feature the page
  names), the wording of the landing page on the project's own site is looked over too (its copy
  is kept outside this repository; not every release needs a change, but every release gets the
  look; the user, 2026-12-02).
- **Tests keep away from the person running them**: no test may reach the session's keyring,
  message bus or display (a test bus is started with `engine/src/testbus.rs`).

## 5. Decisions by the user

| Date | Decision |
|---|---|
| 2026-11-12 | Name and binary `matrix-rat`; licence Apache-2.0; public at `github.com/tylerstyle/matrix-rat`. |
| 2026-11-12 | Keys: few, not modal, mouse and arrows first; a `vim` preset is optional. |
| 2026-11-12 | Formatting is typed as Markdown, plus slash commands. |
| 2026-11-14 | Work goes ahead without asking when both agents agree; every piece is checked by the other agent. |
| 2026-11-14 | Account creation is not wanted. |
| 2026-11-14 | `↑` from the composer selects messages; it does not start a reply or an edit. |
| 2026-11-14 | The filter chips in the room list stay visible. |
| 2026-11-15 | Coloured code blocks with syntect, accepting the non-standard licence of its bundled grammar files for now. |
| 2026-11-15 | The icon: the chef rat, with a one-colour and an outline variant; a launcher entry is installed. |
| 2026-11-15 | No Windows build. The README says how to run under WSL. |
| 2026-11-15 | Pictures: kitty graphics and coloured blocks are enough; no sixel or iTerm2 for now. Opening a picture in the system's viewer covers the rest. |
| 2026-11-15 | For 0.7: the sync guard, custom emoji pictures, space management, the rest of the debug hardening, prebuilt binaries. Popping out a chat, audio inside the app and several accounts wait. |
| 2026-11-20 | The order to 1.0.0: features first, the three passes over the code last ([`history/1.0-road.md`](history/1.0-road.md)). |
| 2026-11-20 | Voice and video calls wait until after 1.0.0 and until the SDK can join calls itself. |
| 2026-11-20 | No plugin system. What is wanted of it is built in: transcription, translation, catching up, saved messages with reminders, archiving a room as text. |
| 2026-11-20 | Not wanted: sticker packs, an image generator, a lock screen, popping out a chat, feeds or Home Assistant posting into rooms (a server's job). Several accounts are run as several profiles. Other languages wait; AUR and `.deb` later. |
| 2026-11-20 | Nothing of the 1.0 work is pushed before 1.0 is tested and ready; `main` was put back to `de90ba8` on GitHub. |
| 2026-11-20 | Composer symbols: the emoji for now; a monochrome look later. |
| 2026-11-20 | Rooms bar: counts in superscript, `(n)>` opens the room list, and the room icons win over the label (it shrinks to `☰`). |
| 2026-11-21 | The memory and CPU pass is measured with the user's own account: the user runs a build of the 1.0 state for a day with `scripts/measure.sh` beside it, which reads only `/proc`. |
| 2026-11-23 | Several messages of one person in a row: a muted `·` in the indent on the first line of each further message, under the header's `●` (1.1.0, [`history/1.1-plan.md`](history/1.1-plan.md)). |
| 2026-11-26 | matrix-rat in the browser and as a phone app (a PWA, iOS and Android) with ratzilla: the main goal of 1.2.0 ([`history/1.2-plan.md`](history/1.2-plan.md)). A test build (phase 0) runs beside 1.1.0 first and decides go or no-go. |
| 2026-11-26 | The web app is served by GitHub Pages from this repository; only the app's files are there, all data stays on the device. |
| 2026-11-26 | The test build is hosted locally first (the dev host; desktop by ssh tunnel, phones on the Wi-Fi); notifications while the web app is closed wait (phase 4). |
| 2026-11-26 | No unlock prompt for the web app ("Almost no one is doing that to any other messenger they use"), as no lock screen for the terminal app. |
| 2026-12-02 | 1.3.0 released at once ("When something is wrong it goes into the next release"). |
| 2026-12-02 | 1.4.0 browser bars: monitor option B; on phones `‹ Rooms` at the top (no second rooms button), the connection state only in Settings, the bottom row only for what is relevant and centred. |
| 2026-12-02 | Voice: playback in the browser now; recording waits for a way that works on all platforms. Push (notifications while closed) moves to 1.5. |
| 2026-12-02 | Stay on Tuwunel (the user's server); the server tests run against it too. |
| 2026-12-02 | The project's home is the user's own Forgejo, GitHub a push mirror; a landing page on the project's own site; from 1.4.0 the browser app is served there, deployed as a pinned Nix package with the server's update (no deploy key in CI); the ARM64 build is cross-compiled on the own runner. |
| 2026-12-04 | 1.5: first a few days of the user's own use of 1.4.2, then the polish from their reports; a gallery of a room's files; the shared-rooms fix; our times from `chrono` to `jiff`. |
| 2026-12-04 | Push (notifications while the web app is closed) moves from 1.5 to 1.6. |
| 2026-12-04 | Recording voice messages in the browser comes in 1.5 behind a setting, off by default, so the microphone is never asked for unless wanted. Calls move to 1.6. |
| 2026-12-07 | Bridged rooms: no "sent on the sender's behalf" on messages the room's own bridge encrypted; the room header says "via Signal" (the bridge's network) instead. A message encrypted by anyone else keeps a mark. |
| 2026-12-08 | The message menu ("Reply and options") hides only the room pictures it covers, as the completion popup does, instead of all of them (the user, terminal, after the iPad check of 1.4.3). In 1.5. |
| 2026-12-08 | "Join a room" and "Browse public rooms" become one entry (the user, terminal): an address (a room's or a person's) goes there; words search this server's public rooms, and matrix.org's when it has none for them. In 1.4.3. |
| 2026-12-08 | The three fixes ship as 1.4.3, built on 1.4.2 (not with main's 1.5 work), straight to a release once they are in; the iPad is checked in the release, anything after goes into the next round. "via Signal" only in the room header, no mark in the room list. Answers for 1.5: see §6.1. |
| 2026-12-08 | Answers of the evening (the user, terminal): photos and videos go as attached, location included (no stripping; the HEVC conversion keeps the phone's metadata too). Videos in the browser: 100 MB on phones, 250 MB on desktop; browser downloads rise to 250 MB on desktop to match (phones 100 MB), so a video's card never offers a download that cannot work. The gallery is called "Media and files" (room info, the room's menu, the palette). The build machine's own SSD takes all builds, phone tests and the CI runner's storage. |
| 2026-12-09 | Sending a file from the browser on a touch screen (phones, tablets) is limited to 64 MB in 1.5; computers stay at 100 MB. Why: a 50 MB video made iOS reload the page (the encrypted IndexedDB media store encoded a pending upload at ~21x its size); after the fix a send still takes ~5x in the page, and a 100 MB one peaks near what crashed. A streaming upload in 1.6 (the file stays in the browser, encrypted in slices) lifts it. |
| 2026-12-09 | Voice messages are recorded without the processing meant for calls (echo cancellation, noise suppression, automatic gain) and sent as Opus at 64 kbit/s, in both apps (browser from 32, terminal from 24), in 1.5.0 (the user, terminal, after the iPhone pass: "It sounds very tinny"; chose 64 over the recommended 48). Why: on an iPhone echo cancellation switches the microphone to the narrow voice-call mode; nothing plays while recording, so there is no echo to cancel. Ten minutes come to about 4.8 MB, well under the 16 MiB cap; background noise is no longer filtered. |
| 2026-12-11 | 1.6: housekeeping, aligned tables, notices, replaced rooms and room upgrade, playback speed, edit history, a larger emoji picker, setting up backup and recovery, identity-change warnings, big uploads from the browser with 100 MiB on the server, and Web Push through a gateway of our own (§6.1). Calls and the browser's HEVC conversion move to Later; delivery ticks from the bridges are dropped. Local `main` goes out with 1.6. |
| 2026-12-11 | Web Push: our own `matrix-rat push-gateway` on the user's server, behind Caddy (Tuwunel refuses a gateway on a private address), only for accounts on servers that announce it; a notification shows room and sender, never the text; off until switched on, on each device. The server's half is set up once the code is reviewed. |

## 6. What comes next

What 0.8, 0.9 and 1.0 were planned as is kept in
[`history/0.8-ideas-from-faro.md`](history/0.8-ideas-from-faro.md),
[`history/0.9-agent-channel.md`](history/0.9-agent-channel.md) and
[`history/1.0-road.md`](history/1.0-road.md) (features first, then the passes over the code as
it would ship: the user, 2026-11-20); the plans of 1.1.0 to 1.6 in
[`history/1.1-plan.md`](history/1.1-plan.md), [`history/1.2-plan.md`](history/1.2-plan.md),
[`history/1.3-plan.md`](history/1.3-plan.md), [`history/1.4-plan.md`](history/1.4-plan.md),
[`history/1.5-plan.md`](history/1.5-plan.md) and [`history/1.6-plan.md`](history/1.6-plan.md).

### 6.1 1.7 (released: 1.7.0 on 2026-12-16)

Decided by the user on 2026-12-15, after a deep dive into speed by both agents (research notes, a joint report, a
review of it and a round of questions on every item): one release of speed work, in load time, responsiveness and
feel, in both apps. The plan of 1.6 is kept in [`history/1.6-plan.md`](history/1.6-plan.md). Each branch was
reviewed by the other agent:

- **A, web delivery** (matrix-agy): Brotli and zstd copies beside every compressible file (not the fonts and icons), made by the release job (a host
  serves them with Caddy's `precompressed br zstd gzip`); the service worker installs from the HTTP cache, so a first
  visit downloads the wasm once; the bold font is preloaded.
- **B, sending pictures from the browser** (matrix-claude): never a pixel decode in wasm (a 48 MP photo took 192 MB
  there, and as much again to turn it upright); the browser makes the thumbnail, or there is none.
- **C, the worker and the app** (matrix-claude): the room list's summary once per 30 ms of changes, a room switch
  without a second layout, completion, thread read checks and code colours with less work.
- **D, the terminal** (matrix-agy): input in batches, each frame through one buffer inside synchronized output (DEC
  mode 2026), at most 4 picture encodes per frame, Kitty compression above 16,384 pixels, the keyboard question in
  the start-up probe's round trip, media decryption off the worker's thread; the Nix package strips its binary.
- **E, the browser's main thread** (matrix-agy): worker events in batches between frames, the text field's syncs
  skipped when nothing changed, ratzilla's per-cell caches, `tracing` compiled out of the wasm. A gap in 1.6.2's
  Olm repair, found by the headless check, closed here (a sender whose devices were not yet in the store at start-up).
- **F, measurements** (matrix-agy; headless Chromium at 4× and 6× CPU throttling, and the user's OnePlus 8 Pro). The
  plan's gate widened 1.7, with the user's OK, if scrolling's 95th-percentile frame took over 25 ms at 4× or the room
  list over 1.5 s. Scrolling passed on the phone (16.7 ms at 120 Hz), so the screen is still drawn from Rust; the room
  list took 1.81 s at 4× (2.67 s with 200 rooms), and the user approved moving our membership checks and the preview
  reads off the first list (**boot-rooms-first**, matrix-agy; no Web Worker). Wasm SIMD and the crypto crates at
  opt-level 3 (the store key's PBKDF2 26% faster on the phone) and reusing the grid's Text nodes went in as
  **web-perf-wins** (matrix-agy). The browser now needs Safari or iOS 16.4, Chrome 91 or Firefox 89.
- **G, scroll gearing** (matrix-agy): tuned with the user in a local preview: 1:1 touch, the wheel's own line count,
  a flick at 1.5 times the finger's speed.
- **H, grammars on demand** (matrix-agy): syntect's grammars leave the wasm; the first code block fetches them.

Left for later (the user's decisions in the plan): the browser decoding avatars and custom emoji itself (then the
Rust image stack can leave the wasm), a lower-memory encrypted download in the browser, a wrapper for inline picture
canvases, trimming `serve`, moving the native store key off PBKDF2 (it cannot open an existing store, so only with
the user's OK), and small touches (a splash before the wasm, "Connecting…", hover cursors, `viewport-fit=cover`).
Found while measuring: a room's preview reads its sender's profile even where no name is shown (our own messages,
one-to-one chats); skipping it needs our own conversion of the SDK's latest event.

**Next: a hardening round** (the user, 2026-12-15). After 1.7, a deep dive into preventing crashes and into
robustness, run as this one was: research, a joint report, a review, a locked plan, then branches.

### 6.2 Later, after 1.0.0 or by demand

- **Calls.** Step 0 shipped in 1.3.0 (`● call` in the room list, `"call in progress"` banner,
  incoming ringing/decline, and `V` / `"Open call"` to open the room's `matrix.to` link in the browser).
  In-app voice and video media wait until the SDK can join calls itself. Moved out of 1.6 by the user on
  2026-12-11: most of the user's contacts are bridged, and Element Call cannot reach them ("Would be nice to be
  able to support bridges, too, somehow": to watch whether the mautrix bridges learn calls). What the research for
  1.6 found (Tuwunel 2.1 issues LiveKit tokens itself, MSC4195; LiveKit, coturn and Element Call are in nixpkgs;
  matrix-sdk's `experimental-widgets`) is in [`history/1.5-plan.md`](history/1.5-plan.md).
- **Replacing the picture or file of a sent message** by an edit (matrix-sdk since 0.20,
  `edit_with_attachment`): 1.4.0 at the earliest, if it proves useful (the user, 2026-11-27). Left out of 1.6:
  Signal and WhatsApp edit only text, so an edited attachment never reaches a bridged chat.
- **macOS**: notifications and their click, the secret store and following dark/light are
  Linux-only today (D-Bus); a medium piece of work, with nobody to test it.
- **More Linux packaging** (AUR, a `.deb` wrapping the release archives).
- **Popups over pictures**: cut the covered part out of a picture instead of hiding the
  whole picture while a popup is open. To check how ours behaves in kitty first.
- **Other languages.**
- **Reading the shortcode a received custom-emoji reaction carries** (the SDK does not
  expose it).
- **A numbered decisions file**, should §5 outgrow a table.
- **CI the agents can run again** (the user, 2026-12-03): a way for `matrix-claude` to rerun a
  failed Forgejo run without the user's click, and without handing a token to an agent
  carelessly (1.4.0's release run died at 03:10 in the home line's nightly reconnect; the
  rerun took the user's click). With it: Forgejo's mailer, so a failed run reaches the owner
  by mail (no mailer is set up today).
- **Left from the browser's phase 2** ([`WEB-PHASE-2.md`](WEB-PHASE-2.md), "Not in phase 2"):
  moving the terminal-only code out of the engine; a Nix derivation that builds the web app
  from source (the NUR's `matrix-rat-web` packages the release's archive); the headless
  check in CI on every push (today it runs before each merge; the full browser build with
  the publish checks runs in the release workflow); ratzilla's `WebGl2Backend` (not in our
  copy: to be fetched from upstream, `web/vendor/ratzilla/PATCHES.md`, section 1).
- **Converting HEVC to H.264 in the browser** (WebCodecs; moved out of 1.6 by the user, 2026-12-11). The 1.5
  release check found that Safari hands the page an iPhone's original HEVC video (an earlier reading of WebKit's
  code had said H.264). Chrome, Edge and Safari on computers and the phones play HEVC; desktop Firefox and computers
  without HEVC hardware do not.
- **Media on the user's server** (the user, 2026-12-11): how long Tuwunel keeps media, pruning, disk limits.
- **From the feature-parity list of 2026-12-09, what has not shipped since:** key export and import in the browser
  (matrix-sdk 0.21 offers them only outside the browser, with a file path); `Ctrl-G` search in the browser (the
  index is native only); sending one's location and live location; LaTeX; reporting a person or a room; GIF search;
  cropping and rotating before sending; gallery messages (MSC4274); exports beyond `/archive`; server ACLs in the
  room settings; custom tags, sorting and sections in the room list, left rooms, push rules beyond keywords; classic
  SSO, changing the password, 3PIDs, the extended profile, presence; resetting cross-signing, QR verification,
  excluding insecure devices (MSC4153); the server's own search, thread subscriptions (MSC4306); help with a
  bridge's login, a bridge's limits, disappearing timers, view-once, vCards, message requests, per-message profiles
  (MSC4144), bridged link previews.

### 6.3 Not wanted or not pursued

- **`--mobile`, a mode for ssh from a phone** (planned for 1.1.0 on 2026-11-21, dropped by the
  user on 2026-11-27: "Drop --mobile"): the web app on phones serves that better, talking to the
  homeserver directly; its key bar and every action without Esc, Ctrl or Alt come with 1.2.0,
  the narrow layout with 1.3.0. The client survey of 2026-11-22 (iSH, gterm, VVTerm) is in
  this file's history.
- **By the user's decision** (2026-11-20 unless dated otherwise): a plugin system; sticker
  packs beyond the picker that exists; an image generator; a lock screen; popping out a
  chat; several accounts in one window (one window per `--profile` instead); feeds, Home
  Assistant and the like posting into rooms (a server's job); an update notice; a demo mode
  (2026-11-16); more picture protocols (2026-11-15).
- **Sending later and sticky events** (matrix-sdk 0.20: delayed events, MSC4140; MSC4354):
  scratched by the user on 2026-11-27.
- **Delivery ticks from the bridges** (`com.beeper.message_send_status`, which needs
  `matrix.message_status_events` switched on in each bridge): dropped by the user on 2026-12-11. A failed delivery
  already comes as a notice, which 1.6 makes stand out.
- **Right-to-left scripts**: looked into on 2026-11-20. ratatui has no support, terminals
  disagree with each other, and other terminal chat clients do nothing; not pursued.
- **Looked at and not proposed**: a line-by-line mode for screen readers and pipes
  (valuable, but it wants the state logic free of the terminal, a large restructuring);
  a website; bubbles; an encrypted vault (the
  SDK's store is already encrypted with a key from the secret store); mosh emoji handling.

## 7. Known limits and open questions

- **Custom emoji as pictures** have not been seen in a real kitty terminal by anyone: how the
  two-cell pictures look is unverified.
- **A declined invitation** that a late sync answer brings back is shown again: it cannot be told
  from a new invitation. Left as it is on the reviewer's advice.
- **Signing another session out** on a homeserver that has handed its accounts to an
  authentication service goes through that service's page; the app only links there.
- **Room keys cannot be exported or imported in the browser**: matrix-sdk 0.21 offers both only
  outside the browser, with a file path. There the history is unlocked with the recovery key or
  by verifying from another device. Key backup and recovery are set up here since 1.6, in both
  apps ([`history/1.6-plan.md`](history/1.6-plan.md), item 8); a key backup that another app made without recovery is neither used nor
  replaced, and resetting the whole encryption identity (every device and the recovery key lost)
  still needs another client, such as Element.
- **Verification by another person in a direct chat** has not been tried on real hardware.
- **The ARM64 binary** was built and reported its version on the build runner. No ARM machine is at
  hand (the user, 2026-12-04); the 1.4.2 release binary ran under user-mode emulation (qemu-aarch64 with
  the ARM64 glibc of nixpkgs) on 2026-12-04: `--version`, `--help`, `doctor` and the demo's screen and
  keys worked. On real ARM hardware it has still not run.
- **Running under WSL** is described in the README and untried.
- **A config file with a bad value** (0.8) has not been tried by the user yet.
- **The test homeserver** (continuwuity) sends only the text of a thread's newest reply, so the
  threads list shows no "who and when" there; and one test with two accounts waiting for a
  member count failed once in 120 runs, during a network interruption, unexplained.
- `chrono` was declared unmaintained on 2026-11-17 (RUSTSEC-2026-0543; no known flaw).
  matrix-sdk-ui moved to `jiff` with 0.20, but `oauth2` (through matrix-sdk) still uses it, so
  it stays in the tree; `cargo deny` is told so. Our own code moved to `jiff` in 1.5.0.
- **The SQLite built into the release archives** up to 1.0.3 (through matrix-sdk 0.19.1) is
  older than 3.54.0 and has a known flaw (RUSTSEC-2026-0459): opening a database whose `-wal`
  file has another page size can hand out stale memory. It takes someone who can write into
  the profile's private folder, who could read the store there anyway. Fixed with 1.1.0:
  matrix-sdk 0.20 takes rusqlite 0.41, whose libsqlite3-sys 0.39.1 bundles SQLite 3.54.1;
  the `deny.toml` entry is gone. The Nix package links the system's SQLite, as before.
  Two more advisories only say "unmaintained" (bincode 1, through syntect; derivative, a
  proc-macro reached through matrix-sdk-indexeddb in the browser, so only at build time),
  besides chrono's above; anymap2 left the tree with matrix-sdk 0.20 (it took anymap3).
- **Loading older messages can panic inside matrix-sdk** (matrix-rust-sdk #5416, "The chunk
  is not found", still open; not named as fixed in 0.20.0 or 0.21.0): `matrix::paging::backwards`
  makes it a failed load, clears the event caches at most every five minutes, and is the
  only caller of `Timeline::paginate_backwards` (`clippy.toml`). The cause seen on the dev
  homeserver with 0.19.1, all caches cleared at the start of every session of an account
  with an ignore list, is gone with 0.20 (matrix-rust-sdk #7397); the catch stays until the
  panic no longer shows on the dev homeserver for a while.
- **The test homeserver's own fault**: continuwuity now and then answers a sync with an
  error ("pdu should have a shortstatehash"), in bursts, and a server-backed test that waits
  for something then times out (seen in the threads, people and media tests, on `main` as
  on a branch). A second run is the remedy; a fresh database for it may be worth trying.
- **A block of messages twice in a loaded timeline**: once, in the archive's server test, four
  messages of a flood stood twice, right after themselves, while sync still brought the newest
  ones. Archive and catch up count an event once. `matrix-agy` traced it to matrix-sdk-ui 0.19.1:
  a live timeline built while sync brings a batch gets that batch twice. The room view can show it
  too; fixed on our side (`dup-block`, merged 2026-11-21). matrix-sdk-ui 0.20.0 fixes the race
  (PR #7284 in its changelog), and matrix-sdk 0.20.0 no longer sends a timeline's updates out
  of order when sync, the send queue and paging from the store meet (#7468), another way to a
  message twice. Our fix stays as a safety net: 0.20.0 can still apply updates twice when a
  timeline falls more than 32 updates behind (`RecvError::Lagged` reloads the events but keeps
  the old receiver; checked 2026-11-21 on `main` and again in the 0.20.0 source on 2026-11-27,
  matrix-rust-sdk issue #7533; fixed in 0.21.0 by PR #7570).
  Seen once more on 2026-11-23, in the same test on the 1.0.2 release commit: after a flood,
  three messages stood again after forty newer ones, and keeping the later copy in place made
  them the "newest". A server test that collects again and again while 1500 messages come in
  caught the shape (in 11 of 49 collections): the event cache held each message once and in
  order, and the timeline had the newest few again after them. Since 1.0.3 what is collected
  keeps each event at its first copy's place, as the room view does.
- **Wedged 1-to-1 Olm sessions leave messages stuck on "sender not confirmed"**: when a client
  loses or rolls back its Olm session with a peer and misses an `m.room_key` to-device event,
  key backup can still decrypt the message (`InsecureSource`), leaving the timeline stuck on
  "sender not confirmed" until the receiver happens to message that peer. `matrix-sdk-crypto
  0.21.0` still leaves two gaps in its own unwedging: when no Olm session exists for the sender
  device (`matrix-rust-sdk` #3427), `mark_device_as_wedged` does nothing; and when an existing
  session is older than the one-hour `UNWEDGING_INTERVAL`, it claims a fresh one-time key and
  saves the new session, but encrypts its `m.dummy` over the old session before saving the new
  one and places that request in a queue `OlmMachine::outgoing_requests` never drains
  (`matrix-rust-sdk` #7488). `matrix::unwedge` watches undecryptable Olm to-device events across
  the TUI, browser and `serve` and, within bounded per-device (one hour) and global rate limits,
  sends an encrypted `m.dummy` over the newest session (`encrypt_and_send_raw_to_device`, using
  `matrix-sdk`'s zero-dependency `experimental-send-custom-to-device` feature) so the sender
  decrypts a PreKey message, creates a new inbound Olm session, raises its wedging index for
  our device (`olm_wedging_index`), and therefore re-shares its active Megolm session on its
  next message. Two narrower
  gaps stay accepted without vendoring `matrix-sdk-crypto`: a stale existing session younger
  than one hour stays inside the SDK's `UNWEDGING_INTERVAL` until it ages past an hour, and a
  failed PreKey decrypt against an existing session hits an SDK bug that passes our own user ID
  instead of the sender's to `mark_device_as_wedged` (the public SDK cannot drop an existing
  Olm session or force a key claim when one is already stored).

### The agent channel (as of 1.0.0)

- `listen` on the command line does not tell an answer that arrived during a gap in the
  sync and is loaded later, and in a room that shows no message within three pages when a
  watch begins it can tell loaded history as new once. The MCP tools do neither.
- A long `wait_for_message` is a row of short ones, each looking at the room anew. Its
  progress notices start their beat anew with each look, so about one a minute is left out;
  and if `serve` stays away, the wait ends with "nothing new" and only the next call says
  what is wrong.
- In a room that holds no message at all, what is written between an agent's first wait or
  read and its next call is not handed over, unless the agent sent something first. The MCP
  server cannot tell an empty room from one whose messages could not be loaded, and taking
  the second for the first made old history news. Since 1.9.1 `serve` says when a read
  reached the room's start (`"start": true`); the MCP server does not use it for this yet.
- When the user verifies a device, or a key comes late, messages that were shown as
  untrusted or unreadable before are handed over as theirs, however old; the tool's
  description tells the agent to look at the time.
- A wait hands over twenty messages at most; with more, the older ones of the backlog are
  left to `read_messages` (as designed), also those it owed. Only one that was handed over
  before and edited since comes again with the next wait.
- Seen once and not again in seven tries: a `read` right after the first `send` of a fresh
  `serve` listed the new message twice.
