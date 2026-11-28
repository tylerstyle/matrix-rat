# Web app, phase 2: the real app in the browser and on phones

Part of 1.2.0 ([`PLAN.md`](PLAN.md) §6.1, where the user's decisions stand; this document does
not reopen them). Written 2026-11-28 from the code at `c54ba1c` (1.1.0), the phase 0 test
build (branch `web-spike`, crate `web-spike/`, tested build `acec2e6`) and ratzilla at
`2f6f7ef`. Looked up for it: ratzilla's versions on crates.io, the commits on its `main`, its
issue #192 and PR #194. To be reviewed by matrix-agy before any step is built.

Phase 1 ([`WEB-PHASE-1.md`](WEB-PHASE-1.md), released in 1.1.0) made the core build for
`wasm32-unknown-unknown` and gave it the `matrix_rat::engine` surface. Phase 2 puts the real
`App` and `ui::draw` into a browser through ratzilla, splits the repository into the three
crates the user named, and ships the result on GitHub Pages. The user's measure for 1.2.0:
"the web app usable in browsers and on phones at least as the test build is", with the key
bar and "every action reachable without Esc, Ctrl or Alt". Phase 3 (1.3.0, the phone
version) is not in here.

## Where the code stands

- **One package**, `matrix-rat` 1.1.0. The library (`src/lib.rs`) keeps every module private
  and exports `pub mod engine` and `pub mod cli`; the binary (`src/main.rs`, 805 lines) uses
  only `matrix_rat::cli` (`main.rs:17-19`). 317 tracked files under `src/`: 201 `.rs` files
  and 116 insta snapshots (`src/app/snapshots` 50, `src/ui/snapshots` 63,
  `src/ui/timeline/snapshots` 2, `src/snapshots` 1), about 210 000 lines together.
- **The browser build is checked, not run.** `scripts/check.sh` and the `browser` job of
  `checks.yml` (`checks.yml:53-56`) compile the library for wasm32; nothing drives it. In the
  browser today: no session restore, and login stops with "logging in is not available in
  the browser yet" (`matrix/auth.rs:107-116`); search everywhere ends with "Searching
  messages is not available in the browser" (`matrix/search.rs:341`); the picture encoders
  make nothing.
- **The terminal shell** is `shell::terminal::run` (`shell/terminal.rs:468`, 1022 lines, in
  the library). One `tokio::select!` (`:704`) over terminal events, Matrix events, a 250 ms
  tick (`MissedTickBehavior::Skip`), the three search debounces (`wait_deadline`, `:785`)
  and the results of the runners (editor, paste tools, player, recorder, notes, summaries,
  pictures). It draws only when `take_dirty()` says so. `carry_out` (`:421`) handles the
  three `OsRequest`s: `Open`, `RaiseWindow`, `ClearNoticeIcons`. Besides the engine surface
  of phase 1 (its step 7b) it uses 23 `pub(crate)` parts of `App` for what only the terminal
  has: `suspend_requested`, `images.forget_encoded`, `image_cleanup`, `take_editor_request`,
  `take_paste_request`, `take_audio_start`, `take_record_start`, `take_wav_requests`,
  `take_note_starts`, `take_summary_start`, `start_images`, their `on_*`/`finish_*`
  answers, `stop_audio`, `stop_notes`, `cancel_recording`, `set_audio_dir`; and the
  crate-private modules `audio`, `catchup`, `clipboard`, `editor`, `images`, `notify`,
  `portal`, `textcmd` and `watch`.
- **The test build** (its own small app and drawing, not `App`) proved on an iPhone (Safari
  and the home-screen app) and in Firefox: OAuth login by redirect (`oauth.rs`, from `:57`);
  the IndexedDB stores with a passphrase in `localStorage`, and session restore
  (`matrix.rs:123-283`); logout with a reload, and the stores deleted at the next start
  (`web.rs:159`); the grid following the visual viewport (`lib.rs:73`, `web.rs:364`); its own
  listeners on the document and `#term` instead of ratzilla's (`lib.rs:89`, `cell_at` at
  `:165`); the line field with its Send button (`index.html`, `web.rs:301`); refusing to run
  in a frame (`web.rs:275`); the content security policy in a meta tag; trunk's loader moved
  into a file with SRI (`tools/post_build.py`); publishing to `gh-pages` by hand
  (`publish-pages.sh`); a headless check (`check/drive.mjs`, Chromium over CDP, 45 of 45).
  Its wasm is 9.6 MB.
- **ratzilla.** 0.3.1 (2026-06-08) is the newest on crates.io. `main` at `2f6f7ef` adds #189
  (`size()` matches the grid it builds) and #191 (the grid is kept on a resize that keeps its
  size); the test build pins that revision and needs both. Still missing: only `keydown` and
  mouse events, no paste, touch, wheel or input methods; #192 (its listeners sit on the grid,
  which is replaced on a resize) is open, with PR #194 open. The DOM backend measures `#term`
  only on a window `resize`, empties it then (`dom.rs:165-180`) and puts the grid back in the
  next draw (`dom.rs:313`); it writes each cell with `innerHTML` (`dom.rs:354`);
  `draw_web` redraws on every animation frame.
- **matrix-sdk 0.20.0** keeps a started OAuth login's data only in memory
  (`authentication/oauth/mod.rs:265, 1076`), so the test build's own token request is still
  needed after a redirect. Its scopes are the stable names (`urn:matrix:client:api:*`,
  `urn:matrix:client:device:…`, `mod.rs:851-853`); the test build (0.19.1) asked with
  MSC2967's. Room key export and import exist only natively
  (`encryption/mod.rs:1865, 1926`).

## Decisions

### 1. The workspace

```
Cargo.toml          [workspace] and the package matrix-rat: the terminal app
Cargo.lock          one for all three crates
src/main.rs         the command line, unchanged
engine/Cargo.toml   matrix-rat-engine, library matrix_rat_engine
engine/src/         today's src/ without main.rs
web/Cargo.toml      matrix-rat-web (cdylib and rlib)
web/src/  web/index.html  web/style.css  web/sw.js  web/Trunk.toml
web/assets/ (fonts, icons)  web/tools/  web/check/  web/shell.nix
themes/ contrib/ assets/ docs/ scripts/ clippy.toml deny.toml: stay where they are
```

