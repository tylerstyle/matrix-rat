# For developers

How to build and test matrix-rat, where things are in the code, and how a change goes in.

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

The result is in `web/dist/`: static files, for a web server with https. No other page with scripts may share
their origin ([why](WEB-PHASE-2.md#7-risks)).

## Test

```sh
nix-shell --run scripts/check.sh
```

This is the gate that every change passes: formatting, the dependencies (`cargo deny`), clippy with
warnings as errors, for the terminal and for wasm32, all unit tests, the tests of the build tools, and a
build. It needs no homeserver and touches neither your keyring nor your display.

**Against a homeserver.** What concerns the Matrix worker is tested against a real one, thrown away
afterwards:

```sh
scripts/dev-homeserver.sh             # Continuwuity on 127.0.0.1:6167; or: dev-homeserver.sh tuwunel
scripts/dev-homeserver-clean.sh       # makes the test accounts, clears what earlier runs left
MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass \
  cargo test matrix:: -- --ignored --test-threads=1 --skip measure_
```

**In a browser.** `web/check/smoke.sh` drives the built page in headless Chromium, `web/check/firefox.sh`
in Firefox, and `web/check/scenarios.sh` the worker on the browser's own storage. The commands are in
[web/AGENTS.md](../../web/AGENTS.md).

**More:**

| Command | What it does |
|---|---|
| `cargo test write_screenshots -- --ignored` | Makes the pictures in `docs/screenshots/` anew, after a change of the looks |
| `nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800'` | The fuzzers, 30 minutes each ([fuzz/README.md](../../fuzz/README.md)) |
| `scripts/typing-latency.py target/release/matrix-rat` | The time from a key to the frame, in the demo (`--help`) |
| `scripts/measure.sh` | Memory and CPU of a running matrix-rat, from `/proc` |

Screens are compared with stored snapshots (`insta`). After a change of the looks, read every changed
`.snap` file before you accept it.

## Look into a crash

The crash note holds the version and build, the system, the time and the place in the code, and no more.
The panic's own message and the backtrace are not shown, even with `RUST_BACKTRACE=1`. To see them on your
own machine, set both:

```sh
MATRIX_RAT_RAW_PANIC=1 RUST_BACKTRACE=1 matrix-rat
```

**What this prints is private:** the raw message can hold message text, ids and paths. It goes to the
terminal's error output, not into the crash note. Leave the variable unset in normal use, and read the
output before you pass it on.

## Where things are

The workspace has three packages: `matrix-rat` (`src/main.rs`, the command line), `matrix-rat-engine`
(`engine/`, nearly everything) and `matrix-rat-web` (`web/`, the page around the engine). The table
leaves out `engine/src/` in front of the engine's files.

| What | Where |
|---|---|
| The app's state and what happens on a key or click | `app.rs`, `app/` (a file per feature) |
| What a user can do, and its keys, menus and palette entries | `action.rs`, with a row for each action in `action/table.rs`; `keymap.rs`, `menu.rs`, `palette.rs` |
| Drawing, and what a click hits | `ui/`, `ui/timeline.rs` for the messages, `ui/hit.rs` |
| Windows and text fields | `modal.rs`, `lineedit.rs` |
| Message text | `rich.rs` (received HTML), `format.rs` (typed Markdown), `highlight.rs` (code), `complete.rs` |
| Pictures, sound, video | `images.rs`, `audio.rs`, `movie.rs`, `transcode.rs`, `matrix/media.rs` |
| The Matrix worker | `matrix/mod.rs` (the session's loop), and beside it `rooms.rs`, `manage.rs`, `session.rs`, `verify.rs`, `search.rs`, `notify.rs` and others |
| Agents and scripts | `agent/` (`serve`, `mcp`, `send`, `read`, `listen`) |
| Settings, themes | `config.rs`, `theme.rs`; `themes/` and `contrib/themes/` at the root |
| The desktop | `notify.rs`, `portal.rs` (light and dark), `focus.rs`, `clipboard.rs`, `editor.rs` |
| The terminal's side of the app | `shell/terminal.rs` |
| Notifications of the closed browser app | `push.rs`, `matrix/push.rs`, `push/gateway/`, `web/sw.js` |
| What differs in the browser | `platform.rs`, `rt.rs`, `keybar.rs`, `matrix/auth/` |
| The page | `web/src/`, `web/index.html`, `web/sw.js`; `web/tools/` for the build, `web/check/` for the tests |
| Patched copies of other crates | `engine/vendor/`, `web/vendor/`, each with a `PATCHES.md` |

The app's state lives on the interface's thread, which never calls the SDK. The worker owns the SDK, and
the two talk through `MatrixCmd` and `MatrixEvent`. The rules that hold everywhere are in
[PLAN.md, section 3](PLAN.md#3-how-it-is-built). Three of them matter for every change:

- One way in: whatever a user can do is an `Action`, behind keys, mouse, menus and palette alike.
- Nothing private in logs or debug output.
- Whatever comes from the network is hostile: bound it, clean it, give it a time limit.

## How a change goes in

1. A branch for one piece of work, with a test for every behaviour. A fix gets a test that fails without it.
2. Documentation for users is part of the change: what they can do now, the keys, the settings.
3. `scripts/check.sh` passes, and the server tests too if the worker is touched.
4. Somebody who did not write it reviews it. In this project two AI agents do the work, and each reviews
   the other's; findings are fixed before the merge. Every review has a row in the
   [review log](REVIEW-LOG.md).
5. A release goes out from a tag, which is never moved. What comes before it is in
   [PLAN.md, section 4](PLAN.md#4-how-the-work-is-done).

Bug reports and wishes are welcome in the [issues on GitHub](https://github.com/tylerstyle/matrix-rat/issues).

## The other pages here

- [PLAN.md](PLAN.md): what matrix-rat is for, its releases, how it is built, decisions, what comes next,
  known limits.
- [WEB-PHASE-2.md](WEB-PHASE-2.md) and [WEB-PHASE-3.md](WEB-PHASE-3.md): why the browser app is made the way
  it is.
- [REVIEW-LOG.md](REVIEW-LOG.md): every review since the first day.
- [AGENTS.md](../../AGENTS.md) and [web/AGENTS.md](../../web/AGENTS.md): the short rules for coding agents.
