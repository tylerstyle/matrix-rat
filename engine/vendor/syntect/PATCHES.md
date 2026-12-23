# Local patches to vendored `syntect` (5.3.0)

Vendored from the crates.io release 5.3.0 (`https://github.com/trishume/syntect`, commit
`e4670846ecf16d8832db6c43d531bec466214e27`): `src/`, `LICENSE.txt` and `assets/default_newlines.packdump`.
Its own tests and our lints are switched off in its `Cargo.toml` (as a path dependency it is a member of the
workspace); what it is patched for is tested in `engine/src/highlight.rs` and by the fuzzers' cases
(`fuzz/regressions/highlight/`).

**Drop all of this** when a release after 5.3.0 has `ParseState::parse_line_with_timeout` (upstream #708) and the loop
fixes (#706, #725; on upstream's main branch since December 2026): go back to the crates.io version, use upstream's
function in `highlight.rs`, and point `web/tools/post_build.py` at the registry again.

## 1. No endless loop on a line, and a time limit within a line
- **File:** `src/parsing/parser.rs` (marked `matrix-rat:`)
- **What:** After 250 matches in a row that did not move the parser on, it goes on by one character, as it already did
  for a push followed by a pop. `parse_line_until` asks a closure after every match whether time is up, and returns
  `ParsingError::TimeLimitExceeded`; `parse_line` is the same without a limit.
- **Why:** A line of about 35 characters in a `scala` code block kept `parse_line` going forever, and with it the
  thread that draws the app: anyone in a room could freeze it with one message.

## 2. Less in the package
- **Files:** `Cargo.toml`, `src/dumps.rs`, `assets/`
- **What:** Only the features used here and their dependencies (no `html`, `onig`, `plist`, `yaml`, themes); no
  development dependencies, benches or examples; `load_defaults_nonewlines` and the second copy of the grammars it
  loads are gone.
- **Why:** Nothing here uses them, and cargo writes even the optional dependencies of a copy into `Cargo.lock`.
