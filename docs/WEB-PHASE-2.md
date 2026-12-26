# Web app, phase 2: the real app in the browser and on phones

Part of 1.2.0 ([`history/1.2-plan.md`](history/1.2-plan.md), §6.1 of [`PLAN.md`](PLAN.md) until the release, where the user's decisions stand; this document does
not reopen them). Written 2026-11-28 from the code at `c54ba1c` (1.1.0), the phase 0 test
build (branch `web-spike`, crate `web-spike/`, tested build `acec2e6`) and ratzilla at
`2f6f7ef`. Looked up for it: ratzilla's versions on crates.io, the commits on its `main`, its
issue #192 and PR #194. Revised the same day after matrix-agy's review
(verdict CHANGES: 2 blockers, 4 high, 5 medium and 2 low findings, each checked against the
code and all taken in; where the review offered a choice, the text says which and why; see
"The review and what changed") and with the user's answers to the four open questions of
the first draft.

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

- `[workspace] members = [".", "engine", "web"]` in the end; `"web"` joins in step 10, when
  `web/` exists (cargo refuses a member that is missing). `default-members = [".",
  "engine"]`, `resolver = "3"`. At the root, `cargo build` builds the app and its engine and
  never the web crate; `cargo run` runs `matrix-rat`; `cargo test` runs the engine's tests as
  today (the unit tests, and the server tests with `-- --ignored`). All three crates
  `publish = false`. The build plumbing changes in steps 2, 3 and 10 (the table below).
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
- **The plumbing, step by step.** Each of the three steps leaves `scripts/check.sh` green
  with only what exists at that step:

  | | Step 2 (the move) | Step 3 | Step 10 (the web crate) |
  |---|---|---|---|
  | `Cargo.toml` | members `"."`, `"engine"` | | member `"web"` |
  | `default.nix` | the version from `workspace.package`; fileset `./engine` | | fileset `./web`; `cargoLock.outputHashes` for ratzilla |
  | `scripts/check.sh` | `fmt --all`, `clippy --workspace`, `test --workspace`; the wasm line `RUSTFLAGS="-D warnings" cargo check -p matrix-rat-engine --lib --target wasm32-unknown-unknown` | the wasm line becomes clippy (below), engine only | `-p matrix-rat-web` on the wasm line |
  | `checks.yml`, job `browser` | the same wasm line | the same clippy line; `components: clippy` for the toolchain action, which installs the minimal profile | `-p matrix-rat-web` |
  | `deny.toml` | | target `wasm32-unknown-unknown`; RUSTSEC-2024-0388 | `allow-git` for ratzilla; the web crates' licences |
  | `release-binaries.yml` | the version through `cargo metadata` | | |
  | `.claude/fury-check.sh` | touches and brings back `engine/` and `web/` too (below) | | |

- **`default.nix`:** `version = (lib.importTOML ./Cargo.toml).workspace.package.version;`.
  The fileset gains `./engine` in step 2 and `./web` in step 10 (cargo reads every member's
  manifest even when it builds only the default members, and `lib.fileset` refuses a path
  that does not exist yet). `cargoLock.outputHashes` gets the hash of ratzilla's git
  revision in step 10. `postInstall` is unchanged (`contrib/` and `assets/` stay).
- **NUR:** version, source hash and `cargoHash`, as at every release; nothing else.
  `fetchCargoVendor` vendors the git dependency itself, `buildRustPackage` builds the default
  members, and the binary, the desktop file and the icons are where they were.
- **`release-binaries.yml`:** `grep -m1 '^version' Cargo.toml` (`:52`, `:61`) would find
  `version.workspace = true` or the workspace's line, depending on their order. It becomes
  `cargo metadata --no-deps --format-version 1` and `jq` for the package `matrix-rat`.
  `cargo build --release --locked` and `target/release/matrix-rat` stay.
- **`.claude/fury-check.sh`** (not in git; the lead session's script, changed in step 2 by
  it or with its OK). The build folders on the build host are shared between checkouts, so it makes
  the sources newer before building: `find src Cargo.toml build.rs -type f -exec touch {} +`
  (`fury-check.sh:78`); and it brings changed snapshots back from `src/` only (`:87-88`).
  After the move both would miss the engine: a checkout with older engine files could run
  another checkout's build of the engine without a word, and new `.snap.new` files would
  stay on the build host. Step 2 makes it touch `src`, `engine` and `web` (those present) and
  `Cargo.toml`, bring snapshots back from `src/`, `engine/src/` and `web/src/`, and leave
  `/web/dist` out of the copy, so step 10 needs nothing more there.
- **`scripts/check.sh`**, as it stands after step 10:
  ```bash
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings
  cargo test --workspace
  cargo build
  ```
  From step 3 the wasm line is clippy instead of `RUSTFLAGS="-D warnings" cargo check …`:
  clippy checks too, and `-D warnings` after `--` leaves `RUSTFLAGS` alone, so the
  dependencies are not rebuilt. `--workspace` adds the web crate's native tests.
- **`checks.yml`:** the `browser` job runs the same wasm line as `scripts/check.sh` at each
  step (toolchain 1.99.0 with the wasm32 target, and clippy from step 3). The trunk build
  runs in the Pages workflow (§5), not on every push.
- **cargo deny**, in step 3: `wasm32-unknown-unknown` joins the targets (`deny.toml:7`), so
  the browser's graph is checked like the rest. RUSTSEC-2024-0388 is ignored, with this
  reason: `derivative` is unmaintained, with no known flaw; it is a proc-macro, so none of
  it runs in the browser, only in the build; it comes only through matrix-sdk-indexeddb →
  matrix_indexed_db_futures → wasm_evt_listener (`Cargo.lock`), which is not ours to
  replace. Leaving the browser's graph unchecked to avoid the entry would hide every later
  advisory there. In step 10, with ratzilla in the graph: `allow-git =
  ["https://github.com/ratatui/ratzilla"]` while the git pin lasts (earlier, cargo deny would
  warn about an unused entry), and the new crates' licences (web-sys, js-sys, wasm-bindgen,
  ratzilla, beamterm-renderer: MIT or Apache-2.0). Anything else cargo deny finds is decided
  in the step that brings it, each with a reason.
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
   the scheme from `prefers-color-scheme`; a `change` listener on that media query calls
   `on_color_scheme`, so the theme pairing follows the system while the app runs.
   `set_keyboard_enhanced(true)`: the browser reports Shift-Enter and every modifier. Start
   the worker with `matrix::spawn_with`, its `WorkerOptions` saying "browser" and carrying
   the OAuth answer, if any (below). `?demo` in the address starts the demo instead
   (`add_demo_space`, as `matrix-rat --demo`).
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
- Size, before each draw: `terminal.size()`, which already reports a measurement ratzilla
  has not built yet (`dom.rs:435-438`). If it changed, `on_event(Resize(cols, rows))` comes
  first and the draw follows in the same frame, so nothing (the height refit, the pictures of
  step 20) is drawn once at the old size.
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
  what the engine binds to an action the browser does not hide (§3), so Ctrl-F, Ctrl-P,
  Ctrl-K and Alt-arrows stay in the app (checked by hand, §6), and Ctrl-G (search
  everywhere, hidden) stays the browser's. Chrome keeps Ctrl-N, Ctrl-T and Ctrl-W; §3 gives
  their actions other ways.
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
for the OAuth redirect, `Reload` after logout, `RequestNotificationPermission` for browser
notifications (§3), `PickFiles { images_only, multiple }` and
`Download { name, mime, bytes }` (§4).

