#!/usr/bin/env bash
# Everything a milestone must pass before review. Needs cargo, rustfmt and clippy from
# the same Rust release; `nix-shell --run scripts/check.sh` provides them.
set -euo pipefail
cd "$(dirname "$0")/.."
# Cargo.lock agrees with every manifest, as checks.yml's `--locked` clippy and release.yml's
# `cargo fetch --locked` need (in 1.7 a dependency reached web/Cargo.toml without its line in
# the lock, and nothing here noticed). First: cargo deny, trunk and every cargo command
# without --locked would write the missing lines and hide it.
cargo metadata --locked --format-version 1 >/dev/null
# fuzz/ has its own workspace and Cargo.lock, so check it here too before a release's fuzzing hits it.
cargo metadata --manifest-path fuzz/Cargo.toml --locked --format-version 1 >/dev/null
# Every crate of the workspace (Cargo.toml): the app, its engine and the browser's shell
# (natively, the web crate's pure modules and their tests).
cargo fmt --all --check
# The dependencies held to deny.toml, with the same flags as checks.yml on every push: a
# new advisory (RUSTSEC) is caught here, before a release, not only by CI after the push;
# early, as it takes seconds. It reads the advisory database from the network.
cargo deny --all-features --workspace check
cargo clippy --workspace --all-targets -- -D warnings  # clippy.toml: no blocking calls without a reason
# The engine and the browser's shell (web/) build and pass clippy for the browser too
# (docs/developers/WEB-PHASE-2.md): their libraries only, the command line is the terminal's.
# nixpkgs' rustc has the browser's standard library, and clippy needs no linker.
# `-D warnings` after `--` leaves RUSTFLAGS alone so dependencies are not rebuilt.
# Its clippy.toml (scripts/wasm32/) adds the ban on std's clocks, which panic there, and that on
# adding a listener of the page anywhere but in web/src/listener.rs.
CLIPPY_CONF_DIR="$PWD/scripts/wasm32" \
  cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings
# What is in no build of the app, so that a change does not stop it from compiling unseen: the
# worker's scenarios for a real browser (web/check/scenarios.sh), the measuring of pictures
# (web/check/bench-pictures.sh) and the panic on purpose (web/check/crash-panic.sh).
CLIPPY_CONF_DIR="$PWD/scripts/wasm32" \
  cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web \
  --features worker-scenarios,bench-pictures,test-crash-hook --lib --example worker_scenarios \
  -- -D warnings
# The links in the comments lead somewhere. When a thing moves to another file nothing else tells
# that a comment still names its old place. A thing that is built for the tests only, or for the
# browser only, cannot be linked here: it is named in plain backticks.
RUSTDOCFLAGS="-D warnings" cargo doc -p matrix-rat -p matrix-rat-engine -p matrix-rat-web --no-deps \
  --document-private-items
cargo test --workspace  # server-backed tests are extra — run against BOTH Continuwuity (`scripts/dev-homeserver.sh`) and Tuwunel (`scripts/dev-homeserver.sh tuwunel`) before each release: cargo test matrix:: -- --ignored --test-threads=1 --skip measure_
# Patched crates live outside `[workspace.members]`, so `--workspace` skips their own tests.
cargo test -p ruma-html
sh scripts/test-tools.sh
# Once more with the older Node and Python of the images that the repository's workflows run them in:
# what is newer than those is found here, and not after the push. Fetched ready built, never built.
if command -v nix-build >/dev/null; then
  image_tools() { nix-build --no-out-link --max-jobs 0 --builders '' -A "$1" scripts/image-tools.nix; }
  tools=$(image_tools checks)
  PATH="$(printf '%s/bin:' $tools)$PATH" \
    sh -c 'echo "the tool tests with Node $(node --version) and $(python3 --version)"; exec sh scripts/test-tools.sh'
  python=$(image_tools binaries)/bin/python3
  echo "the tests of release.py with $("$python" --version)"
  "$python" -I -B .forgejo/test_release.py
else
  echo "left out: the tool tests with the Node and Python of the repository's checks (no nix here)" >&2
fi
cargo build  # keep target/debug/matrix-rat current for manual runs
