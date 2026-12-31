# Fuzzing matrix-rat

The engine reads a great deal that others wrote: message HTML and bodies, pictures, link
previews, push notifications, emoji packs, polls, addresses, the terminal's replies, the
lines of `serve`'s socket. The fuzzers here feed each of those readers random input, built
up from seeds, for as long as they are let, and stop at what breaks a rule the reader
keeps: a panic, nothing on screen that acts on the terminal, rows no wider than asked,
caps that hold, ids that read again as ids, an input that takes too long or too much
memory. One target, `app_events`, feeds the app itself: keys, clicks and window sizes, and
what every window keeps to after each of them.

This folder is a Cargo workspace of its own with its own `Cargo.lock`: libFuzzer and its
build never reach the app's build, its lock, `cargo deny` or `scripts/check.sh`. The
engine lets the fuzzers in through its `fuzzing` feature (`engine/src/fuzzing.rs`, one
function per target, holding the checks), which the app is never built with.

## Running

```sh
nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800'          # every target, 30 minutes each
nix-shell fuzz/shell.nix --run 'fuzz/run.sh rich_html 60'      # one target, a minute
nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800 --keep-going'   # collect every finding
nix-shell fuzz/shell.nix --run 'fuzz/nightly.sh 10800'         # every target side by side, three hours in all
```

Before a release every target runs for 30 minutes on the build machine. A finding is
copied into `regressions/<target>/`, and from then on the engine's tests replay it
(`engine/src/fuzz_regressions.rs`) and fail until it is fixed. A finding that cannot be
fixed at once is listed there in `OPEN`, with an ignored test of its own that says what it
is; the fix removes both.

`run.sh` exits with 1 when it found something new and with 3 when a run failed without a
case that fails again (killed from outside, a flag or build it could not run, a fault that
does not happen twice): such a run says nothing about the code, so look at its log in
`work/<target>.log`. What a run leaves in `artifacts/<target>/` is removed when that target
runs next. Its own tests (stand-ins for cargo and the targets, no Rust needed) run in the
gate: `python3 -I -B fuzz/test_run.py`. To look at one finding:

```sh
nix-shell fuzz/shell.nix --run 'cargo fuzz run --fuzz-dir fuzz --release --debug-assertions --sanitizer none <target> fuzz/regressions/<target>/<file>'
```

The build is nixpkgs' stable rustc with `--sanitizer none`: nixpkgs brings no sanitizer
runtimes, so there is no AddressSanitizer. Rust's own checks (bounds, slices on character
boundaries, overflow with `--debug-assertions`) and the targets' assertions find what is
found; an allocator in `src/lib.rs` refuses any single allocation over 512 MiB (a size
taken from the input unchecked), which `-malloc_limit_mb` cannot see without a sanitizer,
and `-rss_limit_mb=2048` bounds the rest.

## A night

`nightly.sh <seconds> [<at once>]` builds the targets once and runs them side by side, as
many as there are cores to spare or `<at once>`; where that is fewer than all, they take
turns and share the time. Each may take up to 2 GB of memory (`-rss_limit_mb`), so give
`<at once>` on a machine with little of it. The time is that of the fuzzing: the build comes
before it, and trying the found cases again after it. New cases land in
`regressions/<target>/` as with `run.sh`, and at the end there is a line for each target and
the list of what is new. Every case also stays in `artifacts/<target>/` until that target
runs next. It exits with 0 for a quiet night, 1 when something new was found, 3 when the
build or a run failed, 2 for a usage error. Nothing starts it by itself.

## The targets

| target | reads | input |
|---|---|---|
| `rich_html` | a message's HTML, as it came and as the SDK cleans it; coloured and wrapped at six widths | HTML |
| `rich_plain` | a plain body, its addresses made links | text |
| `text` | `sanitize`, `wrap`, `truncate`, `split_at_width`, `first_line`; widths against ratatui's | text |
| `format` | what is typed, made into a message (Markdown, commands, marks), the HTML read back | text, marks after NUL bytes |
| `images` | a picture's header for the browser (pictures & avatars, APNG/AVIF sequences), then decoded for a message, an emoji, the viewer or an avatar | selector byte, file |
| `picture_metadata` | a picture's metadata taken out before it is sent: cleaned twice the same, no longer than it was, no Exif but the orientation, no XMP or IPTC, nothing behind its end | file |
| `animation` | a GIF, WebP or APNG that moves, made into the frames a terminal with kitty's graphics protocol is sent, within small limits (12 frames, 1 MiB) | selector byte, file |
| `blurhash` | the blurred preview sent with a picture, decoded; one made of a picture | text, a NUL byte, width byte, RGBA pixels |
| `highlight` | a code block in one of 64 languages: its text unchanged | language byte, code |
| `syntax_pack` | the browser's syntax pack | bytes |
| `addresses` | room, user and event addresses, `geo:`, `mxc://`, preview addresses | text |
| `json` | link previews, push notifications, `serve`'s lines, an event's source, emoji packs | JSON |
| `events` | audio, location, image, sticker and poll content as the timeline shows it | JSON |
| `keys` | a key in the `[keys]` config | text |
| `edit_marks` | the mentions and emoji an edit starts with | HTML |
| `osc11` | the terminal's replies at start | bytes |
| `app_events` | the demo app with keys, clicks, scrolls, pastes, window sizes from 20x6 to 200x60, waits, everything the worker can say (`engine/src/app/samples.rs`) and what goes wrong in the open window (`put` in `engine/src/app/random/errors.rs`), drawn after each; the rules are in `engine/src/app/random.rs` | window, kind of app, size, then three bytes for each event |
| `webm_opus` | differential check of streaming `WebmOpusStream` vs whole-slice `remux_bounded` / salvage across arbitrary chunk splits | split header, WebM bytes |

`corpus/<target>/` holds the seeds (taken from the unit tests; those of `animation` are
written by `animation_seeds.py`); `regressions/<target>/` what was found. A new target needs its function in `engine/src/fuzzing.rs` (and its line
in `TARGETS`), `fuzz_targets/<target>.rs`, a `[[bin]]` in `Cargo.toml` and seeds; a test
checks that they agree.

### `app_events`

The same bytes are always the same run: the app goes by a clock of the run's own, finds no
programs, keeps its things in memory, and what it asks of the machine is dropped. After
every event the rules are checked (every click target is on the screen and in its window, what
has the focus can be seen, a window shows its way out, `Esc` leads home, a button that asks to
be pressed again stays where it is and its question can be read, a new recovery key is whole
or says that it is cut, a window shows the beginning of what went wrong, the palette opens).
What does not hold yet is in the table `KNOWN`
there, each with its shortest input: the rule is off for exactly that, and a test fails when
an entry holds after all, so that it is taken out. A rule that is broken and not fixed at once
goes into that table; a panic of the app goes into `OPEN`, as with the other targets.

The first byte is the number of the window that is open at the start, in `WINDOWS` in
`engine/src/app/random/windows.rs`. The numbers past the end of that list begin again at its first
window, and so change with every new one. Take the length of the list from such a number before you
keep a case; a test asks for it.

The steps of a case:

```sh
STEPS=1 RUN="$(od -An -v -tx1 fuzz/regressions/app_events/<file>)" \
  cargo test -p matrix-rat-engine --lib one_run_by_its_bytes -- --nocapture
```

With `STRICT=1` as well, it stops at what the table knows too: that shows the entry's frame.
The test `random_keys_clicks_and_sizes_break_no_window` plays a fixed set of such runs with
every build.
