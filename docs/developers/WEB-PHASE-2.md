# The browser app: how it is made, and why

This page holds the reasons behind the browser app that comments in the code point to: the workspace,
the page around the engine, phones, files, and what the served files must keep to. It began as the
plan of 1.2.0 ("phase 2", hence the name of the file) and keeps what is still true. What a module
does in detail stands at its top. Phones, pictures and storage sizes go on in
[WEB-PHASE-3.md](WEB-PHASE-3.md).

## 1. The workspace

- Three packages: `matrix-rat` at the root (the command line), `matrix-rat-engine` in `engine/`
  (everything else, for the terminal and for wasm32), `matrix-rat-web` in `web/` (the page's shell, a
  cdylib for the page and an rlib, so that its pure modules are tested natively).
- `default-members` leaves the web package out: `cargo build`, `cargo run` and `cargo test` at the
  root mean the terminal app and its engine. trunk builds the page in `web/`.
- One version for all three: the engine reports its own (`doctor`, `mcp`), which must stay the app's.
- What two packages use is named once, in `[workspace.dependencies]`; so the exact pin of matrix-sdk
  exists once. The web package does not use the SDK.
- The files of the engine lie in `engine/`. Leaving them in `src/` with a manifest elsewhere was
  considered: a package whose sources lie outside it misleads readers and tools.
- The code that only the terminal needs (`shell::terminal`, `agent`, `runtime` and others) stays in
  the engine, behind `cfg(not(target_family = "wasm"))`. Moving it out would make much of `App`
  public.
- Profiles live in the root manifest only, since cargo ignores them in members. `[profile.web]` is
  the browser's: optimised for size, because the page downloads it.
- `cargo deny` checks the browser's dependencies too. An advisory there that cannot be fixed from
  here is listed with its reason; leaving the browser's graph unchecked would hide every later one.
- The web package denies `clippy::await_holding_refcell_ref`: no borrow is held across an `.await`.

## 2. The web shell

