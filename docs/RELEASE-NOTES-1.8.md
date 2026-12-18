# matrix-rat 1.8.0

A release for safety and everyday polish. Both apps keep your encryption keys, unsent
messages, and session intact across crashes, failed starts, hung network drives, and busy
phones; background services and untrusted input are hardened throughout; the 1.7.0
terminal typing stutter is fixed; and everyday reading and replying get dates beside older
messages, picture-viewer stepping, a much faster emoji picker, and proper blank lines in
formatted messages.

## Before you upgrade

- **Terminal app & profile format mark:** `matrix-sdk` stays pinned at `=0.20.0`, so
  1.8.0 reads and writes existing 1.7.0 profiles without migrating stores, and going back
  to 1.7.0 with the same profile works. After a good open, 1.8.0 writes a small `format`
  mark beside `session.json` (`mr.format` in browser `localStorage`) naming the profile
  format (`1`, since `1.8.0`). Future incompatible releases will bump that mark so an
  older matrix-rat stops cleanly without opening or altering the profile and tells you
  which version to use (and `serve` exits `78`).
- **Settings, keys, and actions:** One new setting: `date_style` (also **Date style** in
  Settings and the command palette; defaults to `"day-month"`, which adds the date next to
  the time on messages from earlier days; set `"off"` to keep the old time-only layout). No
  existing setting or keybinding is removed or renamed. Three context-only actions appear
  when relevant (not bindable): **Try again** on the login screen, **View last crash note**,
  and **Restart connection** in the command palette.
- **Browser app & hosting:** Minimum browser versions are unchanged (Safari 16.4 /
  iOS 16.4, Chrome or Edge 91, Firefox 89 or later). Existing 1.7.0 browser sessions and
  encrypted stores open as left. No change to the page's Content Security Policy or hosted
  file set.
- **For `serve` and `push-gateway` operators:** `matrix-rat serve` now exits `75` for
  transient startup problems (a keyring that is locked, unreachable, or not ready yet with
  `secret_store = "keyring"` or `"auto"`, or a temporarily unreadable session or store) and
  `78` only when a person has to act (no login, ended or damaged session, missing or empty
  key database, or a profile last used by a newer matrix-rat). Systemd units using
  `Restart=on-failure` with `RestartPreventExitStatus=78` retry automatically after boot.
  `push-gateway` now also shuts down cleanly on `SIGHUP` (in addition to `SIGTERM` and
  `Ctrl-C`).
- **For packagers:** No new crates are added and no existing crate changes version
  (`Cargo.lock` only promotes `hyper` 1.13.1 and `hyper-util` 0.1.22, already in tree via
  `axum`, to direct dependencies of `matrix-rat-engine`). `matrix-sdk`, `matrix-sdk-ui`,
  `matrix-sdk-base`, and `matrix-sdk-indexeddb` stay pinned at `=0.20.0`, and
  `wasm-bindgen` stays at `=0.2.130`. `Cargo.toml` excludes the new standalone `fuzz/`
  workspace; `matrix-rat-engine` adds an opt-in `fuzzing` feature and two `web-sys`
  features (`IdbDatabase`, `IdbTransaction`); `matrix-rat-web` adds an opt-in
  `test-crash-hook` feature and six `web-sys` features (`AbortController`, `AbortSignal`,
  `BroadcastChannel`, `FocusOptions`, `ServiceWorkerState`, `StorageEvent`). `default.nix`
  is unchanged.

## What you notice

- **Dates beside message times.** Messages from earlier days (including yesterday) now show
  their date beside the time — `14:05 - 16 Dec` by default, with the year (`16 Dec 2025`)
  from twelve months back — while today's messages show only the time and gain their date
  at midnight without a restart. Choose `"day-month"` (`16 Dec`, default), `"dd.mm.yy"`
  (`16.12.25`), `"iso"` (`2025-12-16`), `"us"` (`12/16/25`), or `"off"` in `config.toml`
  (`date_style`), **Settings → Date style** (in the browser too), or the command palette.
  Never guessed from locale; day divider lines stay unchanged; narrow windows hide the
  date before the time; and **Media and files** formats older items with the same style
  (`16 Dec` when `"off"`).