- `[workspace] members = [".", "engine", "web"]`, `default-members = [".", "engine"]`,
  `resolver = "3"`. At the root, `cargo build` builds the app and its engine and never the web
  crate; `cargo run` runs `matrix-rat`; `cargo test` runs the engine's tests as today (the
  unit tests, and the server tests with `-- --ignored`), so `fury-check.sh` and every habit
  keep working. All three crates `publish = false`.
- `engine/` and `web/`, not `crates/…`: two directories, short paths. Considered and
  rejected: leaving the files in `src/` with `engine/Cargo.toml` pointing at `../src/lib.rs`.
  Nothing would move, but a package whose sources lie outside it misleads readers and tools.
- `[workspace.package]` holds `version`, `edition = "2024"`, `rust-version = "1.99"`,
  `license`, `repository`; every crate takes them with `.workspace = true`. One version for
  all three: the engine reports its own (`env!("CARGO_PKG_VERSION")` at `doctor.rs:148`,
  `doctor/here.rs:130`, `agent/mcp.rs:479`), which must stay the app's.
- `[workspace.dependencies]` holds `matrix-sdk`, `matrix-sdk-ui` and `matrix-sdk-base` at
  `=0.20.0` (with `default-features = false`; each crate adds its features, natively and for
  wasm as now), `ratatui` 0.30.2, and whatever else two crates use. The exact pin exists
  once. The web crate does not use matrix-sdk at all, only the engine.
- **The first cut**, in this order:
  1. *A prep step before the move.* `watch.rs:199` compares a process's name with
     `env!("CARGO_PKG_NAME")`, which would read "matrix-rat-engine" in the engine: it becomes
     the literal `"matrix-rat"`. A test in `logging.rs` pins that the default filter
     `off,matrix_rat=info` (`logging.rs:15`) lets `matrix_rat_engine::…` targets through
     (EnvFilter compares targets by prefix; if the test says otherwise, the filter names the
     engine too). The `MATRIX_RAT_LOG` examples in the README then keep working.
  2. *The move, one commit.* `git mv` of the 200 `.rs` files to `engine/src/`, and of the
     116 snapshots to `engine/src/**/snapshots/` under new names: insta names a snapshot
     file after the crate (`matrix_rat__app__attach__tests__chips.snap` becomes
     `matrix_rat_engine__app__attach__tests__chips.snap`), contents unchanged. Content
     changes only where the build needs them: the manifests; the 16 `include_str!` in
     `theme.rs:17-54` (`../themes/` and `../contrib/` gain a `../`); `ui/mod.rs:389`
     (`CARGO_MANIFEST_DIR` is now `engine/`, so the screenshots go to `../docs/screenshots`);
     `main.rs:17` (`matrix_rat::cli` becomes `matrix_rat_engine::cli`). `theme.rs` changes 16
     of its 1114 lines and every other file far less, so git sees renames, and `git log
     --follow` and blame follow. `scripts/check.sh` is green at this commit.
  3. *Separate commits after it.* The snapshots' `source:` lines (`src/…` becomes
     `engine/src/…`; insta compares only the contents by default, so this is tidying and
     stays out of the move). The living documents: `AGENTS.md` (structure, commands),
     `PLAN.md` §3, the README's development section, the 3 doc comments that name `src/`
     paths (`lib.rs:18`, `lib.rs:128`, `main.rs:11`), `clippy.toml`'s comment,
     `scripts/check.sh`, `checks.yml`, `release-binaries.yml`, `default.nix`. History stays as
     written: `docs/history/`, `docs/reviews/` (61 files), `DESIGN-1.1.md` (133 lines name
     `src/`), the review log's rows, `WEB-PHASE-1.md`.
- **Terminal-only code stays in the engine for now** (`shell::terminal`, `agent`, `runtime`,
  `watch`, `lock`, `logging`, `portal`, `focus`, the `cli` re-exports), behind
  `cfg(not(target_family = "wasm"))` as phase 1 left it. Moving it into the app crate would
  make the 23 `App` parts and the nine modules above `pub`, and the agent reaches deep into
  `matrix/`; the move commit would stop being a move. Later, if at all, once the engine's
  surface has settled after 1.2.
- **`default.nix`:** `version = (lib.importTOML ./Cargo.toml).workspace.package.version;`.
  The fileset gains `./engine` and `./web` (cargo reads every member's manifest even when it
  builds only the default members). `cargoLock.outputHashes` gets the hash of ratzilla's git
  revision. `postInstall` is unchanged (`contrib/` and `assets/` stay).
- **NUR:** version, source hash and `cargoHash`, as at every release; nothing else.
  `fetchCargoVendor` vendors the git dependency itself, `buildRustPackage` builds the default
  members, and the binary, the desktop file and the icons are where they were.
- **`release-binaries.yml`:** `grep -m1 '^version' Cargo.toml` (`:52`, `:61`) would find
  `version.workspace = true` or the workspace's line, depending on their order. It becomes
  `cargo metadata --no-deps --format-version 1` and `jq` for the package `matrix-rat`.
  `cargo build --release --locked` and `target/release/matrix-rat` stay.
- **`scripts/check.sh`** becomes:
  ```bash
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings
  cargo test --workspace
  cargo build
  ```
  The wasm line replaces `RUSTFLAGS="-D warnings" cargo check …`: clippy checks too, and
  `-D warnings` after `--` leaves `RUSTFLAGS` alone, so the dependencies are not rebuilt.
  `--workspace` adds the web crate's native tests.
- **`checks.yml`:** the `browser` job runs the same wasm clippy line (toolchain 1.99.0 with
  clippy and the wasm32 target). The trunk build runs in the Pages workflow (§5), not on
  every push.
