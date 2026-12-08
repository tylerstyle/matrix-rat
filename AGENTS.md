# AGENTS.md — `matrix-rat`

`matrix-rat` is a mouse-friendly, keyboard-first, themeable Matrix terminal client (Ratatui + `matrix-sdk`, Rust 2024 edition, MSRV 1.99, Apache-2.0). It also provides an agent daemon (`matrix-rat serve`) and per-room MCP server (`matrix-rat mcp`).

## Structure
- `Cargo.toml`, `src/main.rs` — the Cargo workspace and the package `matrix-rat`: the terminal app's command line
- `engine/` — the package `matrix-rat-engine` (library `matrix_rat_engine`): Rust TUI, Matrix client, audio/media, and `engine/src/agent/` (`serve`, `mcp`, `send`/`read`/`listen`)
- `web/` — the package `matrix-rat-web`: the browser's page around the engine (ratzilla's DOM grid, `index.html`, `Trunk.toml`; build with `web/shell.nix`: `trunk build --release --cargo-profile web`). Not a default member: `cargo build` at the root builds only the terminal app and the engine
- `docs/` — Design docs (`PLAN.md`, `REVIEW-LOG.md`, `reviews/`, `screenshots/`)
- `scripts/check.sh` — Milestone gate (`fmt`, `deny`, `clippy`, `test`, `build`)
- `default.nix`, `shell.nix` — Nix package & matching Rust toolchain dev shell

## Build & Verification
Run inside `nix-shell` so `rustc`, `clippy`, and `rustfmt` match:
```bash
nix-shell --run scripts/check.sh
# Or individually inside nix-shell:
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings  # the engine and its shell for the browser (docs/WEB-PHASE-2.md)
cargo deny --all-features --workspace check  # every crate as a root, the browser's too (as CI)
# Server-backed ignored tests — run against BOTH Continuwuity and Tuwunel before each release:
#   scripts/dev-homeserver.sh              # Continuwuity (default; data in target/dev-homeserver)
#   scripts/dev-homeserver.sh tuwunel      # Tuwunel (data in target/dev-homeserver-tuwunel)
#   scripts/dev-homeserver.sh tuwunel-2.1  # Tuwunel 2.1 from nixos-26.11 (data in target/dev-homeserver-tuwunel-2.1)
# Clean stale test devices/rooms between runs with `scripts/dev-homeserver-clean.sh`, then run:
MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass \
  cargo test matrix:: -- --ignored --test-threads=1 --skip measure_
```

## Key Rules & Safety
- **Exact `matrix-sdk` pin**: `matrix-sdk` and `matrix-sdk-base` are pinned (`=0.20.0`, with `matrix-sdk-ui`) because minor releases break APIs; do not loosen carelessly.
- **No blocking calls in async code**: Respect `clippy.toml` bans on blocking calls without justification.
- **No concurrent profile sharing**: Interactive `matrix-rat` and `matrix-rat serve` cannot share the same `--profile` simultaneously; stop `serve` before opening that profile interactively.
- **Privacy & security**: Never log message content, secrets, IDs, paths, or raw error text in logs/`Debug` output. Never use `--allow-unverified` in agent MCP configs and never bind agents to direct chats.
- **Tags**: Never move a published tag; ship fixes as a new point release.

## Compact Instructions
When compacting, always preserve: current release/milestone state, `scripts/check.sh` results, active worktrees/branches, open review items, and pending decisions.