- **Stepping through pictures (and gallery videos).** In the picture viewer opened from a
  chat message (`o`, `v`, or click/tap), `←` / `→` (or `h` / `l`, clicking/tapping `‹` / `›`,
  or swiping sideways at `1×` zoom in the browser) steps through the room's pictures (`←`
  older, `→` newer), loading older history automatically at the oldest loaded picture and
  staying within the thread (including its root) when opened from a thread; `Esc` returns
  to the message of the picture shown last. Opened from **Media and files**, the same
  controls step through both pictures and videos, with `Enter` opening a video and `Esc`
  returning to the list.
- **A much faster emoji picker.** Desktop emoji pickers now cap their size at 55 × 16
  cells (17 × 11 emoji visible at once instead of painting 600+ colour glyphs on large
  monitors), filter once on open, and dim the browser behind popups with a single
  translucent backdrop layer (`#backdrop`) instead of restyling every cell. In headless
  Chromium at 1920×1080 with colour emoji, warm picker open drops from 102.5 ms to
  34.0 ms (reacting from 97.3 ms to 32.4 ms), with no long tasks.
- **Blank lines in formatted messages.** Rich messages now show one blank line wherever the
  sender put one (between paragraphs, after lists or quotes, between loose list items, and
  between blockquotes), never at the top or bottom and never doubled.
- **Snappy typing again in the terminal.** Fixed a 1.7.0 regression that could make typing
  feel sluggish: key-to-frame median in a pty drops from 199 ms in 1.7.0 to 1.3 ms at
  80×24 (1.5 ms at 320×90 with kitty pictures). `--demo` now always uses a profile of its
  own regardless of `--profile`, so it starts alongside a running `matrix-rat`.

## Keeping your keys, text, and session safe

- **Earlier logins and encryption keys are kept.** When a start cannot open the saved
  session (locked keyring, unreadable store), the login screen explains why and offers
  **Try again** first instead of pushing a fresh login. Logging in again sets the previous
  store and its key aside in `store.previous.1`..`20` (and in browser `localStorage` as
  `mr.previous.<n>.session` and `mr.previous.<n>.passphrase`, up to 20) instead of deleting
  them; a keyring entry that would be overwritten is copied to a separate entry first. A
  damaged message or media cache is set aside in `store/damaged-cache.1`.. and rebuilt
  without logging in again, while a missing or empty key database is refused instead of
  silently generating new keys. **Log out** warns if key backup is off, messages are
  unsent, or earlier set-aside stores of that account will be removed, and deletes only the
  active account's data. Stores (and the search index on logout or expiry) close cleanly
  before anything moves or deletes them, and a login refuses to touch a store still open.