- **cargo deny:** `wasm32-unknown-unknown` joins the targets (`deny.toml:7`), so the
  browser's graph is checked like the rest. `allow-git = ["https://github.com/ratatui/ratzilla"]`
  while the git pin lasts. RUSTSEC-2024-0388 is ignored, with this reason: `derivative` is
  unmaintained, with no known flaw; it is a proc-macro, so none of it runs in the browser,
  only in the build; it comes only through matrix-sdk-indexeddb → matrix_indexed_db_futures
  → wasm_evt_listener (`Cargo.lock`), which is not ours to replace. Leaving the browser's
  graph unchecked to avoid the entry would hide every later advisory there. The step checks
  the new crates' licences (web-sys, js-sys, wasm-bindgen, ratzilla, beamterm-renderer:
  MIT or Apache-2.0) and decides anything else cargo deny finds, each with a reason.
- **Clippy:** the root `clippy.toml` serves all three crates (clippy looks in the crate's
  directory and its parents), with its bans on blocking calls. The web crate also denies
  `clippy::await_holding_refcell_ref` (§2: no `RefCell` borrow across an `.await`).
- **MSRV 1.99** for all three. ratzilla is edition 2021 with no `rust-version`.
- **Profiles** live in the root manifest only (cargo ignores them in members). A new
  `[profile.web]` (inherits `release`, `opt-level = "z"`) builds the browser's wasm, so the
  terminal's release profile stays as it is.

### 2. The web shell

`matrix-rat-web` is a cdylib with a `#[wasm_bindgen(start)]` function. Natively it builds its
pure modules for the tests; what touches the DOM is `cfg(target_family = "wasm")`, and
ratzilla, web-sys and wasm-bindgen are wasm-only dependencies.

**Start.**
1. Refuse to run in a frame (`web.rs:275` of the test build). Install a panic hook that logs
   only the location (as the test build) and shows an HTML overlay "matrix-rat stopped.
   Reload". On wasm32 a panic aborts the whole module (stable has no unwinding there), so the
   `catch_unwind` around SDK #5416 (`matrix::paging`) does not help in the browser. Drafts are
   in storage already.
2. Wait for the bundled font (`document.fonts.load`) before ratzilla measures a cell; else it
   measures the fallback font and the grid is off.
3. Read the configuration through `BrowserStorage`. Build
   `App::new_in_scheme(config, Box::new(BrowserStorage), Box::new(BrowserProbes), Some(handle), scheme)`,
   the scheme from `prefers-color-scheme`. `set_keyboard_enhanced(true)`: the browser reports
   Shift-Enter and every modifier. Start the worker with `matrix::spawn_with`, its
   `WorkerOptions` saying "browser" and carrying the OAuth answer, if any (below).
   `?demo` in the address starts the demo instead (`add_demo_space`, as `matrix-rat --demo`).
4. `Terminal::new(DomBackend::new_by_id("term"))`.

**The loop.** One thread, no tokio runtime; the engine's `rt` spawns with `spawn_local`.
- State: `Rc<Shell>` holding `RefCell<App>`, `RefCell<Terminal<DomBackend>>`, a queue of
  `InputEvent`s and a "frame requested" flag.
- Input is handled **synchronously in the DOM listener**: `on_event`, then the effects
  (requests, copy, title, the text field) in the same call. The browser allows `focus()`
  that opens the phone keyboard, `window.open`, clipboard writes and the file picker only
  inside the user's gesture; an event handled later has lost it.
- Re-entrancy: some DOM calls fire events at once (`focus()` runs the focus listeners). So
  the effects are taken out while `App` is borrowed and carried out after the borrow ends. A
  listener that finds `App` borrowed (`try_borrow_mut`) queues its event, and the current
  handler drains the queue before it returns. A failed borrow would be a panic, which stops
  everything (above).
- Matrix events: a `spawn_local` task, `while let Some(event) = events.recv().await`: borrow,
  `on_matrix(event)`, release, effects. The tick: `rt::interval(250 ms)` with `Skip`, calling
  `on_tick` and the search ticks. The three debounce deadlines: after each event the shell
  arms one timer for the earliest (`rt::sleep_until`), as `wait_deadline` does. Never a
  borrow across an `.await` (the lint above).
- Drawing: never ratzilla's `draw_web`. When `take_dirty()` says so the shell asks for one
  animation frame, and there runs `terminal.draw(|f| ui::draw(f, &mut app))` and
  `after_draw()`. ratzilla empties `#term` on every window `resize` and puts the grid back in
  its next draw, so every resize asks for a frame, dirty or not.
- Size: after a draw, if `terminal.size()` changed, `on_event(Resize(cols, rows))`.
- Focus: `FocusLost`/`FocusGained` from `visibilitychange` and the window's blur and focus;
  the engine's notices use them already.
- Leaving the page: nothing to flush. `Storage` writes are synchronous, and the SDK's send
  queue lives in IndexedDB, so what was not sent goes out at the next start. `beforeunload`
  asks only while `sends_out()` is true. (Ctrl-W in Chrome closes the tab; a page cannot
  take that key.)

**Keys and mouse** into the engine's input types, through our own listeners, never ratzilla's
(#192; keydown only): `keydown` on the document; pointer, wheel and touch on `#term`, which
stays when ratzilla rebuilds the grid inside it.
- Keys: a pure function over the event's fields (`key`, `code`, the four modifiers,
  `isComposing`, `keyCode`), unit-tested natively. Shift-Tab is `BackTab`. Ctrl with a letter
  is the lower-case letter with `CONTROL`. Alt with a letter or digit is taken from `code`,
  because macOS puts the composed character into `key` (Option-R gives "®"). AltGr (Ctrl and
  Alt with a printable key, `getModifierState("AltGraph")`) is the plain character. `Dead`,
  `Process`, `keyCode` 229 and `isComposing` are skipped: input methods go through the text
  field (§3). Meta chords are left to the browser (copy, paste, tabs). `preventDefault` for
  what the engine binds, so Ctrl-F, Ctrl-P, Ctrl-K, Ctrl-G and Alt-arrows stay in the app
  (checked by hand, §6). Chrome keeps Ctrl-N, Ctrl-T and Ctrl-W; §3 gives their actions
  other ways.
- Mouse: the cell from the grid's position and size (`cell_at`, test build `lib.rs:165`),
  as `Down`/`Up`/`Drag` with the button. Wheel: `ScrollUp`/`ScrollDown` per line, pixel and
  page modes brought to lines (a pure function).