**Notifications while the app is open** (PLAN: "Until then: notifications while the app is
open"). Notifications need the page running (no Web Push in 1.2): a closed tab gets none,
and Android may pause a background tab for a while. The setting's `auto` and `desktop` mean
the browser's notifications, `terminal` is
not offered, `off` stays. Permission is asked from a tap ("Allow notifications" in the
settings), never at start. They are shown with `ServiceWorkerRegistration.showNotification`,
since Android's Chrome refuses `new Notification` in a page, with the title and text the
terminal shows (the preview setting holds). A click probes open top-level windows to find
the one running the live session (opening the app if none owns it), focuses it, posts the
target back to the page, and routes through `MatrixEvent::NoticeClicked` (an unknown room
is never previewed or joined, unlike the startup-target path). iOS shows them only for the
home-screen app and stops background tabs quickly, so in practice they come on desktops and
Android.

**`Storage` in `localStorage`.** The trait is synchronous, as `localStorage` is. Keys:
`mr.config`, `mr.theme.<name>`, `mr.notes`, `mr.saved`, `mr.recent_emoji`; `set_aside` writes
`mr.aside.<key>.<label>`; `list(Themes)` lists `mr.theme.*`; `describe` says "the browser's
storage". A full storage comes back as a write error, which the engine shows already. One
profile per browser profile: `--profile` has no counterpart in 1.2. The `mr.` prefix is not
the test build's `mrw.`, so the two never read each other's keys on the same origin.
`BrowserStorage` is generic over a small key-value trait; natively it runs over a `HashMap`
with the cases `storage.rs` tests for files.

**Stores, session and login** live in the engine, in the browser part of `matrix/auth.rs`
(`:107-…`), which grows into its own files with the calls the native session has (`restore`,
`mark_soft_logout`, `forget`, `clear`, `save_tokens`, `login_password`, `reauth_password`,
`login_browser`, `reauth_browser`); web-sys becomes a wasm-only dependency of the engine with
a short feature list. From the test build, with what the review added:
- Stores: `indexeddb_store(prefix, Some(passphrase))`, the prefix `mr-<random>` per login,
  the passphrase random and kept in `localStorage` (`mr.passphrase`). No unlock prompt
  (decided); against script on the same origin it guards nothing (the address rule, §5).
- The session record `mr.session`: a format version, homeserver, store prefix, kind
  (password, or OAuth with issuer and client id), user, device, tokens, and the soft-logout
  mark. Refreshed tokens are saved at once (`TokensRefreshed` from
  `subscribe_to_session_changes`); else the next start would offer a refresh token that was
  already used.
- The notification tag key `mr.notice_key` (random 32-byte hex key per session for HMAC
  notification tags, removed on logout) and the last typed homeserver `mr.homeserver`
  (trimmed, control characters removed, ≤ 256 chars; only the homeserver address, never
  user, device, or tokens; kept across logout so the login screen prefills what was typed
  instead of `matrix.org`).
- At start, before any client opens a database: delete our databases that do not belong to
  the saved session (`delete_unused_databases`, test build `web.rs:159`; after a logout the
  SDK keeps its connections open, so deleting has to wait for the next page). Then restore,
  ask to log in again (soft logout, below), or show the login screen.
- One page: the session runs in one page per origin (two tabs or windows, or a tab and the
  home-screen app, would spend each other's refresh tokens and fork the device's keys). The
  page that runs it holds the Web Lock `mr.page` for its whole life; another page says
  "matrix-rat is open in another tab or window" and offers "Use here", which takes the lock
  (`steal`). The page it was taken from stops its worker, shows the stopped overlay with
  Reload and runs nothing more; the lock `mr.worker`, held while a worker runs, makes the
  page that took over wait for that worker to end (its last act saves the tokens) before
  it opens the stores. The demo takes no lock. Without Web Locks (an old browser, or plain
  http, not a secure context) the page runs as before and the bar asks for one tab only;
  a lock request that fails stops the page. A start that fails lets go of the locks once
  its worker has ended, and so does a panic.
  Reload on the page it was taken from takes the session back without the question: the
  loader's script leaves the time of the tap in `sessionStorage` (`mr.take_back`), and the
  start it leads to takes that out and steals `mr.page` as "Use here" does. It counts once,
  for 10 seconds, and only for a plain tap of the user's on such a page.
  Also: a start never opens stores that are gone (`{prefix}::matrix-sdk-crypto` missing
  from `indexedDB.databases()`): an empty crypto store would give an old device new keys.
- Password login: the login form, as in the terminal.
- OAuth by redirect, from "Log in with browser" (`LoginBrowser`; the terminal's wording):
  - Registration as the test build does it (`registration_kind`, its `oauth.rs:67-77`): on
    https as a web client, with the app's address as `client_uri`; on `http://localhost`,
    `127.0.0.1` or `[::1]` (trunk serve) as a native client with a loopback redirect, since
    account services refuse a web client with one; on plain http elsewhere OAuth is not
    offered and the login form says so.
  - Client ids are kept in `mr.oauth.clients` keyed by issuer, homeserver and redirect
    address, so the released app, a local `trunk serve` and a preview at another path never
    share one, and a homeserver that names another's account service cannot plant a client
    id under the other's entry. A client id the server no longer knows: the token
    endpoint's `invalid_client` drops the entry and the login starts again with a new
    registration, once. An account service shows an unknown client id on its own page and
    does not come back; so a page start that finds a pending login but no answer drops that
    client id too, and the login screen says the login did not come back. A page shown
    again from the back-forward cache (`pageshow`, persisted) loads anew: another page of
    the origin may have run meanwhile. Esc on a login under way gives up only that login,
    if `mr.oauth.pending` still holds its state, and keeps its client id.
  - The worker makes the PKCE verifier (S256), a state and the device id, keeps them in
    `sessionStorage` (`mr.oauth.pending`, with the homeserver as typed, for the login
    screen if the login does not finish; never in an address) and a copy in `localStorage`
    by the state (`mr.oauth.under_way`: Chrome's back-forward cache can give the page that
    comes back a stale `sessionStorage`, so the answer finds its login by its state; a copy
    waits half an hour at most, a login taken or given up stays there as a mark without
    its secrets for as long, and a logout marks them all), and asks `App` to
    `Navigate` (only while the login is under way: one given up with Esc does not leave the
    page). Back on the page, the shell gives the answer's address to the worker and cleans
    the address bar (`history.replaceState`; `<meta name="referrer" content="no-referrer">`
    for the moment before). The worker checks the state, then the answer's `iss` (RFC
    9207: if there is one it is the issuer; one is required where the metadata says
    `authorization_response_iss_parameter_supported`; matrix.org's account service did not
    say so on 2026-11-28), makes the token request itself, asks `whoami`, whose device the
    stores are made for (a `whoami` naming no device is refused), calls `restore_session`
    with an `OAuthSession` and saves the record and the passphrase together. The token
    request and `whoami` time out after 30 s; a login that cannot be kept is revoked with
    its refresh token, or its access token if it has no other (RFC 7009; a password login is
    logged out). Not so a login again that may be of the device in use: one that `whoami` did
    not confirm, or whose stores or passphrase could not be checked, or one of that very
    device beside a saved session of another version, a damaged one or another session's
    (`Relogin::ends`; only a device whose stores are gone is ended itself). The stable
    scope names, as the SDK now uses. https for the account service's endpoints
    (`require_https`, test build `oauth.rs:57`).
  - An answer with no pending login in this tab (started in Safari, answered in the
    home-screen app, or the other way round): the address is cleaned and the login screen
    says "No OAuth login was started here; try again here", as the test build does
    (`matrix.rs:205-211`). An answer with `error=` (refused, cancelled) is cleaned and named
    the same way.
- Soft logout (the server refuses the token with `soft_logout`): as natively
  (`MatrixEvent::NeedReauth` with its `ReauthTarget`: homeserver, user, device, kind, client
  id; `matrix/auth.rs:41-48`, `matrix/mod.rs:1605-1622`), the device, the client id and the
  store are kept. `mark_soft_logout` writes the mark into `mr.session`, so a reload still
  asks to log in again instead of starting fresh. `reauth_password` logs in with the same
  device id. `reauth_browser` runs the redirect above with the target's client id and the
  device scope of the target's device, and the pending login says it is a re-login of that
  store. After the answer, a `whoami` naming the same device keeps the store
  (`ReauthOutcome { kept_device: true }`); another device makes it a fresh login (new
  store, the old one deleted at the next start) with the native note ("Server issued a new
  device ID; started a fresh local store.", `matrix/mod.rs:1865-1867`). One rule for every
  login again (`record::relogin`): another account is refused, its tokens given back and
  nothing changed here; the same device without its stores, their passphrase
  or its record is refused and its tokens given back (new stores would give it new keys);
  after a login by the browser the record goes too, and the login screen says that the
  stores are gone; on the password form it says "log out, then log in". A saved session of
  another version, a damaged one or another session's is never written over (tokens given
  back, but not those of the device the login was for). The re-authenticate form has "Log
  out", on both platforms: Esc shows what it loses (the device's keys and the messages kept
  here; what cannot be decrypted elsewhere stays unreadable without a key backup) and never
  moves the focus; logging out is an act of its own, Tab to it and Enter (the footer then
  says "Enter log out") or a tap on it. The
  session goes here only; its device stays listed on the account (there is no token left
  to tell the server with).
