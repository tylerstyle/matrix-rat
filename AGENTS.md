# AGENTS.md — `matrix-rat`

`matrix-rat` is a mouse-friendly, keyboard-first, themeable Matrix terminal client (Ratatui + `matrix-sdk`, Rust 2024 edition, MSRV 1.99, Apache-2.0). It also provides an agent daemon (`matrix-rat serve`), a per-room MCP server (`matrix-rat mcp`), and a browser app (`web/`).

## Structure
- `Cargo.toml`, `src/main.rs` — Cargo workspace and the `matrix-rat` terminal CLI
- `engine/` — `matrix-rat-engine`: TUI, Matrix worker, audio/media, and `engine/src/agent/` (`serve`, `mcp`, `send`/`read`/`listen`)
- `web/` — `matrix-rat-web`: browser shell around the engine (see `web/AGENTS.md` for browser rules; not a default workspace member)
- `docs/` — Pages for users, `screenshots/`; `docs/developers/` (`README.md` to start, `ARCHITECTURE.md`, `ADDING.md` for the places a new command, window, setting or worker message needs, `TESTING.md`, `DECISIONS.md`, `SDK-WORKAROUNDS.md`, `PLAN.md` for releases & what comes next, `REVIEW-LOG.md`, the browser app's design notes); `docs/releases/` (notes of released versions; those of the next one start in `docs/`, where `.forgejo/release.py` looks)
- `scripts/check.sh` — Milestone gate (`Cargo.lock` up to date, `fmt`, `deny`, `clippy` native + wasm32, `test`, tool tests, those again with the Node and Python of the workflows' images (`scripts/image-tools.nix`), `build`)
- `default.nix`, `shell.nix` — Nix package & matching Rust toolchain dev shell

## Architecture & Invariants (see `docs/developers/ARCHITECTURE.md`)
- **Strict UI / worker split**: UI thread (`engine/src/app*.rs`, `ui/*.rs`) owns all state and never calls `matrix-sdk`; the tokio worker (`engine/src/matrix/*.rs`) owns the SDK. Talk only via `MatrixCmd` / `MatrixEvent` with request IDs or generations dropping stale replies. Keep worker command handlers small (spawn or box heavy work).
- **One way in**: Keys, mouse clicks (`HitMap` in `ui/hit.rs`), menus, palette entries, and slash commands resolve to the same `Action` (`action.rs`; a new one gets a row in `action/table.rs`, whose head says what else it needs). Omit or grey actions the user lacks rights for, with the reason.
- **Hostile network input**: Bound all counts and lengths, sanitise untrusted text for the terminal (`text.rs`), validate addresses, and keep time/size budgets on remote media and work.
- **Popups work at 80×24**: Popups scroll and keep their hint line.

## Build & Verification
Run inside `nix-shell` so `rustc`, `clippy`, and `rustfmt` match:
```bash
nix-shell --run scripts/check.sh
# Or individually inside nix-shell:
cargo metadata --locked --format-version 1 >/dev/null  # Cargo.lock matches every manifest
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
CLIPPY_CONF_DIR=scripts/wasm32 cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings  # + the browser's own bans (std's clocks, listeners past web/src/listener.rs)
cargo deny --all-features --workspace check
# Server-backed ignored tests — run against Continuwuity and Tuwunel 2.1 before each release:
#   scripts/dev-homeserver.sh              # Continuwuity (default; data in target/dev-homeserver)
#   scripts/dev-homeserver.sh tuwunel      # Tuwunel 2.1 from host nixpkgs (`tuwunel-2.1` alias; data in target/dev-homeserver-tuwunel-2.1)
#   scripts/dev-homeserver.sh tuwunel-oidc # Tuwunel 2.1 with its own OAuth server, for the login by QR code (the tests in `matrix::grant::on_a_server`, which skip themselves on a server without OAuth)
#   scripts/dev-homeserver.sh continuwuity-oauth # Continuwuity with its OAuth server at a reachable address, for the same tests
# Clean stale test devices/rooms between runs with `scripts/dev-homeserver-clean.sh`, then run:
MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass \
  cargo test matrix:: -- --ignored --test-threads=1 --skip measure_
```
**The browser app in Firefox before each release**: `web/check/firefox.sh` against the test homeserver, all parts (see `web/AGENTS.md`).

**The worker in a real browser before each release**: `web/check/scenarios.sh` against both test homeservers (see `web/AGENTS.md`).

**Fuzzing before each release** (`fuzz/`, its own workspace and `Cargo.lock`, outside the gate; see `fuzz/README.md`):
every target runs 30 minutes on the build machine with `nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800 --keep-going'`.
New findings land in `fuzz/regressions/<target>/`, which `cargo test` replays (`engine/src/fuzz_regressions.rs`) and
fails on until each is fixed (or listed in its `OPEN` with an ignored test naming the finding).

## Key Rules & Safety
- **Exact `matrix-sdk` pins**: `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base`, and `matrix-sdk-indexeddb` are pinned (`=0.21.0`) because minor releases break APIs; do not loosen carelessly.
- **No blocking calls in async/UI code**: Respect `clippy.toml` bans (including `Room::display_name`); justify rare exceptions with `#[expect(..., reason = "...")]`.
- **No half-polled SDK streams**: A stream or future of the SDK that reads the store is polled by a task of its own, never kept half polled in a `select!` while another branch awaits: it keeps the store's few connections and locks, and everything that wants them waits for good (see `Changes` in `engine/src/matrix/identity.rs`).
- **No concurrent profile sharing**: Interactive `matrix-rat` and `matrix-rat serve` cannot share `--profile` simultaneously; stop `serve` before opening that profile interactively.
- **Privacy & security**: Never log message content, typed text, secrets, IDs, paths, addresses, keywords, or raw SDK/server error text in logs or `Debug` output (use `logsafe.rs`, hand-written `Debug`, and extend the privacy tests). Never use `--allow-unverified` in agent MCP configs and never bind agents to direct chats.
- **Fix findings before release**: Every verified review finding (including lows) and unexplained test failure gets fixed before merge or release. Every bug fix gets a test that fails without it.
- **Upstream `matrix-rust-sdk` policy**: Do not submit AI-written code, text, or reviews to `matrix-rust-sdk`. Work around SDK bugs locally, and check upstream issues, PRs, and `main` before drafting any issue.
- **Forgejo is home; immutable tags**: `git.tergelius.de` is the canonical repository and release CI; GitHub is a mirror (issues and releases). Never push directly to the GitHub remote, and never move or delete a published tag (ship fixes as a new point release).

## Compact Instructions
When compacting, always preserve: current release/milestone state, `scripts/check.sh` results, active worktrees/branches, open review items, and pending decisions.