**Start.** The page refuses to run in a frame. It installs a panic hook that logs only where it
happened and shows "matrix-rat stopped" with a way to reload: on wasm32 a panic ends the whole
module, so nothing can catch it (also not the one around matrix-sdk #5416, `matrix::paging`). It
waits for the bundled font before ratzilla measures a cell, or the grid would be off. The theme
pairing follows `prefers-color-scheme` while the app runs. `?demo` in the address starts the demo.

**The loop.** One thread, no runtime of our own.

- Input is handled at once, in the DOM listener. The browser allows opening the phone's keyboard,
  `window.open`, writing the clipboard and the file picker only inside the user's gesture; an event
  handled later has lost it.
- Some DOM calls fire events at once. So the effects are taken out while `App` is borrowed and carried
  out after the borrow ends. A listener that finds `App` borrowed queues its work, and the handler
  under way does it before it returns. A failed borrow would be a panic.
- Drawing never uses ratzilla's `draw_web`, which redraws on every animation frame. The shell asks for
  one frame when something changed or the window was resized. A new size goes to the app before that
  draw, so nothing is drawn once at the old size.
- Leaving the page needs no saving: what goes to `localStorage` is written at once, and the SDK's
  send queue lies in IndexedDB. The drafts are the exception: a write into IndexedDB that is begun as
  the page goes may never be done. So the page leaves those that the store has not confirmed in
  `localStorage` (`mr.pending_drafts`, `web/src/drafts_left.rs`), and the next one puts them back in
  the way the terminal app does with its `pending-drafts.json`. There they are plain text, beside the
  key of the encrypted store, so no less protected than in it. They go as soon as the store has them,
  and with a logout. Only the page that has the login touches them.

**Keys and mouse** come from our own listeners, never ratzilla's: those know no paste, touch, wheel or
input methods, and sit on the grid, which is replaced on a resize (ratzilla #192).

- Alt with a letter or digit is read from the key's place (`code`), because macOS puts the composed
  character into `key`. AltGr with a printable key is the plain character. Chords with Cmd are left to
  the browser.
- `preventDefault` only for what the app handles in its current screen (`App::binds`) and does not
  hide in the browser. So `Ctrl-F` and `Ctrl-P` stay in the app, and `Ctrl-G` stays the browser's.
- A tap is a left click. A long press (500 ms) is a right click and opens the context menu. A vertical
  swipe scrolls. The page itself never moves, so a swipe in the chat scrolls the messages.

**What the engine asks** comes to the shell as an `OsRequest`. A link opens only if it is `https:`,
`http:` or `mailto:`, with `noopener,noreferrer`. The outside programs of the terminal app (editor,
player, translation and so on) are never asked for: the browser's `Probes` finds none, and the
actions are hidden (§3).

**Notifications while the app is open.** Permission is asked from a tap in the settings, never at the
start. They are shown through the service worker, since Android's Chrome refuses `new Notification` in
a page. A click looks for the page that runs the live session, brings it to the front and tells it the
target. An unknown room is never previewed or joined that way. Notifications while the app is closed
are Web Push ([NOTIFICATIONS.md](../NOTIFICATIONS.md)).

**`Storage`** is `localStorage`, under keys that begin with `mr.` (`web/src/storage.rs` lists them). A
full storage comes back as a write error, which the engine shows. There is one profile per browser
profile.

**Stores, session and login** live in the engine (`engine/src/matrix/auth/`).

- *Stores:* IndexedDB under a prefix of their own for each login, encrypted with a random passphrase
  in `localStorage`. There is no unlock prompt (the user's decision); against script on the same
  origin the passphrase guards nothing (§7).
- *The session record* holds the homeserver, the kind of login, user, device, tokens and the mark of a
  soft logout. Renewed tokens are saved at once: else the next start would offer a refresh token that
  was used already.
- *At the start*, before any client opens a database, those that belong to no saved session are
  deleted. After a logout the SDK keeps its connections open, so deleting has to wait for the next
  page. A start never opens stores that are gone: an empty encryption store would give an old device
  new keys.
- *One page* runs the session per origin. Two would spend each other's refresh tokens and fork the
  device's keys. The page holds a Web Lock for its whole life; another one offers "Use here", which
  takes it, and then waits until the first page's worker has ended, whose last act saves the tokens.
  Reload on the page it was taken from takes the session back without the question: the loader leaves
  the time of the tap in `sessionStorage`, which counts once, for 10 seconds. The demo takes no lock.
  A page that the browser froze, that lost the session or that crashed arms a write fence
  (`set_browser_write_fenced`): it saves no session and no tokens any more, unless it gets the lock
  back. Whatever writes for the session has to ask the fence first.
  `web/src/lock.rs` has the whole protocol, and what happens without Web Locks.
- *Login by the browser (OAuth)* goes by redirect. The SDK keeps a login under way only in memory, and
  the redirect loads the page anew; so the verifier, the state and the device id wait in
  `sessionStorage`, with a copy in `localStorage` by the state, because Chrome's back-forward cache
  can hand the returning page a stale `sessionStorage`. A copy waits half an hour at most. The token
  request is our own.
- The page registers as a web client on https and as a native client with a loopback redirect on
  `localhost`, since account services refuse a web client with one. On plain http elsewhere this login
  is not offered.
- Client ids are kept by issuer, homeserver and redirect address: a homeserver that names another's
  account service cannot plant a client id under the other's entry. A client id the server no longer
  knows is dropped: on the token endpoint's `invalid_client`, and when a page start finds a login
  under way but no answer, because an account service shows an unknown client id on its own page and
  never comes back.
- The answer's state is checked, then its issuer (RFC 9207). `whoami` names the device the stores are
  made for. A login that cannot be kept is revoked, but not one that may be of the device in use.
- *Soft logout and logging in again:* the device, the client id and the stores are kept. One rule
  decides for every login again (`record::relogin`): another account is refused; the same device
  without its stores, their passphrase or its record is refused, as new stores would give it new
  keys; another device gets a fresh store. A saved session of another version, a damaged one or
  another session's is never written over.
- *Logout* removes the record and the passphrase first, so the stores cannot be read from then on,
  then tells the server, then reloads. The next start deletes the stores. A logout the server did not
  hear of is said after the reload, by a code, never as text.
- *The test build's leftovers on the same origin, at the first start:* its device is logged out, best
  effort and only over https, and its keys and databases are deleted whatever the logout did.
- *Logs:* the record, the passphrase, tokens, the OAuth code, state and verifier, ids and addresses
  never go into the browser's console, a note or an error text. Logs name kinds only.

**One grapheme per cell.** ratzilla as published writes each cell with `innerHTML`; our copy writes
text. The rule stays all the same, tested on every screen that shows message text: a cell holds one
grapheme at most and never the start of markup. Our own code writes text with `textContent` only.

## 3. Phones and the text field

**The key bar** is drawn by the engine (`engine/src/ui/keybar.rs`) where the pointer is coarse;
`mr.keybar=always|never` in the browser's storage overrides that. A touch on it does not take the focus
from the text field, so the phone's keyboard stays open. Ctrl and Alt work as in Termux: a tap holds
the key for the next one, a long press locks it. The bar's `☰` opens the palette by a command of its
own, not as `Ctrl-P`, since the palette can be bound to another key.

**Every action has a way without Esc, Ctrl, Alt or a key that phones lack:** a default key that a
phone's keyboard or the key bar has, the command palette, or a tap target.

**Hidden in the browser** are the actions and settings that cannot work there; the lists are in
`engine/src/platform.rs`. A page cannot quit or suspend itself, hand a file to another program or run
local programs, and there is no search index. An action that could only say that it does not work is
hidden, not kept with a note. Fields of the configuration without a row in the settings are read and
ignored there.

**Esc by place.** Esc, the part of a window's footer that names Esc, and a tap beside the window go
through one function (`close_modal`), which steps back one level or closes. Except where a stray tap
must not act: a tap beside the login, the recovery key or a verification does nothing, and the user
info and your own profile ignore it while they wait for the server. The footer's Esc part is a tap
target in every window: beside a window there is often only one column on a phone.

**Two tests keep it so** (in `engine/src/app/inventory/`: `phone_ways.rs` and `closing.rs`), for the
terminal and the browser alike: every action has a way on a phone or is on the hidden list; and for
every window and each of its states, Esc and a tap on the footer's Esc part leave the same state, also
40 columns wide.

**The Send button and the native text field.** An iPhone opens its keyboard only for a focused field,
and input methods, dictation and autocorrect work only there. So on phones a native field lies
invisibly over the cells of the focused text, and Send is part of the grid. `mr.text_field=always` puts
a visible field and button below the grid; `never` is the page without a field.

**On a computer** the field is there too (since 1.9.2, `web/src/typing.rs`), because only in a focused
field do dead keys, the Compose key and input methods work. The app still takes every other key itself,
and no pointer reaches the field. It holds the app's text around the caret only, as the browser takes
milliseconds to lay out a long draft with every key. For a secret it is always empty: what a dead key
makes goes to the app as keys, what a password manager puts there is dropped, and the app's secret is
never in the page.

**The composer as a native text field.**

- The field mirrors one text target of the app (`App::text_focus`): the text field of the open window,
  the room filter or the composer. Without one it is disabled, so nothing is typed into a target that
  cannot be seen.
- What is typed goes to the app as `InputEvent::Edit`, which has a path of its own. A paste would
  attach dropped file paths and send no typing notice. In the composer the change is reduced to one
  splice, so that mentions keep their place through autocorrect.
- The shell never writes the app's text back into a field that just sent it: iOS autocorrect breaks
  when the value changes under it.
- The focus is given inside the user's gesture, or the phone's keyboard does not open. The caret is
  written only into a control that has the focus and keeps it: iOS gives the focus to a control whose
  selection is set inside a tap, which wakes a bar for a keyboard that is not there.
- After a tap on anything but a text, the keyboard is there while the user writes, which the app says
  (`engine/src/app/text_field/writing.rs`): `Edit` and `Reply` open it, the cross of a file leaves it as
  it is, a room or a message closes it. That the composer has the keys says too little: it has them in
  every opened room. The key bar's keys and the keyboard's own `Go` go by the same, and a window over
  the composer leaves the keyboard as it was before. The app hears of the field's `blur` at once: the
  next tap may come before the next beat.
- At a real keyboard nothing covers the chat, and the composer keeps the focus that it has: dead keys
  and input methods work only there. What tells of one is a key while the phone's own keyboard is closed
  (`HardwareKeyboard::in_use` in `web/src/field/routing.rs`), until that opens again. The focus alone
  tells nothing: Android's Back closes the keyboard and leaves it.
- Android asks the one that came last for Back: the keyboard, or the page while a window is open in it. So
  the page is asked first where the window was opened over the keyboard. It then closes the keyboard
  itself, by taking the focus from the field, and asks for the next Back as well, which closes the window
  (`web/src/back.rs`). No opening of the keyboard takes more than one Back from it: the page may be wrong
  about the keyboard, and a window must not stay open for that.
- With the messages in focus the field shows the draft but is not focused, so a letter typed on a
  phone never reaches the messages' one-key actions.

**The grid follows the visual viewport.** A phone's keyboard shrinks only the visual viewport, without
a `resize` of the window. So the page is pinned to it, and each change makes ratzilla measure again.
While the page is zoomed by pinching, the pin is dropped and the page keeps its full size. iOS sometimes
closes the keyboard without a last event; so the pin is also checked on every beat (250 ms), and 150 and
400 ms after the field loses the focus.

**Whether the phone's keyboard is open** is judged in one place, from the same sizes
(`KeyboardTracker` in `web/src/viewport.rs`). No browser says it, and an iPhone's keyboard sends its
letters as a real one does. So Enter in the message box goes by it too: a new line while the phone's
keyboard is open, also while the phone is turned.

An iPhone that was turned with its keyboard open says too little from then on: only the strip that lies
beside a real keyboard is taken off the height, and the rest of the keyboard covers the page, until the
page is loaded anew (seen with iOS 27.4, in the app on the home screen). `web/src/viewport/after_turn.rs`
knows that from the moment of the turn. While a text field has the focus and anything is missing of the
height, the keyboard counts as open, and the page gets the height that the keyboard left when it was last
told right. Where that was never seen, the page keeps the height it is told and its lower edge lies
behind the keyboard. A key that only a real keyboard has (an arrow, Escape, Ctrl or Cmd) ends it.

**The scroll position is fitted again on every change of height,** in both apps: the selected message
stays in view, or the newest one at the bottom when it was followed.

## 4. Files in the browser

- A page has no paths. Files come from the picker, a paste or a drop, and go to the app as chips
  (`files::Source`). An archive or a file to save comes back to the app and goes out as a download.
- **Sending:** at most 100 MiB, or the server's limit where that is smaller. A file over 20 MB is never
  held whole: it is read, encrypted and uploaded in slices, around the SDK's send queue
  (`engine/src/matrix/big_upload.rs` and the files in `big_upload/`). No picture is decoded in wasm to send it.
- **Saving:** at most 100 MB on phones and 250 MB on computers, checked against the size the message
  states, the server's `Content-Length` and the bytes as they come. Opening a file downloads it, too:
  opening needs a gesture, and a finished download has none.
- **Pictures for avatars** come from the picker, and the app checks the bytes; what the picker is told
  to offer is no check.
- **The archive** is written in memory. Where it would grow too large, the oldest messages are left out,
  and it says so.
- **Room keys** cannot be exported or imported: the SDK has that only outside the browser. The rows stay
  visible, greyed, with the reason. Keys come through the key backup.

## 5. Shipping

`.forgejo/workflows/release.yml` builds the page from the release's tag, and `web/tools/` finishes and
checks it. The site serves that archive, pinned by hash.

- **The content security policy** stands in a meta tag of `web/index.html`, first in the head, and
  `web/tools/check_dist.py` compares it word for word. No inline script or style, nothing from another
  origin, no analytics. `connect-src` allows any `https:` address, since any homeserver can be chosen.
  `media-src blob:` is for voice messages and videos, which play from their decrypted bytes. A meta tag
  cannot forbid framing, so the page refuses to run in a frame itself; the project's site sends the
  policy as a header, too.
- **The address:** storage belongs to an origin, so script on any other page of the same origin could
  read the tokens and the stores. No other page there may run any.
- **Versions:** the wasm-bindgen of `Cargo.lock`, `web/Cargo.toml`, `web/Trunk.toml`, `web/shell.nix` and
  the workflow must be the same. `web/tools/check_versions.py` checks that: after a `cargo update` a
  mismatch would otherwise show only as a broken page.
- **Fonts and icons** lie in `web/assets/`. DejaVu Sans Mono has the lines, blocks, arrows and symbols
  the app draws; emoji and CJK come from the system.
- **The service worker** (`web/sw.js`) keeps the app's own files, in a cache named for the build, and
  answers only requests for exactly those. It never touches traffic with a homeserver. A new build
  installs beside the running one and waits; the app offers the reload, and holds it back while a
  message is still being sent or something else would be lost. Its paths are relative to itself, so it
  works under any address. The page it keeps is `index.html` without the tag that preloads the wasm:
  Chromium hands out its compiled code only to a request that is there when the answer comes, so the
  loader itself has to ask.

## 6. Testing

- **Natively**, in `cargo test --workspace`: the pure functions of the web package (keys, wheel, touch,
  carets, the storage over a map, the locks' states) and the engine's side of everything above.
- **In headless Chromium** (`web/check/smoke.sh`), **in Firefox** (`web/check/firefox.sh`) and **the
  worker on IndexedDB** (`web/check/scenarios.sh`), against a test homeserver. They are not part of CI,
  since they need a homeserver and a browser on the runner. `web/AGENTS.md` has the commands.
- **By hand, on phones,** before a release that changes something there: the keyboard with every way to
  open and close it, turning, zooming, the caret, attaching and saving, the update, a start without the
  network. An iPhone is tried in Safari and from the home screen; each has a login of its own.

## 7. Risks

- **Script on the page is the whole account.** Whatever script runs on the origin reads the tokens and
  the store passphrase and opens the stores. So these are security rules, not style: no inline script,
  the strict policy, nothing from another origin (§5), `textContent` for our own text, one grapheme per
  cell (§2), no other page with script on the origin, and the rule for logs (§2).
- **IndexedDB only moves forward.** A newer SDK migrates the stores, and an older build cannot open them
  again. So the site is never rolled back to an older matrix-sdk; fixes go forward. A test build must
  never share the release's origin.
- **One thread.** The SDK's decryption and the first sync run where the drawing runs, so a large account
  can hold up the screen.
- **Safari's 7 days.** Safari deletes what a site stored after 7 days without a visit, which is a logout.
  Apps on the home screen are exempt, and the app asks for storage that is kept.
- **Without `indexedDB.databases()`** (Firefox before 126) stores that no session needs any more are not
  deleted at the start. What stays cannot be read without its passphrase.