- **Unsent text, drafts, and edits are kept.**
  - Drafts save to the encrypted store 1 second after you stop typing (was 3 seconds),
    warn and retry if the store refuses a save, and also save when closing a browser tab.
    Sent messages and big-upload captions stay stored as drafts until the send queue
    accepts them, and queued messages from an earlier run go out automatically after
    catch-up without opening their room.
  - Discarding a failed message (`Del`) puts its text (with `/me` or `/notice`) back into
    the composer; discarding a failed edit restores the original text. Typing indicators
    are sent only while you actually type, not when restored text lands in the composer.
  - `$EDITOR` saves text back into the composer even if the editor exits with an error
    after saving; files larger than 1 MiB are preserved in the profile's `kept-edits/`
    folder (`edit-….md`, mode `0600`) rather than dropped.
  - Quitting or reloading asks twice if a voice message is recording or unsent; an
    unconfirmed new recovery key blocks accidental quit or reload (and prompts **Make a
    new key**, **I have it**, or **Later** on the next start if the process was killed
    before **I've saved it**).
  - Interrupted big uploads (and files queued behind them) are reported once on the next
    start; leftover `.matrix-rat-….part` download files from killed runs are cleaned up on
    start.
  - A stopped browser page (crash or another tab taking over) offers **Copy unsent draft**
    without flashing the text on screen, falling back to a pre-selected box if the browser
    blocks clipboard writes.
- **Background worker recovery and hung network mounts.** If the terminal app's Matrix
  worker crashes or stops, it restarts automatically (up to 3 times within 5 minutes,
  backing off `2 s`, `5 s`, `15 s`) and offers `[ Restart ]` in the status line and
  **Restart connection** in the command palette. In-flight messages, captions, and files
  return to the composer oldest-first. Drafts edited while disconnected (plus saves from
  the last 10 seconds before the drop, or on session expiry) are written per account to
  `pending-drafts.json` (mode `0600`, plain text outside the encrypted store until that
  account reconnects, then removed or renamed `.flushed`; damaged files move to
  `.damaged`). Slow or hung network mounts are tracked per folder, share, or symlink with
  bounded open and read-progress timeouts so one dead mount cannot freeze the UI or Tab
  completion.
- **Local crash note.** On a panic, the terminal app restores the terminal and clears kitty
  pictures before flushing, and writes a sanitized local note to
  `<log_dir>/last-crash.txt` (mode `0600`, never following symlinks) — or `mr.crash_note`
  in browser `localStorage` — holding only version, build, platform, component, sanitized
  `file:line`, and UTC time (never the panic message, message text, IDs, or paths). View
  it from the status bar (`Last run crashed [ View ]`), the command palette (**View last
  crash note**), or `matrix-rat doctor`; nothing is sent automatically. In the browser,
  the stopped-page overlay provides pure-JS **Copy note** and **Clear note** buttons that
  still work if WebAssembly aborted. (`MATRIX_RAT_RAW_PANIC=1` is available for local
  debugging only.)
- **Network trouble and recovery:** <!-- PLACEHOLDER: network-trouble -->
  [TBD — fill before release: describe stalled sync and send recovery, automatic server
  sync-position repair after repeated homeserver sync errors, and any related recovery
  details once the network-trouble branch merges.]

## Browser and phone

- **Browser crash safety and tab handoff.** A write fence stops IndexedDB writes
  immediately on WebAssembly trap, Rust panic, or Chromium `freeze`, waiting up to 3
  seconds for the worker to stop and abort `/sync` before releasing Web Locks. Commands
  arriving while a tab is frozen buffer up to 32 items and refuse excess cleanly. Two
  runtime crashes within 60 seconds automatically reset only the message cache on the next
  load (or click **Reload & reset message cache** manually) while keeping login and
  encryption keys intact. **Reload** on update banners now works on uncontrolled first
  visits too, and browsers without Web Locks use a tab-channel heartbeat fallback with a
  one-tab warning.
- **Lower memory use on phones.** Streaming decryption runs in place without full-file
  copies; multi-file sends past 20 MB stream big files one at a time in pick order;
  inactive room timelines are evicted sooner in the browser (keeping 3 resident with a
  5-minute idle expiry, versus 6 and 20 minutes in the terminal app); the browser media
  cache is capped at 50 MiB; avatars and custom emoji are decoded by the browser with
  concurrency, byte, and timeout bounds (animated images stay still); and voice recording
  streams WebM→Ogg in 64 KiB slices.
- **Read-only and symlinked config.** Saving settings preserves symlinks to `config.toml`
  (such as home-manager links); when the target is read-only, menu changes apply until
  quit with a notice. In the browser, unreadable saved settings are set aside and defaults
  loaded instead of blocking start.

## For `serve`, `mcp`, `push-gateway`, and outside programs

- **`push-gateway` hardening.** Speaks HTTP/1.1 with one request per connection
  (`Connection: close`), at most 128 concurrent connections, 10-second header and body
  timeouts, a 16 KiB connection buffer, 64 KiB max body, up to 32 concurrent deliveries, one
  bounded retry (1–5 s) on busy push services, and clean `SIGHUP` shutdown (with a
  15-second drain).
- **`serve` and `mcp` reliability.** `serve` caps watched room timelines at 16 rooms with
  bounded load, read, and send budgets and separates transient startup failures (exit
  `75`) from manual-action exits (`78`). `mcp` exits cleanly if its host stops reading
  answers for 10 seconds, reports a dead or silent `serve` or a left room promptly, answers
  unexpected tool panics with JSON-RPC `-32603` while serving later calls, and keeps
  progress alive on long waits. Daily logs now retain the last 14 days by filename date.
- **Outside programs and desktop notifications.** Link openers, clipboard helpers, window
  raise, text commands, and catch-up helpers run in their own process groups with
  timeouts; `Ctrl-Z` pauses helpers and timers cleanly; `$EDITOR` receives
  `SIGTERM`/`SIGHUP` with 3 seconds to save when `matrix-rat` is told to exit; stalled
  audio capture stops after 5 seconds and keeps what was recorded; desktop notifications
  use a dedicated D-Bus connection with a 5-second timeout and keep the newest 32 queued.

## Hardening and fuzzing

- **Hostile input.** Recovered poisoned locks across 25 sites; fixed panics on non-ASCII
  key specs (such as `alt-ü`), malformed `matrix.to` links, and crafted EXIF metadata;
  replaced link scanning with a single-pass scanner and 256-byte `geo:` link cap; fixed
  `<ol start>` overflow and quadratic spoiler scanning; capped combining marks at 16 per
  character; fixed cell-true multi-span drawing (including Arabic); and added a per-block
  syntax-highlighting budget.
- **Fuzzing.** Added a standalone `fuzz/` workspace with 14 fuzz targets covering parsers,
  rich text, links, keymaps, EXIF, media, audio IPC, and protocol paths; committed
  regressions replay in `cargo test`.

## Fixed

- **Stack overflow on quit (regression since 1.7.0).** Fixed recursive waker chains in
  state-stream draining that could overflow the stack when quitting and leak wakers over
  long runs.
- **Background sync stopping race.** Fixed an SDK race where stopping sync right after
  starting could leave sync running in the background.
- <!-- PLACEHOLDER: network-trouble-fixes -->
  [TBD — fill if the network-trouble branch adds user-facing bug fixes, such as picture-viewer zoom and pan gesture stability when a full-resolution image arrives.]

## Good to know (the browser)

- **What only the terminal app does**: search across all rooms (`Ctrl-G`), converting
  HEVC videos, local transcripts, translations and catch-up summaries, writing in
  `$EDITOR`, opening a picture or file in the system's viewer (`O`; the browser downloads
  the original), theme files of your own, exporting and importing room keys to a file, and
  `serve`, `mcp` and `push-gateway`.
- **Not yet**: calls, and converting HEVC videos in the page.
- **Size**: [TBD — update before tagging with final compressed and uncompressed browser
  bundle sizes.]
- **Testing**: [TBD — update before tagging with final unit, server-suite, browser-tool,
  headless Chromium smoke counts, and the pre-release 14-target fuzzing summary.]

## Dependencies

- No new crates are added and no existing crate changes version. `matrix-sdk`,
  `matrix-sdk-ui`, `matrix-sdk-base`, and `matrix-sdk-indexeddb` stay pinned at `=0.20.0`,
  and `wasm-bindgen` stays at `=0.2.130`.
- `hyper` 1.13.1 (`server`, `http1`) and `hyper-util` 0.1.22 (`tokio`, `service`), already
  in the dependency tree via `axum`, are promoted to direct dependencies of
  `matrix-rat-engine` for `push-gateway` connection limits.
- `web-sys` enables `IdbDatabase` and `IdbTransaction` in `matrix-rat-engine`, and
  `AbortController`, `AbortSignal`, `BroadcastChannel`, `FocusOptions`,
  `ServiceWorkerState`, and `StorageEvent` in `matrix-rat-web`.