- Logout: remove the record and the passphrase (the stores are unreadable at once; the
  client holds its token in memory), then `client.logout()`, then `Reload`; the next start
  deletes the stores. A logout the server did not hear of says so after the reload (a code
  in `sessionStorage`'s `mr.note`, never text).
- The test build's leftovers on the same origin, at the first start: its device is logged
  out with its saved token, best effort, and only after its homeserver address passes
  `require_https` (http only on loopback); then `mrw.session`, `mrw.passphrase`,
  `sessionStorage`'s `mrw.oauth` and every `mrw-…` database are deleted **whatever the
  logout did** (offline, an expired token).
- Secrets as in the test build: the password is overwritten after the request, the recovery
  key after use.
- Logs: the engine's rule holds in the browser's console too. The session record, the
  passphrase, tokens, the OAuth code, state and verifier, ids and addresses never go into a
  log, a note or an error text; logs name kinds only (the test build's `log_kind`,
  `web.rs:429-432`).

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
space), and one grapheme cannot form markup; the CSP refuses inline scripts and handlers
anyway. A test draws messages full of markup (tags, `</`, `<!`, `<?`, entities) on every
screen that shows message text and checks every cell: at most one grapheme, and never `<`
followed by an ASCII letter, `/`, `!` or `?`. Our own code writes text with `textContent`
only.

### 3. The phone-friendly items in 1.2