- Touch: a tap is a left click; a long press (500 ms, moved less than 10 px) is a right
  click and opens the context menu wherever a right click does; a vertical swipe sends one
  scroll event per cell height moved, without inertia in 1.2. `#term` gets
  `touch-action: pinch-zoom` (no panning, zoom stays), `user-select: none` and
  `-webkit-touch-callout: none`; the page gets `overscroll-behavior: none`. So the page
  never moves and a swipe in the chat scrolls the messages (the second phone test).
- Paste: the `paste` event becomes `InputEvent::Paste(text)` while the grid takes the keys;
  in the text field the field takes it (§3). Pictures and files: §4.

**What the engine asks, and the browser's answer:**

| The engine | In the browser |
|---|---|
| `OsRequest::Open(url)` | `window.open(url, "_blank", "noopener,noreferrer")`, inside the gesture. Only `https:`, `http:` and `mailto:`; anything else gets the note "This link cannot be opened here". |
| `OsRequest::RaiseWindow` | `window.focus()`, which browsers mostly ignore |
| `OsRequest::ClearNoticeIcons` | nothing: there is no icon cache |
| `take_pending_copy` | `navigator.clipboard.writeText`, inside the gesture; a refusal gives the engine's "could not copy" note |
| `take_window_title` | `document.title`, when the setting is on |
| `take_notices_with_icons` | browser notifications, below |
| `mouse_on` | always on |
| `should_quit` | Quit and Suspend are not offered (§3). If it comes anyway: `shut_down_worker` and the overlay "Closed. Reload to start again." |
| editor, paste tools, player, recorder, notes, summaries, terminal pictures | never asked: `BrowserProbes` finds no programs (like `NothingHere`), and the browser platform hides those actions (§3) |

New requests, which the terminal shell ignores (they are never made there): `Navigate(url)`
for the OAuth redirect, `Reload` after logout, `PickFiles { images_only, multiple }` and
`Download { name, mime, bytes }` (§4).

**Notifications while the app is open** (PLAN: "Until then: notifications while the app is
open"). The setting's `auto` and `desktop` mean the browser's notifications, `terminal` is
not offered, `off` stays. Permission is asked from a tap ("Allow notifications" in the
settings), never at start. They are shown with `ServiceWorkerRegistration.showNotification`,
since Android's Chrome refuses `new Notification` in a page, with the title and text the
terminal shows (the preview setting holds). A click focuses the app and opens the room (the
service worker's `notificationclick`, a message to the page, then the path a startup target
takes). iOS shows them only for the home-screen app and suspends a page soon after it goes
to the background, so in practice they come on desktops and Android.

**`Storage` in `localStorage`.** The trait is synchronous, as `localStorage` is. Keys:
`mr.config`, `mr.theme.<name>`, `mr.notes`, `mr.saved`; `set_aside` writes
`mr.aside.<key>.<label>`; `list(Themes)` lists `mr.theme.*`; `describe` says "the browser's
storage". A full storage comes back as a write error, which the engine shows already. One
profile per browser profile: `--profile` has no counterpart in 1.2. The `mr.` prefix is not
the test build's `mrw.`, so the two never read each other's keys on the same origin.
`BrowserStorage` is generic over a small key-value trait; natively it runs over a `HashMap`
with the cases `storage.rs` tests for files.

**Stores, session and login** live in the engine, in the browser part of `matrix/auth.rs`,
which grows into its own files; web-sys becomes a wasm-only dependency of the engine with a
short feature list. From the test build:
- Stores: `indexeddb_store(prefix, Some(passphrase))`, the prefix `mr-<random>` per login,
  the passphrase random and kept in `localStorage` (`mr.passphrase`). No unlock prompt
  (decided); against script on the same origin it guards nothing (the address rule, §5).
- The session record `mr.session`: a format version, homeserver, store prefix, kind
  (password, or OAuth with issuer and client id), user, device and tokens. Refreshed tokens
  are saved at once (`TokensRefreshed` from `subscribe_to_session_changes`); else the next
  start would offer a refresh token that was already used.
- At start, before any client opens a database: delete our databases that do not belong to
  the saved session (`delete_unused_databases`, test build `web.rs:159`; after a logout the
  SDK keeps its connections open, so deleting has to wait for the next page). Then restore,
  or the login screen.
- Password login: the login form, as in the terminal.
- OAuth by redirect, from "Log in in the browser" (`LoginBrowser`): the worker discovers the
  server's OAuth data and registers as a web client (client ids kept per issuer in
  `mr.oauth.clients`, so a second login does not register again); it makes the PKCE
  verifier (S256), a state and a device id, keeps them in `sessionStorage`
  (`mr.oauth.pending`), and asks `App` to `Navigate`. Back on the page, the shell gives the
  answer's address to the worker and cleans the address bar (`history.replaceState`). The
  worker checks the state, makes the token request itself, asks `whoami`, checks the device,
  calls `restore_session` with an `OAuthSession` and saves the record. The stable scope
  names, as the SDK now uses. https for the account service's endpoints, as the test build
  insists (`require_https`, `oauth.rs:57`).
- Logout: `client.logout()`, remove the record and the passphrase (the stores are unreadable
  at once), then `Reload`; the next start deletes the stores.
- The test build's leftovers on the same origin (`mrw.*` keys, `mrw-…` databases, its
  device): at the first start the app logs that device out with its saved token (best
  effort) and deletes the rest.
- Secrets as in the test build: the password is overwritten after the request, the recovery
  key after use.

