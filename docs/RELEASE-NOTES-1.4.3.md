# matrix-rat 1.4.3

Three fixes from use: room pictures in the browser stay with their rooms when the list
scrolls (seen on the iPad); **Join a room** finds a room by its address and looks at
matrix.org's list when your server's has nothing; and a bridged room says "via Signal" in
its header instead of a label on every message its bridge sends.

## Before you upgrade

- **Nothing changes in your profile or your browser's data.** 1.4.3 reads and writes them
  as 1.4.2 did; going back to 1.4.2 works.
- **For packagers:** no new crate; `serde_json` goes from 1.0.154 to 1.0.157 (see
  **Fixed**); `matrix-sdk`, `matrix-sdk-ui` and `matrix-sdk-base` stay pinned at `=0.20.0`.

## Changed

- **Join a room and Browse public rooms are one entry**, the first in `Ctrl-N` (and
  **Join a room…** in the command palette). What you type decides what happens:
  - a room's address (`#room:server`, `!id:server`) or a matrix.to or `matrix:` link
    shows that room, with **Join** or **Ask to join** (a room you are in opens);
  - a person's address (`@name:server`) or a link to them opens their profile, where a
    chat starts;
  - anything else searches your server's list of public rooms. When it has nothing for
    the words, matrix.org's list is searched for them, and the line above the list says
    so ("… public rooms on matrix.org (none on this server)"). A server typed under
    **Server** is searched on its own, as before.

  Joining by address now shows the room before you join it. The chooser has four entries,
  so **Browse public rooms** moved from `5` to `1`.
- **Bridged rooms say which network they reach**, in the room header (`#family · via
  Signal`, `@Alice · via WhatsApp`) and in the room info (**Bridge**). The label "sent on
  the sender's behalf" is gone from messages the room's own bridge sent: the app reads
  the bridge from the room (`m.bridge`) and accepts messages its bridge bot encrypted. A
  message encrypted by anyone else in the sender's name keeps a warning, now short and
  hard to miss: **⚠** in the warning colour by the sender's name, with the words in the
  message's details (`i`) and in the help's new **Signs** list. A bridge that does not
  announce itself in the room cannot be told from anyone else, so its messages keep the
  ⚠. For agents (`matrix-rat mcp`) nothing changes: a bridged message is never taken as
  the user's.

## Fixed

- **`serde_json` 1.0.157**, for three advisories published after 1.4.2
  ([RUSTSEC-2026-0649](https://rustsec.org/advisories/RUSTSEC-2026-0649),
  [RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650),
  [RUSTSEC-2026-0659](https://rustsec.org/advisories/RUSTSEC-2026-0659)): crafted JSON
  could give a raw value that is not one valid JSON value, get past the nesting limit and
  overflow the stack, or, in a map with `bool` keys, produce an error message that is not
  valid UTF-8, which is undefined behaviour in Rust. matrix-rat reads JSON written by servers and by other people, so it
  takes the fixed version.
- **Room pictures in the browser no longer swap places.** After scrolling the room list,
  a room could show its neighbour's picture (seen in Safari on the iPad). Every picture
  was drawn through one shared canvas, which Safari could read after the next picture had
  already replaced it. Each picture is now scaled by the app itself and put straight into
  its own place, with nothing shared between them.
- **A room's address in Browse found nothing.** It was sent to your server's list as
  search words, and a server lists only the rooms that asked to be listed. Now an address
  or link names the room itself (see **Changed**); when a list is empty, the app says
  where else to look: another server's list, or the room's address.

## Tests

2,286 unit tests (21 more than 1.4.2; `matrix-rat`, `matrix-rat-engine`, `matrix-rat-web`,
plus 3 unit and 6 doc-tests in vendored `ratzilla`), 85 tests against a real homeserver
(the whole server suite passing in one run on Continuwuity 26.11 and in one on Tuwunel 2.0),
and 294 headless Chromium checks (0 CSP violations, 0 console errors), all passing in one
run on Continuwuity 26.11 and in one on Tuwunel 2.0.

New: unit tests for scaling a picture in the browser (area averaging, colours weighted by
their alpha, the crop, the same size passed through without a copy); for the merged
**Join a room** (an address, a link, a person, words; matrix.org's list asked once and
only when yours is empty, quiet when it cannot be reached; a search under way called off
by a pasted address; server names compared without case); for reading a room's bridge
(both event types, missing fields, several bridges), which messages keep the ⚠, the
header at narrow widths and the ⚠ by the name; and one test against a real server that
the bridge is read when a room opens and follows a change live.