**The key bar.** One grid row drawn by the engine (`ui/keybar.rs`): Esc, Tab, Ctrl, Alt,
←, ↑, ↓, →, ☰ for the palette, and the active text target's Submit chip (Send, Log in, Next,
Run, …) flush right, greyed when Submit would do nothing. Drawn directly above the `3 Message`
composer box whenever the chat view fits it, and directly above the status line on views without
a fitting composer (room list, login, popups, short landscape+keyboard viewports) while keeping
the popup backdrop over the status line. Shown when the pointer is coarse (`matchMedia`);
`mr.keybar=always|never` overrides it. Touch presses `preventDefault` on `pointerdown` so the
text field keeps its focus and the soft keyboard stays open, and act on tap completion (so a
swipe starting on the row stays a swipe). Ctrl and Alt follow Termux-style latch/lock:
a tap toggles `Off <-> Latched` (one key only, bold accent chip); a long-press (≥ 450 ms)
locks across keys (inverted + underlined, showing a toast once with how to release); a tap
on a locked key releases it. The next key, a letter typed on the phone keyboard (caught in
the field's `beforeinput` and not inserted) or another key of the bar, goes to the engine
with the modifier. ☰ sends `ShellCommand::Palette`, not Ctrl-P, since the palette can be
bound to another key.

**The inventory: every action without Esc, Ctrl, Alt or a key phones lack.** From
`keymap.rs`'s `DEFAULT` (`keymap.rs:280-874`) and the popups. A default key counts only if it
needs none of the three and a phone has it, on its keyboard or the key bar: a letter, Enter,
Backspace, Tab or an arrow. F1-F4, PgUp, PgDn, Del, End, Menu and Shift-Tab do not count. Of
the actions with no key that counts, the command palette lists all but those in the first six
rows (`palette.rs:1283-1299` leaves out movement and the palette itself); the last three rows
are actions with no default key, only Vim keys or none:

| Action (default keys) | The way on a phone |
|---|---|
| OpenPalette (Ctrl-P) | the status bar's palette button where it fits (`status.rs:323-335`); in the browser the key bar's ☰, always |
| Back (Esc) | depends on the place, below |
| FocusDir (Alt-arrows), FocusPrev (Shift-Tab) | a tap on the pane, or where the room list is out of sight, on the rooms bar's label (`CloseChat`); Tab |
| RoomPrev, RoomNext (Ctrl-↑/↓) | a tap on the room, in the list or the rooms bar |
| PageUp, PageDown (PgUp, PgDn) | scrolling the messages (swipe or wheel) |
| Newline (Shift-Enter, Alt-Enter) | **gap**: no menu has it, and phone keyboards have no Shift-Enter. New: "Line break" in the composer menu (`menu.rs:860-892`) |
| SpacePrev (unbound by default) | the sidebar's space line (`sidebar.rs:517-520`) and the palette's space entries |
| SidebarTop, SidebarBottom (Vim `g`/`G`) | the command palette, which also takes the focus to the room list and so shows it on a phone; scrolling the list (swipe or wheel) |
| JumpToOldest (Vim `g`) | the command palette; scrolling the messages (swipe or wheel) |

The rest are in the palette, most also as taps: Focus 1-3 (Alt-1/2/3), FocusRoomFilter
(Alt-R, Ctrl-K; also the filter line and the screen without a chat, `nochat.rs:31`),
OpenEmoji and Attach (the composer's symbols and its menu), RoomActive (Alt-N), Search
(Ctrl-F), JumpToUnread (Alt-U), SpaceNext (Alt-S; the space line, `sidebar.rs:517-520`),
FilterUnread and FilterPeople (Alt-O, Alt-D; the chips, `sidebar.rs:448`), ToggleSidebar
(Ctrl-B; the rooms bar), NewRoom (Ctrl-N). So are the actions whose only default keys
phones lack: OpenSettings (F2) and CycleTheme (F3), also the status line's buttons where they
fit; RoomInfo (F4), also in a room's menu (`menu.rs:749`); Delete (Del), in the message menu;
JumpToNewest (End), also the jump-to-newest button. ToggleHelp (F1) and ContextMenu (Menu)
have `?` and `m` as well. Ctrl-C clears the draft (`app.rs:4622-4624`):
"Clear draft" in the composer menu (`menu.rs:889`). The line editing chords (Ctrl-W/K/U/A/E,
word moves) edit text and are no actions: Home, End and Backspace do the basics, and on
phones the native field edits.

**What the browser platform hides** (step 4; natively it is always the terminal, and nothing
changes there). Checked against `ACTIONS` (`keymap.rs:137-236`) and `Setting::ALL`
(`modal.rs:604-641`, 35 rows):
- 17 actions, hidden from the palette, the help, the menus and the key list: Quit (Ctrl-Q)
  and Suspend (Ctrl-Z); ComposeInEditor (Alt-V); PastePicture (Alt-I; a pasted or dropped
  picture is attached instead, §4); RecordVoice (Alt-M), PlayVoiceNote (Alt-L), PlayAudio,
  PauseAudio and the two SeekAudio, with sound in phase 4 (audio and voice messages keep
  Save); Transcribe, TranscribeAgain, Translate, TranslateAgain and CatchUp, which run local
  programs; SearchEverywhere (Ctrl-G), since the browser has no search index and the action
  would only show its note (`matrix/search.rs:341`); OpenExternal (`O`, "Open in system
  viewer"), since a page cannot hand a file to another program: Save downloads it (§4).
  Their tap targets go with them: the transcribe and translate buttons (`NoteButton`) are not
  drawn, nor the ▶ of a waiting voice message (`AttachmentPlay`; nothing records). The play
  badge of a media message (`PlayMedia`, `ui/hit.rs:99`) stays, since it shows the length; a
  tap on it says "Playing comes in a later version; Save downloads it".
- 11 settings rows, hidden: Mouse (always on in the browser), SearchHistory (forced off
  there, `matrix/search_history.rs:306`), DownloadDir (downloads go where the browser puts
  them), AudioPlayer, AudioRecorder, TranscribeCommand, TranscribeModel, TranslateCommand,
  TranslateLanguage, KeepNotes ("Keep transcripts") and SummaryCommand.
- 3 rows kept with the browser's wording: Notifications (`auto` and `desktop` mean the
  browser's notifications, `terminal` is not offered, and "Allow notifications" asks for the
  permission), WindowTitle (the tab's title), Doctor (what the browser can check). In the
  Keys popup, export and import stay visible and greyed with the reason (§4).
- The configuration's fields without a row (`notification_icon`, `notification_click_command`,
  `images`, `secret_store`; `config.rs:54`, `:59`, `:96`, `:98`) are read and ignored in the
  browser.

The inventory test (step 5) uses this same list, so the two cannot drift apart.

**Esc, by place** (101 strings outside the tests, in 20 files under `src/ui`, name it).
Today a tap on the backdrop does what Esc does in most popups (`app.rs:4873-4927`), but not
in all; Esc goes through `close_modal` (`app.rs:3652-3697`; Settings and Keybinds step back
in their key handlers before it), the backdrop through a list of its own:
- The backdrop closes the whole popup where Esc steps back one level: New and RoomInfo
  (`close_manage` against `manage_escape`, `app/rooms.rs:996`, `:1010`), Settings while a
  value is typed (`app.rs:3849`), UserInfo with its ban prompt, role chooser or question open
  (`escape_user_info`, `app/people.rs:342`), Keybinds while it captures a key or shows a
  conflict (`app/keybinds.rs:39`, `:107`), and Details in its source view (`escape_details`,
  `app/details.rs:67`, flips back to the summary).
- Login, Recovery and Verify have no backdrop action, and three of their states have no tap
  target at all: the login while busy (only "Esc cancel", `ui/modal.rs:469`); the recovery
  while busy ("Later" is drawn only when not busy, `ui/modal.rs:663`, yet Esc closes it,
  `app.rs:3803`); the set-up in the verification popup while it runs (no buttons,
  `verify.rs:347`, while Esc presses Close, `verify.rs:374`).
- On a narrow screen the backdrop is thin: `centered()` leaves one column on each side
  (`ui/modal.rs:107-118`), and the help takes the whole height and all but two columns
  (`ui/help.rs:107-127`), with no close button. One column is about 8 px on a phone.

New in step 5, for the terminal and the browser alike:
- **Esc, the footer's Esc part and the backdrop go through one function.** `close_modal()`
  takes over the two step-backs that Esc handles before reaching it today: Settings while a
  value is typed (`menu.editing = None`, now in `on_modal_key`, `app.rs:3849`) and Keybinds
  while it captures a key or shows a conflict (back to `EditorStage::Browse`, now in
  `on_keybinds_key`, `app/keybinds.rs:39`, `:107`); as it stands, `close_modal()` closes both
  popups whole (`app.rs:3666-3681`). Esc and `HitId::PopupEscape` then always call it. The
  backdrop replaces its own list (`app.rs:4873-4927`) with the same call, except where a stray
  tap must not act:
  - Login, Recovery and Verify keep no backdrop action, as now: a tap beside the popup must
    not cancel a login, dismiss the recovery key or decline a running emoji verification
    (`close_modal()` calls `verify_escape()` for Verify, `app.rs:3687`). Their way out without
    Esc is their own buttons and the footer's Esc part (below), a deliberate tap.
  - UserInfo and OwnProfile ignore a stray tap while they wait for the server, as now (Esc
    closes UserInfo even then, `app/people.rs:342-353`; a deliberate key is not a stray tap).
    The wait ends by itself.
  The help and the picture viewer close on a backdrop tap as now.
- **The footer's Esc part is a tap target.** Every popup but the context menu and find in
  room draws its frame through `popup()` (`ui/modal.rs:66-105`, 38 calls in 16 files), and the
  footers there name Esc wherever Esc does something ("Esc close", "Esc cancel", "Esc
  later", "Esc back", "Enter or Esc close"; the login's only while busy,
  `ui/modal.rs:468-472`). The frame registers the `·`-separated part that names Esc as
  `HitId::PopupEscape`, which does what Esc does; where the whole footer does not fit, the
  frame draws that part alone. Find in room (`ui/search.rs:26`) and the help ("Esc to
  close") get the same. This gives the busy login (the first draft's Cancel target), the
  busy recovery and the running set-up their way out, and every popup a target wider than
  one column.
- The context menu closes on a tap outside, as now. The composer: a reply or an edit has the
  Cancel button (`Button::CancelCompose`) and the palette; back to the messages is a tap on
  them. The narrow layout: the rooms bar's back target (`CloseChat`, 4 tap targets) and
  CloseChat in the palette. A thread: the `CloseThread` target. A selected message: the
  jump-to-newest button.

Two tests keep it so, for the terminal and the browser alike. Every action in `keymap`'s
`ACTIONS` has a way on a phone: a default key that counts (a phone keyboard's or the key
bar's, without the three; above), the palette, or an entry in a short list that names its
way, with its tap target where it has one checked on screen both wide and at 40 columns, or
says "hidden in the browser" (the list above). And for each popup state in a list of
fixtures (every `Modal` variant, and each sub-state named above), Esc and a tap on the
footer's Esc part leave the same state; a backdrop tap leaves that state too, except on
Login, Recovery and Verify (where it does nothing) and on the busy UserInfo and OwnProfile
(likewise); and at 40 columns the footer's Esc part is drawn, with nothing on the border
cut.

**The Send button and native text field.** On phones (`mr.text_field=auto`, coarse pointer,
key bar on), the native `<textarea>` / `<input>` is an invisible (`opacity: 0`) overlay placed
directly over the focused text's grid cells (0 px of extra layout height; `font-size: 16px`
scaled 15/16 to match cell advance and line height without iOS auto-zoom), while Send/Submit
sits in the grid key bar directly above `3 Message`. With `mr.text_field=always` (or on a phone
with `mr.keybar=never`), the visible 52 px HTML field and Send button sit below the grid so
Submit stays reachable. Soft-keyboard Enter inserts a line break in the composer (hardware
Enter still sends); in one-line and secret fields it submits. Its label and action come from
the text target in focus (Send, Log in, Next, Search, …): it sends `ShellCommand::Submit` (the
Send action in the composer, Enter elsewhere) and `preventDefault` leaves the soft keyboard as
it is (open stays open, closed stays closed).

Since 1.9.2 a computer has the field too (`web/src/typing.rs`): with a mouse or a trackpad
`mr.text_field=auto` lays it invisibly over the focused text and gives it the browser's focus,
since only there do dead keys, the Compose key and input methods work. The app still takes
every other key itself, and no pointer reaches the field. What an input method makes goes to
the app as `InputEvent::Edit`; the field holds the app's text around the caret only, as the
browser takes milliseconds to lay out a long draft with every key. For a secret the field is
always empty: what a dead key makes goes to the app as the keys that would type it, what a
password manager puts there is dropped, and the app's secret is never in the page. It is a
password field, or in Firefox, whose password manager opens a list over those, a text field
with `ime-mode: disabled`. `mr.text_field=never` is the page without a field.

**The grid follows the visual viewport**, as in the test build (`web.rs:364-385`): on every
change of the visual viewport the page's height and top follow it (`--vv-height` and
`--vv-top` on a fixed `body`; dropped while pinch-zoomed, so a zoom keeps the full size), and
each change of `--vv-height` dispatches a window `resize`. ratzilla then measures again
(`dom.rs:165-180`); with #191 a measurement that keeps the rows and columns keeps the grid,
and the frame that every resize asks for (§2) puts it back. Only a change of rows or columns
reaches `App`, as `Resize` before the draw (§2). Since 1.6.1 the pin written last is also
checked without an event, as iOS standalone web apps sometimes end a keyboard's dismissal
without a last `resize` of the visual viewport (a blank band the keyboard's height stayed):
on every beat (250 ms) and 150 and 400 ms after `#field-text` or `#field-secret` loses the
focus. A changed viewport gets what its listener does; a steady one, no write at all.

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
- It mirrors one text target, `App::text_focus()`:
  - In a popup: the popup's text field in focus (its `InputTarget`, 27 of them in
    `ui/hit.rs:20-64`: login fields, filters, searches, setting fields, forms). `None` when
    the popup has no text field in focus or none at all: the context menu, Keybinds,
    PollVote, Pinned, Details, Doctor, Collect, Verify without its password field
    (`verify.rs:369-371`), Settings while no value is typed. That is the set `on_paste`
    ignores (`app.rs:4757-4850`).
  - `None` while the help or the picture viewer is open: they cover the composer (as
    `on_paste` says, `app.rs:4822-4826`).
  - Else by the pane in focus: with the room list, the room filter (`sidebar.filter`; it is
    `HitId::RoomFilter`, `ui/hit.rs:73`, `ui/sidebar.rs:119`, not an `InputTarget`); with the
    composer, the composer; with the messages, the composer too, but the field is not
    focused (below).

  With `None` the field is disabled and blurred (the phone keyboard closes) and the Send
  button is greyed: nothing types into a target that cannot be seen.
- The engine's side: `App::text_focus() -> Option<TextFocus>` with the kind (composer, line,
  secret), a label, the text, the cursor (a byte offset), the submit label and the Enter
  hint; `InputEvent::Edit { text, cursor }`; `ShellCommand::{Submit, FocusText, Palette}`.
- **`Edit` has its own path**, not `on_paste`'s: a paste inserts at the cursor, attaches
  dropped file paths (`attach_pasted`) and sends no typing notice. `Edit` replaces the
  target's text and cursor:
  - The composer: the change is reduced to one splice (the common prefix and suffix of the
    old and the new text) and applied with `composer.replace_range`; the mention and room
    pills follow it through `adjust_marks_for_splice(start, old_end, new_end)`
    (`app/complete.rs:395`), so autocorrect before or after a pill keeps it, and a splice
    over a pill makes it look for its text again, as typing over it does now
    (`complete.rs:227-239`). Then what typing runs: `update_typing` (`app.rs:2365`), the
    completion refresh (`allow_text_edit_reopen_completion`), the draft note. Never
    `attach_pasted`: an edited path is text.
  - A line target: its text and cursor are set (a `set_text` beside each `paste`), then the
    hook its paste branch calls now runs (`refilter`, `on_query_changed`, the searches'
    debounce, the filter's cursor reset), so typing on a phone filters as typing on a
    keyboard does.
  - An `Edit` while the messages have focus moves the focus to the composer first, as a
    paste does (`app.rs:4844-4848`).
  - An `Edit` that changes nothing changes nothing (no typing notice, no redraw).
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
  opens. The caret is written only into a control that has the focus and keeps it (since
  1.6.1): iOS gives the focus to a control whose selection is set inside a tap, which woke
  the keyboard's accessory bar with no keyboard under it; a control that the sync focuses gets
  its caret after `focus()`, and a sync that leaves no control focused blurs one that has the
  focus at its end.
- With the messages in focus, the field shows the draft but is not focused, so a letter
  typed on a phone never reaches the messages' one-key actions. A tap on the field sends
  `FocusText` first (the focus goes to the composer), then the field takes the focus, in the
  same gesture.
- When the target changes between line and secret (Tab from the user name to the password),
  the shell swaps the `<textarea>` and the `<input type=password>` and calls `focus()` on the
  new one in the same handler, inside the gesture, so iOS keeps the keyboard open. Where the
  engine moves the focus by itself, outside a gesture, the keyboard may close; a tap opens it
  again.
- The composer stays drawn in the grid (mentions, formatting, several lines). On a phone a
  line break comes from the composer menu (above); Return sends (`enterkeyhint="send"`).

### 4. Files in the browser

| Worker command | In 1.2, in the browser |
|---|---|
| `OutgoingFile { path }` (`matrix/upload.rs:85`), attaching | A `files::Source` with `Path` or `Bytes { name, mime, data }`. Attach asks the shell for `PickFiles` (a hidden file input, clicked inside the gesture); the shell reads the chosen files and gives them to `App` (`on_files`), which shows its chips as now. Pasted and dropped files go the same way. Above `files::LARGE_FILE` (100 MB, `files.rs:73`) the browser refuses with a note, since the whole file sits in memory; natively the question stays. |
| `SaveFile { dir }` (`matrix/mod.rs:308`), answered by `FileSaved { result: PathBuf }` (`:984`) | `SaveTo::{Dir, Download}` and `Saved::{Path, Bytes}`. `App` turns `Bytes` into `OsRequest::Download`; the shell builds a `Blob` directly from a `Uint8Array::view` (one copy from wasm memory), creates an object URL, clicks an `<a download>`, and revokes the URL. `open: true` downloads too: opening needs a gesture, and the finished download has none. Browser downloads (matching browser video playback) are capped at **100 MB on phones** (`files::LARGE_FILE`) and **250 MB on desktop** (`files::DESKTOP_DOWNLOAD_LIMIT`, `files::browser_download_limit`); sending/picking and archives stay at 100 MB. Stated `Attachment::size` is checked before fetching, `Content-Length` is checked before reading, and the response body is streamed with a running byte limit (and chunked yielding AES-CTR decryption) so even a file without `Content-Length` stops as soon as it passes the cap. |
| `SetOwnAvatar { path }` (`mod.rs:470`), `SetRoomAvatar { path }` (`matrix/manage.rs:187`) | A `Source`. In the browser the avatar fields (`OwnProfileAvatar`, `RoomSettingAvatar`) open the picker for pictures instead of taking a path. `App` checks the bytes as `validate_avatar_path` checks a path (`app.rs:5556-5571`: one file, an `image/` type, a picture that decodes, the server's size limit) before it sends the command; the picker's `accept` is no check. |
| The archive (`matrix/collect.rs:1182`, a new file in a folder) | Written into memory, then downloaded; bounded by `ARCHIVE_EVENTS` (5 000, `collect.rs:53`) and by `files::LARGE_FILE`: above it the oldest messages go, and the archive and the popup say so (`Cut::Size`). |
| `FetchAudio`, `FetchSpeech` (`mod.rs:317`, `:329`) | Wait for phase 4 (voice). Audio and voice messages offer Save (a download); their play badge says "Playing comes in a later version; Save downloads it" (§3). |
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
    Before building, the workflow (and `publish-preview.sh`) checks that `Cargo.lock`'s
    wasm-bindgen, `web/Cargo.toml`'s `=` pin and `Trunk.toml`'s `[tools] wasm_bindgen` name
    the same version, and stops with a message naming all three: after a `cargo update` the
    mismatch would otherwise show only as a broken page.
  - Publish job, which builds nothing: `git fetch origin gh-pages` (on the first run there is
    none, and a plain push creates the branch), an orphan commit of the files, `.nojekyll`
    and `SHA256SUMS`, pushed with `--force-with-lease=gh-pages:<the fetched commit>`; and
    `SHA256SUMS` attached to the release as `matrix-rat-web-<version>.sha256`, so the sums
    are also kept apart from the site they describe.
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
  on the build host with `web/publish-preview.sh` (the test build's `publish-pages.sh`), pushed to
  `gh-pages` by hand to the same address, each with the user's OK, after steps 11, 15 and
  20. The script builds, runs the workflow's checks and commits, and prints the push (with
  the same fetch and lease as the workflow), as the test build's does. The first preview
  replaces the test build at the same address; the test build's source stays on the branch
  `web-spike`. Home-screen icons made from the test build open the new app (same address,
  same scope); its storage goes at the first start (§2).
- **Fonts** (the user's choice, 2026-11-28): DejaVu Sans Mono, regular and bold, as woff2
  in `web/assets/fonts/` with its licence (permissive, Bitstream Vera's terms), noted in
  `NOTICE`. It has the box drawing, blocks, arrows and symbols the UI draws; emoji and CJK
  come from the system's fonts.
- **Icons** are rendered once from `assets/icon.svg` and `assets/avatar.svg` and committed
  in `web/assets/`, so CI needs no rsvg.
- **No analytics**, and nothing from another origin: the page loads only its own files.
- **The content security policy**, in a meta tag as in the test build, plus the worker:
  `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; connect-src
  'self' https:; img-src 'self' data: blob:; media-src blob:; style-src 'self'; font-src
  'self'; manifest-src 'self'; base-uri 'self'; form-action 'none'; object-src 'none'` (as
  `web/index.html` has it since 1.4). `connect-src` stays `https:`, since any homeserver
  can be chosen. A meta tag cannot set `frame-ancestors`, so the page refuses to run in a
  frame. No `style-src-attr`: the vendored ratzilla colours the cells through the CSSOM
  (`style.setProperty`), which needs no inline allowance. `media-src blob:` (1.4): voice
  and audio messages play from a Blob URL of their decrypted bytes, and from nothing else.
- **The service worker** (`web/sw.js`, written by hand, about 100 lines; the post-build step
  writes the version and the list of hashed files into it): it caches the app's files under
  a cache named for the build and answers only those same-origin requests, from the cache;
  it never touches homeserver traffic and never activates itself early. Its file list is
  relative to itself (`./index.html`, `./matrix-rat-web-<hash>.wasm`) and resolved with
  `new URL(path, self.registration.scope)`, so the same worker serves `/` under `trunk
  serve` and `/matrix-rat/` on Pages. Registered with `scope: './'` and `updateViaCache:
  'none'`. When a new one is waiting, the top bar shows "Update available, reload?"; Reload
  sends it a message, it activates, and `controllerchange` reloads the page. While something
  is still being sent (`sends_out()`), the bar says "Updating when sending is done…" and the
  reload follows when it is. Old caches go when the new worker activates. Offline, the app
  starts and shows the stored rooms; Matrix needs the network. The page it keeps is
  `index.html` without the one tag that preloads the wasm (`WASM_PRELOAD`, which the
  post-build step takes from the finished page): Chromium gives the compiled code it has kept
  only to a request that is there when the answer comes, so on later starts the loader's own
  `fetch` has to be the one that asks. The host's headers stay with it, the content security
  policy with `frame-ancestors` too, except those about the bytes as sent (encoding, length,
  ETag, date of change, ranges, digests) and `Link`, which can preload the wasm as well; the
  page from the network keeps its preload.
- **Installing:** on an iPhone or iPad, Safari's Share, then Add to Home Screen; on Android,
  Chrome's Install app; on a desktop, Chrome's or Edge's Install; Firefox runs it in a tab.
  The README gets a section "In the browser".

### 6. Testing

- **Natively, in `cargo test --workspace`:** the web crate's pure functions (keys, wheel,
  touch gestures, the cell under a point, the UTF-16 caret and byte offsets, the key bar's
  latches, rows and columns from the viewport, `BrowserStorage` over the `HashMap` with
  `storage.rs`'s cases); the engine's new paths (what the browser platform hides and how it
  words things, the two inventory tests, `Edit` and `text_focus` on every text target (the
  pills kept or looked for again, no typing notice for an empty change), the height refit,
  `Source::Bytes` and `SaveTo::Download`, the session record's round trip, the OAuth pieces
  without a browser: PKCE S256 against RFC 7636's appendix B example, the state
  check, reading the answer including `error=access_denied`, the client cache's key, an
  orphan answer, the soft-logout mark's round trip); the `innerHTML` test.
- **Server tests** stay native, against the dev homeserver (`cargo test -- --ignored`), and
  gain sending from bytes, saving into bytes and the archive in memory. IndexedDB and the
  OAuth redirect cannot run natively, and the dev homeserver has no OAuth.
- **Headless:** the test build's `check/drive.mjs` (Chromium over CDP) moves to `web/check/`
  and drives the real app under `trunk serve`, whose proxy reaches the dev homeserver. Step
  12 checks what exists after step 11: password login, the room list, opening a room,
  sending and receiving with a desktop's keys, scrolling, a resize, logout and the stores
  deleted. Steps 14, 15 and 16 each add their own cases (the key bar; the text field and
  Send; a file picked and one saved). Run by hand on the build host before the review of each web
  step and before the release. Not in CI for 1.2: it needs a homeserver and a browser on the
  runner, CI runs only at a release (nothing is pushed before), and browser timing makes
  such tests flaky. To be looked at again after 1.2.
- **By hand, on a preview, before the release:**
  - iPhone, in Safari and as the home-screen app (each logs in on its own): OAuth login to
    matrix.org; still logged in after closing; the recovery key; a tap on the composer opens
    the keyboard and the grid follows; Send with the keyboard open and closed; turning and
    zooming; the scroll position after the keyboard and after turning; the page never
    moves, a swipe scrolls; a long press opens the menu; the key bar's Esc, Ctrl, Alt and ☰;
    Line break; attaching from Photos and Files; saving a file; the update prompt; an
    offline start; the version in the top bar.
  - Android, Chrome: the same, plus Install app and notifications.
  - Desktop Firefox and Chrome: Ctrl-F, Ctrl-P, Ctrl-K and Alt-arrows stay in the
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
2. **The move** (§1: the move commit, then the follow-up commits): the workspace with the
   members `"."` and `"engine"`, `engine/`, the pins in `[workspace.dependencies]`,
   `default.nix` (the version, `./engine`), `release-binaries.yml`, `scripts/check.sh` and
   `checks.yml` (the wasm line on `-p matrix-rat-engine`), `AGENTS.md`, `PLAN.md` §3, and
   `.claude/fury-check.sh` (touching and bringing back `engine/` and `web/`; the lead
   session's file, changed by it or with its OK). **Claude**
3. **The browser's graph in cargo deny and clippy:** `deny.toml`'s target and the
   `derivative` entry; the wasm line becomes clippy in `scripts/check.sh` and `checks.yml`,
   with `components: clippy` there. **agy**

*B. The engine, ready for the browser (all natively testable)*
4. **The browser platform:** hides the 17 actions and 11 settings rows of §3, words the
   other 3 rows and `NothingHere`'s terminal wording for the browser, ignores the 4
   configuration fields without a row, greys key export and import with the reason.
   Natively it is always the terminal. **agy**
5. **The inventory's gaps:** "Line break" in the composer menu; `close_modal()` with the
   Settings and Keybinds step-backs, and Esc, the footer's Esc part and the backdrop through
   it (no backdrop action on Login, Recovery and Verify); the footer's Esc part as a tap
   target (with the help and find in room); the two tests. **agy**
6. **The height refit** of the message view, with its snapshot test. **agy**
7. **The text field's surface:** `text_focus` (with the room filter, `None` behind popups
   without a text field), `InputEvent::Edit` with its own path (the composer's splice and
   pills, the typing notice, each line target's hook), `ShellCommand`, on every text target.
   **Claude**
8. **Sending from bytes:** `Source` in `OutgoingFile` and the two avatars (with `App`'s
   checks), `PickFiles`, `on_files`, the browser's size limit, a server test. **Claude**
9. **Saving into bytes:** `SaveTo`, `Saved`, `Download`, the archive in memory, the browser's
   size limit for downloads, a server test. **agy**

*C. The web shell*
10. **The skeleton and the loop:** the `web/` crate and its plumbing (the member `"web"`,
    `./web` and ratzilla's hash in `default.nix`, `-p matrix-rat-web` on the wasm line,
    `allow-git` and the licences in `deny.toml`), `index.html`, the style, `Trunk.toml`,
    `web/shell.nix` (trunk, wasm-bindgen-cli 0.2.130, binaryen), the font, `BrowserStorage`,
    `BrowserProbes`, the loop and the drawing (`Resize` before the draw), the colour scheme
    and its listener, the title, the panic overlay, the frame check, the top bar with the
    version. It runs the demo (`?demo`) with a desktop's keyboard and mouse. **Claude**
11. **The session:** stores, restore, password login, OAuth by redirect (web and loopback
    registration, the client cache, orphan and refused answers), refreshed tokens saved, soft
    logout and logging in again with the same device and store, logout and reload, the
    stores deleted at start (the engine's browser part, and the shell's side: the answer's
    address, `Navigate`, `Reload`). **Claude**
12. **The headless check** in `web/check/`, for what exists after step 11 (§6), so the
    following steps are reviewed with it. **agy**
13. **Keys, mouse, touch:** the whole key translation, wheel, tap, long press and swipe, no
    overscroll, paste. **agy**
14. **The visual viewport and the key bar:** the bar's buttons and the Ctrl and Alt latch,
    for the bar's keys and the keyboard's `keydown`; its headless cases. **agy**
15. **The native text field and the Send button**, with the field's `beforeinput` joined to
    step 14's latch; its headless cases. **agy**
16. **Files in the shell:** the picker, reading the files, downloads, paste and drop; its
    headless cases. **agy**
17. **The service worker and the update prompt.** **Claude**
18. **Copy, links, notifications while open.** **agy**
19. **The test build's leftovers** (§2: the https check before the logout, deleting whatever
    the logout did). **agy**
20. **Half-block pictures** (in 1.2 if fast enough on the phone, else 1.3; the release does
    not wait for them: the user, 2026-11-28). **agy**

*D. Shipping*
21. **The Pages workflow:** the version check, the post-build step, the icons, `SHA256SUMS`,
    the fetch before the lease, `web/publish-preview.sh`, the README's "In the browser" (with
    the address rule). **agy** (the workflow, the script, the README); the pushes to
    `gh-pages` stay with matrix-claude, each with the user's OK
22. **Previews, the checklist, the release:** previews at the user's word after steps 11, 15
    and 20 (decided, §5), so the phone is heard early; 1.2.0 in `[workspace.package]`; then
    the release as usual (GitHub, the NUR, the user's update). **Claude**

15 steps are agy's (1, 3, 4, 5, 6, 9, 12, 13, 14, 15, 16, 18, 19, 20, 21), 7 a Claude helper's
(2, 7, 8, 10, 11, 17, 22), among them the three that must stay with Claude: the move, the
shell's loop, login. Steps 15 and 21 moved to agy on 2026-11-28 (the user: agy does more of
the coding, Claude reviews and orchestrates); fixes to a Claude helper's later steps may go to
agy too, then reviewed by Claude.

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
- **Script on the page is the whole account.** Whatever script runs on the origin reads the
  tokens and the store passphrase and opens the stores; the passphrase guards nothing
  against it. So these are security rules, not style: no inline script and the strict CSP
  (both checked by the build's checks, §5), nothing from another origin, `textContent` only
  for our own text, one grapheme per cell (§2), no other Pages site on the account (§5), and
  the log rule (§2).
- **IndexedDB only moves forward.** A newer SDK migrates the stores, and an older build
  cannot open them again. So the site is never rolled back to an older matrix-sdk; fixes
  go forward, as with tags. After 1.2.0, previews for 1.3 share the origin with the
  release: they get a prefix of their own (`mr-next.`) or are not published there.
- **Safari's 7 days.** Safari deletes what a site's script stored after 7 days without a
  visit (home-screen apps are exempt); in a Safari tab that is a logout. The README
  recommends the home-screen app; the app asks for persistent storage
  (`navigator.storage.persist()`, test build `web.rs:221`) where browsers honour it.
- **ratzilla by git revision** until a release has #189 and #191 (§2).
- **No `indexedDB.databases()`** (Firefox before 126): no store is deleted at start, and a
  start cannot see that a session's stores are gone. What stays is unreadable without its
  passphrase. Accepted.

## The review and what changed

matrix-agy's review of the first draft (`2c95236`), each finding checked against the code
before it was taken in:
- **B1** (`fury-check.sh` touches and brings back only `src/`, `fury-check.sh:78`, `:87-88`):
  step 2 changes it (§1); the claim that it keeps working unchanged is gone.
- **B2** (the plumbing written as its final state): split over steps 2, 3 and 10 (§1's table,
  §7), as the review proposed; also `./engine` alone in `default.nix` at step 2.
- **H1** (OAuth): soft logout and logging in again with the same device, client id and store,
  with the mark in `mr.session`; the client cache keyed by issuer and redirect address; the
  loopback registration of the test build; the orphan answer (§2). One addition: an account
  service shows an unknown client id on its own page and never comes back, so a rejected
  client id is also dropped when a pending login finds no answer, not only on the token
  endpoint's `invalid_client`.
- **H2** (Esc and the backdrop): the backdrop now calls `close_modal()`, as the review's
  first option, rather than Back targets in each sub-view; one more mismatch found
  (Details' source view). The busy recovery, the running set-up and the busy login get the
  footer's Esc part as their target (§3). Kept on purpose: a stray tap does not close
  UserInfo or OwnProfile while they wait for the server.
- **Re-review (Task 86), one high finding, taken in:** routing the backdrop straight into
  `close_modal()` would have closed Settings and Keybinds whole (Esc steps back there before
  it reaches `close_modal()`) and let a stray tap cancel a login, dismiss the recovery key or
  decline a running verification. Now `close_modal()` takes over the two step-backs, and
  Login, Recovery and Verify keep no backdrop action (their footer's Esc part and buttons are
  deliberate taps); the test says so (§3).
- **H3** (the room filter): in `text_focus()` (§3).
- **H4** (`Edit`): its own path, the composer's splice with the pills, `update_typing`, no
  `attach_pasted`, `None` behind popups without a text field, `FocusText` from the messages,
  `focus()` on the swapped element inside the gesture (§3).
- **M1** (the lists): checked against `Setting::ALL` and `ACTIONS`: 17 actions and 11 rows
  hidden, 3 rows reworded, 4 configuration fields ignored (§3, step 4). SearchEverywhere and
  OpenExternal are hidden rather than kept with a note: each would only say it cannot work.
- **M2** (downloads): originally 100 MB everywhere via `get_media_content`; updated in 1.5 to **100 MB on phones** (`LARGE_FILE`) and **250 MB on desktop** (`DESKTOP_DOWNLOAD_LIMIT`), enforced before fetching (stated size and `Content-Length`) and while streaming chunks (§4). The avatars' checks in `App` (§4).
- **M3**: `Resize` before the draw (§2); the viewport's wording follows the test build's
  mechanism (§3); the colour scheme's listener (§2, step 10); the broader `innerHTML` test,
  with both checks the review offered (§2).
- **M4**: the fetch before the lease, the wasm-bindgen check, the worker's paths from its
  scope, the bar's word while the update waits (§5); the leftovers deleted whatever the
  logout did, after an https check (§2).
- **M5** (thin backdrops on a phone): the footer's Esc part as a tap target in every popup
  and the help (§3, step 5).
- **L1**: step 12 covers what step 11 left, steps 14 to 16 add their cases; step 14 makes
  the latch, step 15 joins the field to it (§6, §7).
- **L2**: the log rule for the session record and the rest (§2); script on the page as a
  risk with its rules (§8). The shared origin itself is now the address rule (§5).

## Not in phase 2

- Phase 3 (1.3.0): the phone version, with only the field and the last messages while the
  keyboard is open; the 1.3.0 items from matrix-sdk 0.20.
- Phase 4: real pictures, voice (playing and recording), push (notifications while closed),
  the app stores.
- Room key export and import in the browser (the SDK has them only natively); the search
  index (search everywhere is hidden in the browser, §3); profiles; `$EDITOR`, translate,
  summaries, transcribing; `serve` and `mcp`.
- Moving the terminal-only code out of the engine (§1).
- A Nix derivation of the web app; the headless check in CI; `WebGl2Backend`; deploying
  Pages from Actions (1.2 pushes the `gh-pages` branch from `pages.yml`).

## Open questions

None open. The four of the first draft were answered by the user on 2026-11-28, each as
proposed: the address stays, with the rule of no other Pages site on the account (§5);
previews by hand at the same address, each at the user's word, after steps 11, 15 and 20
(§5); the font is DejaVu Sans Mono (§5); half-block pictures in 1.2 if fast enough on the
phone, and the release does not wait for them (§4).
