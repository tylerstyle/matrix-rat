# AGENTS.md — `web/` (`matrix-rat-web`)

Browser shell around `matrix-rat-engine`, compiled to `wasm32-unknown-unknown` with `trunk` and served as static files (`web/shell.nix`).

## Build & Checks
- **Wasm clippy** (part of `scripts/check.sh`):
  `CLIPPY_CONF_DIR=scripts/wasm32 cargo clippy --target wasm32-unknown-unknown -p matrix-rat-engine -p matrix-rat-web --lib -- -D warnings`
  (`scripts/wasm32/clippy.toml` is the workspace's clippy.toml plus a ban on `std::time::Instant::now`,
  `SystemTime::now` and both types' `elapsed`, which panic in the browser (use `crate::time`), and on
  `addEventListener` outside `web/src/listener.rs`).
- **Pure native tests** (`rlib` crate type; DOM code is gated behind `cfg(target_family = "wasm")`):
  `cargo test -p matrix-rat-web`
- **Build tool & pin checks**: `scripts/check.sh` runs the tools' tests (`scripts/test-tools.sh`; of this folder `web/tools/test_tools.py`, `test_check_modules.py` and `test_absent_words.py`: a word that a check wants to be absent has to stand somewhere else too); `.forgejo/workflows/release.yml` runs `python3 -I -B web/tools/check_versions.py` against the shell's pinned versions.
- **Release bundle**: inside `web/shell.nix`:
  `cd web && trunk build --release --cargo-profile web`
- **Headless Chromium suite**: `web/check/smoke.sh` (`SMOKE_ONLY=<part>` for one part). `web/check/smoke.mjs` lists the parts in their order; each is a function in a file of `web/check/smoke/`, and `smoke/driver/` holds what they drive the browser with (after an edit, `python3 -I -B web/tools/test_check_modules.py` says in seconds whether they would still start: syntax, imports, nothing that runs at import). Full runs (without `SMOKE_ONLY` or custom `SMOKE_DIST`) automatically build `--features test-crash-hook` into a temporary directory and run `check/crash-panic.sh` at the end (`SMOKE_SKIP_CRASH_HOOK=1` skips it); `SMOKE_ONLY=crash-note-panic` does only that build and run, and has to be asked for alone.
- **Round in Firefox** (`web/check/firefox.sh`, before each release and for changes to keys, mouse, clipboard, media, tabs or
  storage): the main flows of a built page in playwright's Firefox, from outside, against a test homeserver
  (`scripts/dev-homeserver.sh`). Inside `web/`, after the release bundle:
  `nix-shell check/firefox.nix --run 'check/firefox.sh dist 6167'` (`--only <part,part>` for some parts, listed in the script;
  `--browser chromium` runs the same checks in Chromium, to tell the app from the browser). `check/firefox.nix` takes playwright
  and its browsers from the same nixpkgs as everything else, plus ffmpeg, a screen that nobody sees with real key presses, and a
  silent sound server. Exit code 1 if a check failed; accounts are made for the run and deactivated at its end.
- **The worker's scenarios in a real browser** (`web/check/scenarios.sh`, before each release against Continuwuity and Tuwunel,
  and for changes to what the worker keeps): the engine's Matrix worker, driven by `MatrixCmd` and `MatrixEvent`
  (`engine/src/worker_scenarios.rs`) in headless Chromium, on IndexedDB, against a test homeserver. For what the browser's stores
  do differently from SQLite, which the server tests run on. Inside `web/`: `nix-shell --run 'check/scenarios.sh 6167 --rounds 5'`
  (`--only <name,name>` for some). Played are: a room joined while others write in it, an answer, a picture and a text sent in
  one go, a message written during an outage, and a login after somebody else's logout. Each round has a browser and two
  accounts of its own, which are gone afterwards. The feature `worker-scenarios` is for this alone, is no part of the page's
  build, and `tools/check_dist.py` rejects a page with it. A scenario that needs neither a cut connection nor a look at the
  browser's storage is written once and is a server test, too.
- **Opt-in real-Wasm panic smoke** (`test-crash-hook`, disabled in normal builds and rejected by `tools/check_dist.py`):
  - `scripts/check.sh` looks that it compiles, together with `bench-pictures` and `worker-scenarios`.
  - Standalone build & run (from `web/` inside `web/shell.nix`, into its own `dist-crash/`):
    `trunk build --release --cargo-profile web --locked --features test-crash-hook --dist dist-crash && check/crash-panic.sh`

## Hard Browser Rules
- **Exact tool & crate pins**: `wasm-bindgen` in `Cargo.lock`, `web/Cargo.toml` (`=0.2.130`), `web/Trunk.toml`, `web/shell.nix`, and `.forgejo/workflows/release.yml` must match exactly (checked by `check_versions.py`), as must `wasm_opt`.
- **Strict Content Security Policy & origin hygiene**: No `'unsafe-inline'` scripts or `style` attributes, no framing, and nothing loaded from third-party origins. `web/tools/post_build.py` extracts Trunk's module loader and updates `sw.js` and `manifest.webmanifest`. Never proxy a real user account through `Trunk.toml`'s dev proxy.
- **Vendored `ratzilla`**: `web/vendor/ratzilla/` is locally patched (DOM grid with CSSOM diffing; upstream's WebGL2 and canvas backends are cut; see `PATCHES.md`). Check its unit/doc tests if touching it.
- **Phone / iOS WebKit memory caps**: The app's (wasm) memory never shrinks, so large files pass it in pieces. A file to save or play is decrypted in pieces of 512 KiB that wait in `Blob`s without a type; only when all came and the SHA-256 of an encrypted one fitted are they put together, and only `matrix/media/pieces.rs` can do it (`Checked`, then `files::HeldDownload`, let go of on logout and stop). The finished `Blob` gets its type from the app's own rules, never from the sender. Pictures, sounds and forwarded files are still held whole. Respect the browser caps (100 MiB send on touch screens and desktop alike, or the server's `m.upload.size` where smaller; files over 20 MB (`BIG_FILE`) and any additional files that spill past the 20 MB cumulative in-memory batch budget are never held whole but read, encrypted and uploaded in slices around the send queue one at a time in pick order, `matrix/big_upload.rs`; 100 MB download/video on touch screens / 250 MB on desktop; shared 128 MiB browser download byte budget) and keep uploads > 1 MiB out of the SDK's encrypted IndexedDB media store (`LeanMediaStore`; 50 MiB / 8 MiB / 14 d retention policy; zero unencrypted media at rest).
- **Audio, video & Safari quirks**:
  - Release media elements, object URLs, canvases, and listeners on every exit path.
  - Lock-screen / Media Session metadata never exposes sender names, rooms, or file names (only generic `"Voice message"` / `"Audio"` / `"Video"` by `"matrix-rat"`).
  - Voice `getUserMedia` passes call-processing flags as plain `false` booleans (never `{ exact: false }`), encoding Opus at 64 kbit/s.
- **Listeners**: added with `listener::on`, `on_active` (not passive) or, if it is taken off again, `Listener`, which log one that
  the browser refuses. `listen::install` calls its parts in an order that matters (it says why); a new listener that is there from
  the start goes into the list in `web/check/smoke/listeners.mjs` too (the part `listeners`), which finds one that is there twice.
- **Trunk watch-ignore**: Every entry in `web/Trunk.toml` `[watch].ignore` must exist in a fresh checkout (`trunk 0.21` refuses to start otherwise).
