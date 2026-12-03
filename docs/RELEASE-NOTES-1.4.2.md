# matrix-rat 1.4.2

An Enter key on the phone's key bar, so what the arrow keys reach can be opened or changed
without touching it; a new room no longer shows as "Empty Room"; and the app asks the server
for nothing more once a room is left.

## Before you upgrade

- **Nothing changes in your profile or your browser's data.** 1.4.2 reads and writes them
  as 1.4.1 did; going back to 1.4.1 works.
- **For packagers:** no new crate; `matrix-sdk`, `matrix-sdk-ui` and `matrix-sdk-base`
  stay pinned at `=0.20.0`.

## New

- **`↵` (Enter) on the phone's key bar**, between `Alt` and `←`:
  `☰ · Esc Tab Ctrl Alt · ↵ ← ↑ ↓ → · Paste`. With the on-screen keyboard closed, the arrows
  move to an entry and `↵` acts on it as Enter on a keyboard does: a Settings row changes,
  a room in the list opens, a menu item runs. The keyboard stays closed unless what opens
  is a field to type in (as with `☰`). In the message box `↵` does what your phone
  keyboard's Enter does: it starts a new line, or sends if **Settings → Enter on phones**
  says `send`; `Alt` then `↵` is a line break either way, and the `➤` block beside the box
  always sends. The key is as wide as the arrows. To make room on narrow screens the
  bar shortens `Ctrl` to `Ctl` and `☰` to `≡` before the keys get narrower: at 41 columns
  the arrows and `↵` are three cells wide, at 36 two, as the arrows were in 1.4.1, with
  every key there. The price of the new key: at some widths the arrows are one cell
  narrower than in 1.4.1, at 39 and 40 columns (two instead of three; a 360-pixel Android
  phone has 39), 45 to 49 (three instead of four; a 412-pixel one has 45), 34 and 35, and
  52 to 57. On still
  narrower bars `Tab` gives way first, then `Ctrl`, as before; `↵` stays down to 15
  columns.

## Fixed

- **A room no longer shows as "Empty Room".** A room new to this session (made or joined
  on another device, or any room right after logging in) could show in the list as
  "Empty Room" instead of its name, and stay so until something happened in it or the
  page was reloaded. The app asked for the room's name while the first news of the room
  was still being stored, and that early answer could replace the right name. It now
  never asks at that moment: until the name is stored, the list shows what is already
  known of the room, and the name follows as soon as it is. Seen in the browser with
  Tuwunel; 1.4.1 had it too.
- **No read receipts for a room you have left.** Marking a room read right after leaving
  it (or after it was left from another device) could still send its read receipt, which
  the server refused. The app now checks before each receipt that the room is still
  joined, also between the two receipts of one room.
- **No more requests for a room you have left.** When a room was left or forgotten from
  another device while it was open here, the app could still ask the server for that
  room's older messages and its member list, and the server refused (seen on Tuwunel,
  which reports such a leave together with a fresh place in the room's history). The app
  now stops following a room the moment it is no longer joined, and asks for nothing
  more of it. A room you rejoin, or an invitation you accept, loads as before.
- **`trunk serve` in a fresh checkout** (for those who build the browser app themselves).
  It stopped with "error taking the canonical path to the watch ignore path" until the
  Python tests had run once, because `web/Trunk.toml` named a folder that only they
  make. The list now names only folders that are in the repository. The release build
  (`trunk build`) was never affected.

## Tests

2,265 unit tests (12 more than 1.4.1; `matrix-rat`, `matrix-rat-engine`, `matrix-rat-web`,
plus 3 unit and 6 doc-tests in vendored `ratzilla`), 84 tests against a real homeserver
(the whole server suite passing in one run on Continuwuity 26.11 and in one on Tuwunel 2.0),
and 294 headless Chromium checks (0 CSP violations, 0 console errors), all passing in one
run on Continuwuity 26.11 and in one on Tuwunel 2.0.

New: unit tests for the key bar's `↵` (the key and its modifiers; the bar's layout at
every width from 13 to 64 columns; what `↵` does in the message box under both settings,
with a completion open and while editing a message; that it stays Enter in Settings, the
room list, the timeline and the login fields; each once as a tap and once as a click), for
rooms that are no longer joined (no receipt, no request for older messages), and four
headless checks that tap the key on a phone-sized page, among them `↵` changing a
Settings row with the keyboard closed and the message box under both settings. A test
holds `web/Trunk.toml`'s watch list to folders that every checkout has. Three tests show
that working out a room's name never writes over the one the app stores, and the lint
configuration refuses the call that did. The headless check of the sync nudge now
counts restarts by the requests that only a restart makes, so a server that answers at
once no longer fails it.
