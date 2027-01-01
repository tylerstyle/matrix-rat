# How to prove that a change works

Which tests there are, which to run for your change, and how to write one. All commands run in the
folder of the repository, inside `nix-shell` (see [README.md](README.md#build-and-run)). Paths to files
start at `engine/src/`.

## What to run when

| When | What |
|---|---|
| While you work | the tests of your file: `cargo test -p matrix-rat-engine --lib keywords` |
| Before you hand it in | `scripts/check.sh`, always |
| You changed something in `matrix/` | the [server tests](#against-a-homeserver) as well |
| You changed something in `web/`, or what the browser does | the [browser checks](#in-a-browser) as well |
| You changed a reader of foreign data | its [fuzz target](#fuzzing) for a few minutes |
| Before a release | everything here, the server tests and the worker's scenarios on both homeservers |

`scripts/check.sh` checks the lock files, the format and the dependencies (`cargo deny`, which needs the
network), runs clippy for the terminal and for wasm32, all tests that need no server, the tests of the
build tools, and a build. It does not touch your keyring or your screen. **The checks that run on the
server after a push leave the Rust tests out,** so nobody but you runs them before the review.

Then try it: `cargo run -- --demo` has made-up rooms, and the test homeserver below has real ones. A
test shows that the code does what you meant. Only looking shows whether that was right.

## A fix gets a test that fails without it

Write the test first and see it fail, or take the fix out once and run the test. A test that also passes
without the fix says nothing. Give it a name that is a sentence about what holds
(`the_report_scrolls_and_the_hint_and_the_button_stay`), so that whoever breaks it later knows what is
broken.

## Choose the smallest test that can fail

| What you changed | The test |
|---|---|
| A rule without screen or server | a plain unit test at the end of the file, or in a `tests.rs` beside it |
| A key, a click, a window | the demo app, driven by `App::on_event` |
| What the app does with an answer | the same, with the event given to `App::on_matrix` |
| What the worker asks and how it reads the answer | a stand-in for the homeserver |
| The order of things, encryption, a real sync | a server test |
| Something only a browser does | a check in `web/check/` |

**The demo app:** `App::demo()`, then keys through `on_event`, then look at `app` or draw into ratatui's
`TestBackend`. With `MatrixHandle::for_test()` the app has a worker that does nothing: you read the
commands it was sent and answer yourself. The tests of `app/doctor.rs` do all of this in little space.
Tests that look at the whole screen are in `ui/tests/`; the table at the top of `ui/tests.rs` says which
file is about what.

**The stand-in for the homeserver** is `fake::Server` in `matrix/spaces.rs`. You give it the answers.
The SDK really runs against it, so this also shows what the SDK makes of them.

**Time:** a test does not sleep to wait for something. Rules get the time as an argument, as in
`matrix/sync_retry.rs`. A whole app can go by a clock that the test moves (`time::given`).

## Tests that watch everything

These know every window, action, setting or event. Something new has to be added to their lists. Mostly
the compiler says so.

| File | What it holds to |
|---|---|
| `app/inventory.rs`, `app/inventory/` | every window has a way out by key and by tap and fits a phone, every action can be reached without `Ctrl`, `Alt` and `Esc` |
| `app/random.rs` | random keys, clicks and sizes: nothing panics, every click target is on the screen, `Esc` leads home, no message is drawn as it was before |
| `app/kept_rows.rs` | the rows of the messages, kept from frame to frame, are laid out again when a setting or anything else that they depend on changes; the frame for it comes by itself, and an app that nobody touches comes to rest |
| `app/fresh.rs`, `app/fresh/` | after a logout nothing of the session is left in the app |
| `app/samples.rs` | one of every event that a worker can send, for the others in this table |
| `app/tests.rs`, `modal/tests.rs` | nothing private in the `Debug` output |
| `app/decided.rs`, `pages.rs`, `app/worker_restart/every_request.rs`, and the files named `every_…` | nothing is forgotten about a new command, window or message: [ADDING.md](ADDING.md) says which test asks for what |

## Stored screens

A stored screen (`insta`) is a drawn frame in a `.snap` file beside the code, in a folder `snapshots/`.
If the frame changes, the test fails, shows the difference and leaves a `.snap.new`. To take the new
frames:

```sh
INSTA_UPDATE=always cargo test -p matrix-rat-engine --lib doctor
git diff -- '*.snap'
```

**Read every changed file before you commit it.** It is the only moment that anybody looks. Every kind of
window has one (`app/stored_screens.rs`). Store few besides, for how something looks. For what something
does, compare the one line or the one value.

Nothing of your computer may be in a frame: no time, no path, no version of a terminal. `doctor::sample`
shows how to give fixed facts instead.

The pictures in `docs/screenshots/` are made by a test, too. After a change of the looks:

```sh
cargo test write_screenshots -- --ignored
```

## Against a homeserver

A homeserver of your own runs on `127.0.0.1:6167`, with its data in `target/`:

```sh
scripts/dev-homeserver.sh                  # Continuwuity; or: scripts/dev-homeserver.sh tuwunel
```

In another terminal:

```sh
scripts/dev-homeserver-clean.sh            # makes alice, bob and their room, clears what earlier runs left
MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass \
  cargo test matrix:: -- --ignored --test-threads=1 --skip measure_
```

- For some of them give a part of their name in place of `matrix::`.
- They run one at a time: they share the accounts.
- Clean before each run. Hundreds of old devices make every encrypted message slow, and tests run out of
  time.
- **The two servers differ,** and the app is there for both. What each does differently is in
  [SDK-WORKAROUNDS.md](SDK-WORKAROUNDS.md#homeservers).
- For the login by QR code there are `scripts/dev-homeserver.sh tuwunel-oidc` and `continuwuity-oauth`.
  Those tests leave themselves out on a server without OAuth.
- **A room can open empty** right after a login with an account that has an ignore list, an empty one too
  (alice's, once a test had her ignore somebody and take it back): the SDK then clears its event cache of
  every room, now and then after it was filled. The app asks for older messages by itself. A test that
  waits for a message from before the login asks too. Start its worker with `spawn_that_asks_for_older`
  (`matrix/testing.rs`), or take `asks_for_older` (`matrix/rooms/tests.rs`) into its own loop.
- **The answer to a command and what the command changed come in either order,** and the change is
  often told only once. A test that waits for the answer and drops what comes meanwhile then waits for
  the change for nothing. Give such a command with `News` (`matrix/testing/news.rs`), which keeps what
  came since.
- Continuwuity now and then answers a sync with "pdu should have a shortstatehash", several times in a
  row. A test that waits for something then runs out of time. Run it again; any other failure has a
  cause that you look for.

A server test is `#[ignore = "needs a local homeserver"]` and stands with the code it tests. It makes
its own accounts: `matrix/testing.rs` has that, and the waiting for what the worker tells. To see what
the app does when the network or the server is in trouble, put the proxy of `matrix/chaos.rs` between
them: it answers the requests you name with an error, cuts the answer off, slows it down or never
finishes it.

## In a browser

First build the page, in `web/`:

```sh
nix-shell --run 'trunk build --release --cargo-profile web'
```

| Script | What it is for | Needs |
|---|---|---|
| `check/smoke.sh` | the page in a headless Chromium: drawing, touch, files, the service worker | nothing; the parts with a login need a homeserver and the page's address in `SMOKE_SESSION_URL` |
| `check/firefox.sh` | the main ways through the app in Firefox, with real key presses | a homeserver |
| `check/scenarios.sh` | the worker on the browser's storage, which keeps and drops other things than SQLite | a homeserver |

How to call each, and how to run a part of it, is in [web/AGENTS.md](../../web/AGENTS.md) and at the top
of the scripts. The rules of the web package without a page around them (keys, storage, the lock) are
plain tests: `cargo test -p matrix-rat-web`.

A phone's keyboard, zoom and home screen cannot be tested here. Try such a change on a phone.

## Fuzzing

Every reader of what others wrote has a fuzz target: message HTML, pictures, addresses, notifications
and more. One, `app_events`, plays random keys and events against the whole app.

```sh
nix-shell fuzz/shell.nix --run 'fuzz/run.sh rich_html 300'                # one target, five minutes
nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800 --keep-going'        # all, before a release
```

What it finds lands in `fuzz/regressions/<target>/`. `cargo test` plays these files again and fails
until each is fixed. Commit the file with the fix. The targets and how to look into a finding are in
[fuzz/README.md](../../fuzz/README.md).

## Speed and memory

| Command | What it does |
|---|---|
| `scripts/typing-latency.py target/release/matrix-rat` | the time from a key to its frame, in the demo |
| `scripts/measure.sh` | memory and CPU of a running matrix-rat |
| `MATRIX_RAT_MEASURE=1 cargo test --release measure -- --ignored --nocapture --test-threads=1` | the cost of single parts; these print numbers and check little. The one in `matrix/search_history/tests/measure.rs` needs a homeserver. |

Measure before and after your change on the same computer. The numbers of another one say nothing.

## Keep away from the person at the computer

A test runs on somebody's desktop. It must not reach their keyring, message bus or display. One that
needs a message bus starts its own with `testbus.rs`. Files go into a temporary folder and are removed.