**The version in the top bar.** A thin HTML bar of fixed height above the grid:
"matrix-rat 1.2.0" (`CARGO_PKG_VERSION`). A preview build adds its commit ("1.2.0 · preview
1a2b3c4"), from the build meta that the post-build step writes. The service worker's "Update
available, reload?" appears in the same bar, with a Reload button. It is HTML, so the
engine's layout is untouched; phase 3 hides the bar while the keyboard is open.

**ratzilla:** the git revision `2f6f7ef` (the test build's, tried on the phone) until a
crates.io release has #189 and #191; then that release, and `allow-git` and
`outputHashes` go. `DomBackend`; `WebGl2Backend` (one canvas, cheaper redraws, no text in
the DOM) only if a phone is too slow. Its gaps are closed on our side: keys, paste, touch,
wheel and input methods come from our listeners and the text field, and #192 cannot touch
listeners we do not attach to its grid.

**`innerHTML`.** ratzilla writes each cell with `innerHTML` (`dom.rs:354`). A cell holds one
grapheme (the engine sets a cell's symbol directly in one place, `ui/timeline.rs:1928`, to a
space), and one grapheme cannot form a tag; the CSP refuses inline scripts and handlers
anyway. A test sends markup through a message and checks that no cell holds `<` followed by
a letter. Our own code writes text with `textContent` only.

### 3. The phone-friendly items in 1.2

**The key bar.** An HTML row above the text field: Esc, Tab, Ctrl, Alt, ←, ↑, ↓, →, and ☰
for the palette. Shown when the pointer is coarse (`matchMedia`); a setting can force it.
Fixed height. The buttons act on `pointerdown` with `preventDefault`, so the text field
keeps its focus and the keyboard stays as it is. Ctrl and Alt latch for the next key (drawn
pressed); a second tap locks, a third lets go. The next key, a letter typed on the phone
keyboard (caught in the field's `beforeinput` and not inserted) or another key of the bar,
goes to the engine with the modifier. ☰ sends `ShellCommand::Palette`, not Ctrl-P, since the
palette can be bound to another key.

**The inventory: every action without Esc, Ctrl or Alt.** From `keymap.rs`'s `DEFAULT`
(`keymap.rs:280-874`) and the popups. Of the actions whose default keys all need one of the
three, the command palette lists all but five (`palette.rs:1233-1255` leaves out movement and
the palette itself):

| Action (default keys) | Without Esc, Ctrl or Alt |
|---|---|
| OpenPalette (Ctrl-P) | the status bar's palette button where it fits (`status.rs:323-335`); in the browser the key bar's ☰, always |
| Back (Esc) | depends on the place, below |
| FocusDir (Alt-arrows) | a tap on the pane; Tab and Shift-Tab |
| RoomPrev, RoomNext (Ctrl-↑/↓) | a tap on the room, in the list or the rooms bar |
| Newline (Shift-Enter, Alt-Enter) | **gap**: no menu has it, and phone keyboards have no Shift-Enter. New: "Line break" in the composer menu (`menu.rs:860-892`) |

The rest are in the palette, most also as taps: Focus 1-3 (Alt-1/2/3), FocusRoomFilter
(Alt-R, Ctrl-K; also the filter line and the screen without a chat, `nochat.rs:31`),
OpenEmoji and Attach (the composer's symbols and its menu), RoomActive (Alt-N), Search
(Ctrl-F), SearchEverywhere (Ctrl-G), JumpToUnread (Alt-U), SpaceNext (Alt-S; the space line,
`sidebar.rs:517-520`), FilterUnread and FilterPeople (Alt-O, Alt-D; the chips,
`sidebar.rs:448`), ToggleSidebar (Ctrl-B; the rooms bar), NewRoom (Ctrl-N). Ctrl-C clears the
draft (`app.rs:4622-4624`): "Clear draft" in the composer menu (`menu.rs:889`). The line
editing chords (Ctrl-W/K/U/A/E, word moves) edit text and are no actions: Home, End and
Backspace do the basics, and on phones the native field edits.

Not offered in the browser (the browser platform hides them from the palette, the help and
the menus): Quit (Ctrl-Q), Suspend (Ctrl-Z), ComposeInEditor (Alt-V), PastePicture (Alt-I;
a pasted or dropped picture is attached instead, §4), RecordVoice (Alt-M) and PlayVoiceNote
(Alt-L), with voice in phase 4, and what needs local programs (transcribe, translate,
summaries).

Esc, by place (101 strings outside the tests, in 20 files under `src/ui`, name it):
- Popups with a backdrop: a tap outside does what Esc does (`app.rs:4873-4927`): emoji,
  settings, keys, ignored users, report, pinned, reason, polls, stickers, details, threads,
  doctor, user info and own profile when not busy, collecting, sessions and keys (one step
  back), keywords, saved, find in room, search everywhere, the room-info pickers, the
  palette, the help and the picture viewer.
- Without the backdrop, with buttons: recovery ("Later"), verification, the context menu (a
  tap outside closes it).
- **Gap:** the login popup while busy offers only "Esc cancel" (`ui/modal.rs:469`). New: a
  Cancel tap target.
- The composer: a reply or an edit has the Cancel button (`Button::CancelCompose`) and the
  palette; back to the messages is a tap on them.
- The narrow layout: the rooms bar's back target (`CloseChat`, 4 tap targets) and CloseChat
  in the palette. A thread: the `CloseThread` target. A selected message: the jump-to-newest
  button.

Two tests keep it so, for the terminal and the browser alike. Every action in `keymap`'s
`ACTIONS` has a way without the three: a plain default key, the palette, or an entry in a
short list that names its tap target or says "not offered in the browser". And for every
`Modal` variant a backdrop tap does what Esc does, or the popup draws a button for it.

**The Send button** sits beside the text field, as in the test build. Its label and action
come from the text target in focus (Send, Log in, Next, Search, …): it sends
`ShellCommand::Submit` (the Send action in the composer, Enter elsewhere). `pointerdown` with
`preventDefault` leaves the keyboard as it is: open stays open, closed stays closed, as the
second phone test wants. Enter keeps sending.

**The grid follows the visual viewport**, as in the test build (`web.rs:364`): when the
visual viewport changes, the page's height and top follow it (CSS variables on a fixed
`body`), then a window `resize` lets ratzilla measure again, only when the rows or columns
change.

**The scroll position is fitted again on every height change** (engine). Today a `Resize`
only forgets the pictures (`app.rs:4544-4548`), and the draw keeps `TimelineState.scroll`
(rows up from the newest, `app.rs:154`) whatever the height. New: when the message view's
height differs from the last draw's (`page`), the draw clamps `scroll` to the new range and
keeps the selected message in view (as `reveal_selected` does), or the newest at the bottom
when it follows them. A snapshot test at two heights. The terminal gets the same fix.

**No overscroll, swipe = scroll:** §2 (the page's CSS, touch made into scroll events).

**The composer as a native text field: in 1.2, not 1.3.** The user's measure is the test
build, and on a phone the test build is used only through its field: ratzilla takes no
typing from input methods, dictation or paste, and an iPhone opens its keyboard only for a
focused field. Without the field, 1.2 would be less usable on a phone than the test build.
Phase 3 then shapes the screen around it (only the field and the last messages while the
keyboard is open).
- One field under the grid with the Send button: a `<textarea>` of one fixed line that
  scrolls inside, and an `<input type=password>` swapped in for secrets. Used when the
  pointer is coarse. On a desktop the grid takes the keys as in the terminal; a browser-only
  setting `text_field = "auto" | "always" | "never"` turns the field on there for input
  methods.
- It mirrors one text target: the one in focus (the composer, or any of the 27
  `InputTarget`s in `ui/hit.rs`: login fields, filters, searches, setting fields, forms), or
  the composer when a room is open and no other target has focus.
- The engine's side: `App::text_focus() -> Option<TextFocus>` with the kind (composer, line,
  secret), a label, the text, the cursor (a byte offset), the submit label and the Enter
  hint; `InputEvent::Edit { text, cursor }`, which replaces that target's text and runs what
  typing runs (completion, the typing notice, filters, the draft note), through the
  dispatcher `on_paste` already uses (`app.rs:4757`); `ShellCommand::{Submit, FocusText,
  Palette}`.
- Field to engine: each `input` event becomes an `Edit` with the text and the caret (UTF-16
  units to a byte offset on a grapheme boundary: a pure, tested function); a
  `selectionchange` sends the same text with the new caret. Keys with a meaning beyond
  editing go to the engine as keys: Enter unless composing, Esc, Tab, ↑, ↓, PageUp,
  PageDown, and Ctrl or Alt chords except the platform's editing ones (copy, cut, paste,
  select all, undo, word moves). The rest edits natively.
- Engine to field: after each event, if `text_focus()` differs from what the field shows and
  the field is not composing, the shell writes the value and the caret. It never writes back
  its own `Edit`: iOS autocorrect breaks when the value changes under it. When a target gets
  the focus by a tap in the grid, `field.focus()` runs in that same gesture, so the keyboard
  opens; a tap on the field sends `FocusText`.
- The composer stays drawn in the grid (mentions, formatting, several lines). On a phone a
  line break comes from the composer menu (above); Return sends (`enterkeyhint="send"`).

### 4. Files in the browser

| Worker command | In 1.2, in the browser |
|---|---|
| `OutgoingFile { path }` (`matrix/upload.rs:85`), attaching | A `files::Source` with `Path` or `Bytes { name, mime, data }`. Attach asks the shell for `PickFiles` (a hidden file input, clicked inside the gesture); the shell reads the chosen files and gives them to `App` (`on_files`), which shows its chips as now. Pasted and dropped files go the same way. Above `files::LARGE_FILE` (100 MB, `files.rs:73`) the browser refuses with a note, since the whole file sits in memory; natively the question stays. |
| `SaveFile { dir }` (`matrix/mod.rs:308`), answered by `FileSaved { result: PathBuf }` (`:984`) | `SaveTo::{Dir, Download}` and `Saved::{Path, Bytes}`. `App` turns `Bytes` into `OsRequest::Download`; the shell makes a `Blob`, an object URL and a click on an `<a download>`, then revokes the URL. `open: true` downloads too: opening needs a gesture, and the finished download has none. |
| `SetOwnAvatar { path }` (`mod.rs:470`), `SetRoomAvatar { path }` (`matrix/manage.rs:187`) | A `Source`. In the browser the avatar fields (`OwnProfileAvatar`, `RoomSettingAvatar`) open the picker for pictures instead of taking a path. |
| The archive (`matrix/collect.rs:1182`, a new file in a folder) | Written into memory, then downloaded; bounded by `ARCHIVE_EVENTS` (5 000, `collect.rs:53`). |
| `FetchAudio`, `FetchSpeech` (`mod.rs:317`, `:329`) | Wait for phase 4 (voice). Audio and voice messages offer Save (a download); Play says "Playing sounds comes in a later version". |
| Key export and import (`matrix/devices.rs:165-172`) | Not available: the SDK has them only natively. The two rows stay visible, greyed: "Not available in the browser: use the terminal app or another client". Keys come to the browser through the key backup (the recovery key). |

`Source`, `SaveTo` and `Saved` exist on every target and are tested natively, including
server tests that send from bytes and save into bytes against the dev homeserver.

**Pictures:** half-block pictures (PLAN: "half-block pictures first") from the server's
thumbnails, decoded with `image` (already a shared dependency), as the last feature step.
Decided by the user (2026-11-28): in 1.2 if they are fast enough on the phone, else 1.3;
the release does not wait for them (there are no threads in the browser, so decoding can
stall a phone).

### 5. Shipping

- **The Pages workflow** (`.github/workflows/pages.yml`): on a published release, and by
  hand (then it only builds and keeps the files with the run, like `release-binaries.yml`).
  - Build job, with no token that can write: the tag's checkout; toolchain 1.99.0 with the
    wasm32 target; trunk, wasm-bindgen-cli (`0.2.130`, the lock's, pinned with `=` in
    `web/Cargo.toml`) and binaryen (`wasm-opt` `version_133`) from release archives whose
    sha256 the workflow names, so trunk downloads nothing itself; `trunk build --release
    --cargo-profile web` in `web/`, with `--remap-path-prefix` so no build paths end up in
    the wasm; the post-build step (the test build's: the loader in its own file with SRI,
    the manifest, the build meta with the version); `SHA256SUMS` of every served file; the
    checks of `publish-pages.sh` (the CSP is there, no inline script, nothing unlisted).
  - Publish job, which builds nothing: an orphan commit of the files, `.nojekyll` and
    `SHA256SUMS`, pushed to `gh-pages` with `--force-with-lease`; and `SHA256SUMS` attached
    to the release as `matrix-rat-web-<version>.sha256`, so the sums are also kept apart
    from the site they describe.
  - Actions pinned to commits, as now. Considered: Pages from Actions (`deploy-pages`, no
    branch, no force push). Not now: it would take two repository settings, and the
    previews below need the branch.
- **The address** (decided by the user, 2026-11-28): the current GitHub Pages address, the
  account's `github.io` with the path `/matrix-rat/`, stays. Every Pages site of an account
  shares that one origin, and script on any of them could read the tokens, the store
  passphrase and the stores. So the rule, written here and in the README: **no other Pages
  site on this account.** matrix-rat is the only one today (checked 2026-11-28). A domain
  of its own can come later (still GitHub Pages from this repository).
- **Previews before 1.2.0** (decided by the user, 2026-11-28), for the phone tests: built
  on hpfury with `web/publish-preview.sh` (the test build's `publish-pages.sh`), pushed to
  `gh-pages` by hand to the same address, each with the user's OK, after steps 11, 15 and
  20. The first preview replaces the
  test build at the same address; the test build's source stays on the branch `web-spike`.
  Home-screen icons made from the test build open the new app (same address, same scope);
  its storage goes at the first start (§2).
- **Fonts** (the user's choice, 2026-11-28): DejaVu Sans Mono, regular and bold, as woff2
  in `web/assets/fonts/` with its licence (permissive, Bitstream Vera's terms), noted in
  `NOTICE`. It has the box drawing,
  blocks, arrows and symbols the UI draws; emoji and CJK come from the system's fonts.
- **Icons** are rendered once from `assets/icon.svg` and `assets/avatar.svg` and committed
  in `web/assets/`, so CI needs no rsvg.
- **No analytics**, and nothing from another origin: the page loads only its own files.
- **The content security policy**, in a meta tag as in the test build, plus the worker:
  `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; connect-src
  'self' https:; img-src 'self' data: blob:; style-src 'self'; style-src-attr
  'unsafe-inline'; font-src 'self'; manifest-src 'self'; base-uri 'self'; form-action
  'none'; object-src 'none'`. `connect-src` stays `https:`, since any homeserver can be
  chosen. A meta tag cannot set `frame-ancestors`, so the page refuses to run in a frame.
  `style-src-attr`: ratzilla colours each cell with a style attribute.
- **The service worker** (`web/sw.js`, written by hand, about 100 lines; the post-build step
  writes the version and the list of hashed files into it): it caches the app's files under
  a cache named for the build and answers only those same-origin requests, from the cache;
  it never touches homeserver traffic and never activates itself early. Registered with
  `updateViaCache: 'none'`. When a new one is waiting, the top bar shows "Update available,
  reload?"; Reload sends it a message, it activates, and `controllerchange` reloads the
  page. While something is still being sent (`sends_out()`), Reload waits for it. Old caches
  go when the new worker activates. Offline, the app starts and shows the stored rooms;
  Matrix needs the network.
- **Installing:** on an iPhone or iPad, Safari's Share, then Add to Home Screen; on Android,
  Chrome's Install app; on a desktop, Chrome's or Edge's Install; Firefox runs it in a tab.
  The README gets a section "In the browser".

### 6. Testing

- **Natively, in `cargo test --workspace`:** the web crate's pure functions (keys, wheel,
  touch gestures, the cell under a point, the UTF-16 caret and byte offsets, the key bar's
  latches, rows and columns from the viewport, `BrowserStorage` over the `HashMap` with
  `storage.rs`'s cases); the engine's new paths (what the browser platform hides and how it
  words things, the two inventory tests, `Edit` and `text_focus` on every text target, the
  height refit, `Source::Bytes` and `SaveTo::Download`, the session record's round trip, the
  OAuth pieces without a browser: PKCE S256 against RFC 7636's appendix B example, the state
  check, reading the answer including `error=access_denied`); the `innerHTML` test.
- **Server tests** stay native, against the dev homeserver (`cargo test -- --ignored`), and
  gain sending from bytes, saving into bytes and the archive in memory. IndexedDB and the
  OAuth redirect cannot run natively, and the dev homeserver has no OAuth.
- **Headless:** the test build's `check/drive.mjs` (Chromium over CDP) moves to `web/check/`
  and drives the real app under `trunk serve`, whose proxy reaches the dev homeserver:
  password login, the room list, opening a room, sending and receiving, scrolling, a
  resize, the key bar, the text field, a file picked and one saved, logout and the stores
  deleted. Run by hand on hpfury before the review of each web step and before the release.
  Not in CI for 1.2: it needs a homeserver and a browser on the runner, CI runs only at a
  release (nothing is pushed before), and browser timing makes such tests flaky. To be
  looked at again after 1.2.
- **By hand, on a preview, before the release:**
  - iPhone, in Safari and as the home-screen app (each logs in on its own): OAuth login to
    matrix.org; still logged in after closing; the recovery key; a tap on the composer opens
    the keyboard and the grid follows; Send with the keyboard open and closed; turning and
    zooming; the scroll position after the keyboard and after turning; the page never
    moves, a swipe scrolls; a long press opens the menu; the key bar's Esc, Ctrl, Alt and ☰;
    Line break; attaching from Photos and Files; saving a file; the update prompt; an
    offline start; the version in the top bar.
  - Android, Chrome: the same, plus Install app and notifications.
  - Desktop Firefox and Chrome: Ctrl-F, Ctrl-P, Ctrl-K, Ctrl-G and Alt-arrows stay in the
    app; Ctrl-W asks only while sending; paste; the field set to "always" with an input
    method; resizing the window; notifications and their click; downloads.
  - A homeserver other than matrix.org with a password login; a network with restrictions
    (the phase 0 Firefox case).

### 7. The steps

Each step merges on its own: the terminal app unchanged except for the fixes it gains,
`scripts/check.sh` green, reviewed by the agent that did not write it (matrix-agy reviews a
Claude helper's work, Claude reviews matrix-agy's). **agy**: small and bounded, for
matrix-agy to code. **Claude**: stays with a Claude helper.

*A. The workspace*
1. **Prep:** the literal name in `watch.rs:199`, the logging test. **agy**
2. **The move** (§1: the move commit, then the follow-up commits): the workspace, `engine/`,
   the pins in `[workspace.dependencies]`, `default.nix`, `release-binaries.yml`,
   `scripts/check.sh`, `checks.yml`, `AGENTS.md`, `PLAN.md` §3. **Claude**
3. **The browser's graph in cargo deny and clippy:** `deny.toml`'s targets and the
   `derivative` entry, the wasm clippy line. **agy**

*B. The engine, ready for the browser (all natively testable)*
4. **The browser platform:** hides what the browser cannot do (§3's list) and words the rest
   for it (`NothingHere`'s terminal wording; the settings that do not apply there: download
   folder, audio player, notification icon, secret store, picture protocol; key export and
   import greyed with the reason). Natively it is always the terminal. **agy**
5. **The inventory's gaps:** "Line break" in the composer menu, Cancel on the busy login,
   the two tests. **agy**
6. **The height refit** of the message view, with its snapshot test. **agy**
7. **The text field's surface:** `text_focus`, `InputEvent::Edit`, `ShellCommand`, on every
   text target. **Claude**
8. **Sending from bytes:** `Source` in `OutgoingFile` and the two avatars, `PickFiles`,
   `on_files`, the browser's size limit, a server test. **Claude**
9. **Saving into bytes:** `SaveTo`, `Saved`, `Download`, the archive in memory, a server
   test. **agy**

*C. The web shell*
10. **The skeleton and the loop:** the `web/` crate, `index.html`, the style, `Trunk.toml`,
    `web/shell.nix` (trunk, wasm-bindgen-cli 0.2.130, binaryen), the font, `BrowserStorage`,
    `BrowserProbes`, the loop and the drawing, the colour scheme, the title, the panic
    overlay, the frame check, the top bar with the version. It runs the demo (`?demo`) with
    a desktop's keyboard and mouse. **Claude**
11. **The session:** stores, restore, password login, OAuth by redirect, refreshed tokens
    saved, logout and reload, the stores deleted at start (the engine's browser part, and
    the shell's side: the answer's address, `Navigate`, `Reload`). **Claude**
12. **The headless check** in `web/check/`, so the following steps are reviewed with it.
    **agy**
13. **Keys, mouse, touch:** the whole key translation, wheel, tap, long press and swipe, no
    overscroll, paste. **agy**
14. **The visual viewport and the key bar.** **agy**
15. **The native text field and the Send button.** **Claude**
16. **Files in the shell:** the picker, reading the files, downloads, paste and drop. **agy**
17. **The service worker and the update prompt.** **Claude**
18. **Copy, links, notifications while open.** **agy**
19. **The test build's leftovers.** **agy**
20. **Half-block pictures** (in 1.2 if fast enough on the phone, else 1.3; the release does
    not wait for them: the user, 2026-11-28). **agy**

*D. Shipping*
21. **The Pages workflow:** the post-build step, the icons, `SHA256SUMS`,
    `web/publish-preview.sh`, the README's "In the browser". **Claude** (it writes to
    `gh-pages`)
22. **Previews, the checklist, the release:** previews at the user's word after steps 11, 15
    and 20 (decided, §5), so the phone is heard early; 1.2.0 in `[workspace.package]`; then
    the release as usual (GitHub, the NUR, the user's update). **Claude**

13 steps are agy's (1, 3, 4, 5, 6, 9, 12, 13, 14, 16, 18, 19, 20), 9 a Claude helper's (2, 7,
8, 10, 11, 15, 17, 21, 22), among them the three that must stay with Claude: the move,
the shell's loop, login.

### 8. Risks

- **Download size.** The test build's wasm was 9.6 MB with a small app; the engine adds
  ratatui's widgets, comrak, syntect's syntaxes, nucleo, emojis and image. My guess is
  15-25 MB; step 10 measures it. In this order if it is too big: `[profile.web]`, `wasm-opt
  -Oz`, Pages' compression, fewer syntect syntaxes in the browser, a limit in the workflow.
  The service worker loads it once per version.
- **One thread.** The SDK's decryption and the first sync run where the drawing runs; a large
  account can stall the screen. Step 11 measures it on the phone; 1.2 does no more than draw
  at most once per frame.
- **A panic stops everything** (§2): the overlay and a reload; drafts are kept.
- **IndexedDB only moves forward.** A newer SDK migrates the stores, and an older build
  cannot open them again. So the site is never rolled back to an older matrix-sdk; fixes
  go forward, as with tags. After 1.2.0, previews for 1.3 share the origin with the
  release: they get a prefix of their own (`mr-next.`) or are not published there.
- **Safari's 7 days.** Safari deletes what a site's script stored after 7 days without a
  visit (home-screen apps are exempt); in a Safari tab that is a logout. The README
  recommends the home-screen app; the app asks for persistent storage
  (`navigator.storage.persist()`, test build `web.rs:221`) where browsers honour it.
- **ratzilla by git revision** until a release has #189 and #191 (§2).

## Not in phase 2

- Phase 3 (1.3.0): the phone version, with only the field and the last messages while the
  keyboard is open; the 1.3.0 items from matrix-sdk 0.20.
- Phase 4: real pictures, voice (playing and recording), push (notifications while closed),
  the app stores.
- Room key export and import in the browser (the SDK has them only natively); the search
  index (search everywhere keeps its note); profiles; `$EDITOR`, translate, summaries,
  transcribing; `serve` and `mcp`.
- Moving the terminal-only code out of the engine (§1).
- A Nix derivation of the web app; the headless check in CI; `WebGl2Backend`; Pages from
  Actions.

## Open questions

None open. The four of the first draft were answered by the user on 2026-11-28, each as
proposed: the address stays, with the rule of no other Pages site on the account (§5);
previews by hand at the same address, each at the user's word, after steps 11, 15 and 20
(§5); the font is DejaVu Sans Mono (§5); half-block pictures in 1.2 if fast enough on the
phone, and the release does not wait for them (§4).
