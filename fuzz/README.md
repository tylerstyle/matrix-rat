# Fuzzing matrix-rat

The engine reads a great deal that others wrote: message HTML and bodies, pictures, link
previews, push notifications, emoji packs, polls, addresses, the terminal's replies, the
lines of `serve`'s socket. The fuzzers here feed each of those readers random input, built
up from seeds, for as long as they are let, and stop at what breaks a rule the reader
keeps: a panic, nothing on screen that acts on the terminal, rows no wider than asked,
caps that hold, ids that read again as ids, an input that takes too long or too much
memory.

This folder is a Cargo workspace of its own with its own `Cargo.lock`: libFuzzer and its
build never reach the app's build, its lock, `cargo deny` or `scripts/check.sh`. The
engine lets the fuzzers in through its `fuzzing` feature (`engine/src/fuzzing.rs`, one
function per target, holding the checks), which the app is never built with.

## Running

```sh
nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800'          # every target, 30 minutes each
nix-shell fuzz/shell.nix --run 'fuzz/run.sh rich_html 60'      # one target, a minute
nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800 --keep-going'   # collect every finding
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
| `webm_opus` | differential check of streaming `WebmOpusStream` vs whole-slice `remux_bounded` / salvage across arbitrary chunk splits | split header, WebM bytes |

`corpus/<target>/` holds the seeds (taken from the unit tests; those of `animation` are
written by `animation_seeds.py`); `regressions/<target>/` what was found. A new target needs its function in `engine/src/fuzzing.rs` (and its line
in `TARGETS`), `fuzz_targets/<target>.rs`, a `[[bin]]` in `Cargo.toml` and seeds; a test
checks that they agree.
