# For developers

matrix-rat is a Matrix client for the terminal and the browser, written in Rust. Start here if you want
to change something. This page is enough to build it, find the place, and hand in a change.

## Build and run

The tools and C libraries come from a Nix shell, so that the versions of `rustc`, `clippy` and `rustfmt`
always match:

```sh
nix-shell                       # or bring your own: Rust 1.99, a C compiler, cmake, perl, pkg-config
cargo run -- --demo             # the app with made-up rooms, no account needed
cargo build --release           # target/release/matrix-rat
```

The browser app is a package of its own and has a shell of its own:

```sh
nix-shell web/shell.nix --run 'cd web && trunk build --release --cargo-profile web'
```

The result is in `web/dist/`: static files, for a web server with https. No other page with scripts may
share their origin ([why](WEB-PHASE-2.md#7-risks)).

## Check your change

While you work, run the tests of the file you are in. At the end run everything:

```sh
cargo test -p matrix-rat-engine --lib keywords       # the tests with "keywords" in their name
nix-shell --run scripts/check.sh                     # what every change has to pass
```

`check.sh` needs no homeserver and touches neither your keyring nor your display. What concerns the
Matrix worker is also tested against a real homeserver on your computer, and the browser app in real
browsers. [TESTING.md](TESTING.md) says which tests your change needs and how to write one.

## Look into a crash

The crash note holds the version and build, the system, the time and the place in the code, and no more.
The panic's own message and the backtrace are not shown, even with `RUST_BACKTRACE=1`. To see them on
your own machine, set both:

```sh
MATRIX_RAT_RAW_PANIC=1 RUST_BACKTRACE=1 matrix-rat
```

**What this prints is private:** the raw message can hold message text, ids and paths. It goes to the
terminal's error output, not into the crash note. Leave the variable unset in normal use, and read the
output before you pass it on.

What happened before the crash is in the log, in `~/.local/state/matrix-rat/<profile>/`. For more of it
start with `MATRIX_RAT_LOG=matrix_rat=info,matrix_sdk=warn`. Lines of the SDK can hold ids: [Logs and
crash notes](../TROUBLESHOOTING.md#logs-and-crash-notes).

## Where things are

The workspace has three packages: `matrix-rat` (`src/main.rs`, the command line), `matrix-rat-engine`
(`engine/`, nearly everything) and `matrix-rat-web` (`web/`, the page around the engine). The table
leaves out `engine/src/` in front of the engine's files.

| What | Where |
|---|---|
| The app's state and what happens on a key or click | `app.rs` (its top lists the files of `app/` by subject), `app/` (a file per feature) |
| What a user can do, and its keys, menus and palette entries | `action.rs`, with a row for each action in `action/table.rs`; `keymap.rs`, `menu.rs`, `palette.rs` |
| What the app shows of Matrix (a message, a room, who may do what), in types of our own | `model.rs`, `model/` (a file per subject) |
| Drawing, and what a click hits | `ui/`, `ui/timeline.rs` and `ui/timeline/` for the messages, `ui/hit.rs` |
| Windows and text fields | `modal.rs`, `modal/` (a file per window), `lineedit.rs`; drawn in `ui/`, with `ui/form.rs`, `ui/field.rs`, `ui/pills.rs`, `ui/row_words.rs` and `ui/text_popup.rs` for what they share |
| A new chat, Room info, inviting, room addresses | `manage.rs`, `manage/`; drawn in `ui/roominfo.rs`, `ui/roominfo/` |
| Message text | `rich.rs`, `rich/` (received HTML), `format.rs` (typed Markdown), `highlight.rs` (code), `complete.rs` |
| Pictures, sound, video | `images.rs`, `images/`, `audio.rs`, `movie.rs`, `transcode.rs`; `matrix/media.rs` and `matrix/media/` for what is fetched; the picture viewer in `app/media/` |
| Files on the user's disk, which may be on a network drive that is gone | `user_fs.rs` (its top says how the three belong together), `app/fs_query.rs`, `shell/terminal/fs_runner.rs`, each with its folder |
| A file before it is sent | `upload.rs`, `upload/`: choosing, checking, its type and small version |
| The Matrix worker | `matrix/protocol.rs` (what the app and the worker say to each other), `matrix/mod.rs` (its top lists the files by subject), `matrix/session_loop.rs` (a session from its start to its end), and beside them `rooms.rs`, `manage.rs`, `verify.rs`, `search.rs`, `notify.rs` and others |
| Logging in, and the session and its stores on the disk | `matrix/session.rs`, `matrix/session/` |
| Agents and scripts | `agent/` (`serve`, `mcp`, `send`, `read`, `listen`); what they say to each other in `agent/proto.rs`, `agent/proto/` |
| A crash and its note | `crash.rs`, `crash/`; its window in `app/crash.rs`, a new worker in `app/worker_restart.rs` |
| Settings, themes | `config.rs`, `theme.rs`; `themes/` and `contrib/themes/` at the root |
| The desktop | `notify.rs`, `portal.rs` (light and dark), `focus.rs`, `clipboard.rs`, `editor.rs` |
| Starting a program of the user's (player, recorder, ffmpeg, a command from the settings) | `child.rs`, `child/`; whoever needs one uses it from there |
| The terminal's side of the app | `shell/terminal.rs` (the event loop), `shell/terminal/` (a file per subject) |
| Notifications of the closed browser app | `push.rs`, `matrix/push.rs`, `push/gateway/`, `web/sw.js` |
| What differs in the browser | `platform.rs`, `rt.rs`, `keybar.rs`, `matrix/auth/` |
| The page | `web/src/`, `web/index.html`, `web/sw.js`; `web/tools/` for the build, `web/check/` for the tests |
| Patched copies of other crates | `engine/vendor/`, `web/vendor/`, each with a `PATCHES.md` |

Nearly every file begins with a comment that says what it is for: read that first. To find the code
behind something you see, search for its text: `grep -rn "Copy as text" engine/src`.

**Built with:** `matrix-sdk`, `ratatui` on `crossterm`, `tokio`, `comrak` for Markdown,
`syntect` for the colours of code, `nucleo-matcher` for fuzzy search, `toml_edit` for the config, so
that comments in it survive, and `ratzilla` to draw in the browser.

Three rules matter for every change. [ARCHITECTURE.md](ARCHITECTURE.md) has the others, and the reasons.

- **One way in:** whatever a user can do is an `Action`, behind keys, mouse, menus and palette alike.
- **Nothing private** in logs or debug output.
- **Whatever comes from the network is hostile:** bound it, clean it, give it a time limit.

## How a change goes in

1. Make a branch for one piece of work. For something bigger open an issue first, and look into
   [DECISIONS.md](DECISIONS.md): perhaps it was thought about already.
2. Every behaviour has a test. A fix has one that fails without it.
3. The pages for users are part of the change: what they can do now, the keys, the settings (`docs/`).
4. `scripts/check.sh` passes, and the server tests too if you touched the worker.
5. Somebody who did not write it reviews it. What they find is fixed before the merge, small things too.
   The review gets a row in the [review log](REVIEW-LOG.md).

The home of the code is the [project's own Forgejo](https://git.tergelius.de/tylerstyle/matrix-rat).
GitHub is a mirror, and the place for [bug reports and
wishes](https://github.com/tylerstyle/matrix-rat/issues).

## The other pages

- [ARCHITECTURE.md](ARCHITECTURE.md): how the program fits together.
- [ADDING.md](ADDING.md): every place that a new command, window, setting or message to the worker
  needs, also those that nothing asks for.
- [TESTING.md](TESTING.md): how to prove that a change works.
- [DECISIONS.md](DECISIONS.md): why things are as they are, and what is not wanted.
- [SDK-WORKAROUNDS.md](SDK-WORKAROUNDS.md): where the Matrix library and the homeservers need care.
- [PLAN.md](PLAN.md): goals, releases, what comes next, known limits.
- [WEB-PHASE-2.md](WEB-PHASE-2.md) and [WEB-PHASE-3.md](WEB-PHASE-3.md): why the browser app is made the
  way it is.
- [REVIEW-LOG.md](REVIEW-LOG.md): every review since the first day.
- [AGENTS.md](../../AGENTS.md) and [web/AGENTS.md](../../web/AGENTS.md): the rules in short, for coding
  agents. They hold for people too.
