#!/usr/bin/env bash
# Everything a milestone must pass before review. Needs cargo, rustfmt and clippy from
# the same Rust release; `nix-shell --run scripts/check.sh` provides them.
set -euo pipefail
cd "$(dirname "$0")/.."
# Every crate of the workspace (Cargo.toml): the app, its engine and the browser's shell
# (natively, the web crate's pure modules and their tests).
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings  # clippy.toml: no blocking calls without a reason
# The engine and the browser's shell (web/) build and pass clippy for the browser too
# (docs/WEB-PHASE-2.md): their libraries only, the command line is the terminal's.
# nixpkgs' rustc has the browser's standard library, and clippy needs no linker.
# `-D warnings` after `--` leaves RUSTFLAGS alone so dependencies are not rebuilt.
cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings
cargo test --workspace  # the server-backed tests are extra: cargo test -- --ignored --test-threads=1
python3 -I -B web/tools/test_tools.py
python3 -I -B .forgejo/test_release.py
cargo build  # keep target/debug/matrix-rat current for manual runs
