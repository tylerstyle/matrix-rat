# matrix-rat 1.8.0

A release for security, safety and everyday polish. It updates `matrix-sdk` to `0.20.1`
for six upstream security advisories (five critical, affecting 1.7.0 and earlier). Both
apps keep your encryption keys, unsent messages and session through crashes, failed starts
and network trouble; the terminal app also through hung network drives, the browser also on
busy phones. Background services and untrusted input are hardened throughout, the 1.7.0
terminal typing stutter is fixed, and everyday reading and replying get dates beside older
messages, picture-viewer stepping, a much faster emoji picker and blank lines in formatted
messages.

## Security

This release updates the `matrix-sdk` family from `0.20.0` to `0.20.1` in both apps,
fixing six upstream security advisories published on 2026-12-17 (five critical, one
moderate). **matrix-rat 1.7.0 and earlier are affected**; upgrading is strongly recommended.

- **Emoji verification replaced mid-flight (`GHSA-45gv-27rj-p9hg`, critical).** A
  malicious homeserver could make the app replace an emoji verification that had already
  moved past its initial start. Affects matrix-rat (which verifies with emoji).
- **Extra unverified keys in cross-signing (`GHSA-88h7-52fr-r3r8`, critical).** During
  emoji verification, extra unverified keys in a cross-signing key object could be trusted
  as the master key; cross-signing keys must now hold exactly one public key. Affects
  matrix-rat.
- **Recovery key trusting a server-supplied identity (`GHSA-f7mj-mq4w-h54w`, critical).**
  Entering a recovery key could mark a homeserver-supplied cross-signing identity as
  verified even when no private master key was imported. Affects matrix-rat when using
  recovery.
- **User verification leaking room history (`GHSA-5wm5-prvm-whmh`, critical,
  `MATRIXSEC-2026-1896`).** Asking to verify another user can create a room and invite
  them; a malicious homeserver could substitute an existing room so automatic history
  sharing on invite leaked older messages. Verification invites now never share history.
  Affects matrix-rat when verifying another user.
- **New encrypted room treated as unencrypted (`GHSA-pmx6-3xfv-mh87`, moderate,
  `MATRIXSEC-2026-1901`).** A newly created encrypted room could be treated as unencrypted
  if the homeserver withheld its initial encryption event; encryption is now recorded
  locally right away. Affects matrix-rat when creating an encrypted room.
- **QR self-verification key injection and mismatched keys (`GHSA-847h-2gmw-xp5h`,
  critical).** During QR verification of your own devices, a malicious homeserver could
  inject its own master signing key; `matrix-sdk` 0.20.1 also refuses to start or continue
  verification when local private cross-signing keys do not match your public identity.
  matrix-rat offers only emoji verification (not QR), though the identity-match guard
  applies to all verifications.

## Before you upgrade

- **Terminal app and profile format mark:** `matrix-sdk` moves from `=0.20.0` to the
  `=0.20.1` security release (no store format change), so 1.8.0 reads and writes existing
  1.7.0 profiles without migrating stores. After a good open, 1.8.0 writes a small
  `format` mark beside `session.json` (`mr.format` in browser `localStorage`) naming the
  profile format (`1`, since `1.8.0`). Future incompatible releases will bump that mark so
  that 1.8.0 and later stop cleanly without opening or altering the profile and tell you
  which version to use (and `serve` exits `78`; 1.7.0 and older do not read the mark).
  Going back to 1.7.0 works, with caveats: 1.7.0 ignores the stores 1.8.0 set aside
  (`store.previous.<n>`), treats a 1.8.0 server-ended session file as damaged and offers a
  login, and a login made in 1.7.0 replaces the current store as 1.7.0 always did.
- **Logs:** matrix-rat now keeps only the newest 14 daily log files
  (`matrix-rat.log.<date>`) in each profile's log folder (for both the terminal app and
  `serve`); the first start of 1.8.0 deletes older ones, so copy any you want to keep
  before upgrading.
- **Settings, keys and actions:** One new setting: `date_style` (also **Date style** in
  Settings and the command palette; defaults to `"day-month"`, which adds the date next to
  the time on messages from earlier days; set `"off"` to keep the old time-only layout). No
  existing setting or keybinding is removed or renamed. Three context-only actions appear
  when relevant (not bindable): **Try again** on the login screen, **View last crash note**,
  and, in the terminal app, **Restart connection** in the command palette.
- **Browser app and hosting:** Minimum browser versions are unchanged (Safari 16.4 /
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
- **For packagers:** No new crates are added. Apart from matrix-rat's own three crates,
  only the ten `matrix-sdk*` crates change version (`0.20.0` to `0.20.1`, security fixes
  only; `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base` and `matrix-sdk-indexeddb` are
  pinned at `=0.20.1`). `Cargo.lock` also promotes `hyper` 1.13.1 and `hyper-util` 0.1.22,
  already in tree via `axum`, to direct dependencies of `matrix-rat-engine`, and
  `wasm-bindgen` stays at `=0.2.130`. `Cargo.toml` excludes the new standalone `fuzz/`
  workspace; `matrix-rat-engine` adds an opt-in `fuzzing` feature, two `web-sys` features
  (`IdbDatabase`, `IdbTransaction`), and a native dev-dependency enabling `tokio`'s
  `test-util` (tests only); `matrix-rat-web` adds an opt-in `test-crash-hook` feature and
  six `web-sys` features (`AbortController`, `AbortSignal`, `BroadcastChannel`,
  `FocusOptions`, `ServiceWorkerState`, `StorageEvent`). `shell.nix` adds `nodejs` for
  the browser tool tests. `default.nix` is unchanged.

## What you notice

- **Dates beside message times.** Messages from earlier days (including yesterday) now show
  their date beside the time (`14:05 - 16 Dec` by default, with the year `16 Dec 2025`
  from twelve months back), while today's messages show only the time and gain their date
  at midnight without a restart. Choose `"day-month"` (`16 Dec`, default), `"dd.mm.yy"`
  (`16.12.25`), `"iso"` (`2025-12-16`), `"us"` (`12/16/25`), or `"off"` in `config.toml`
  (`date_style`), **Settings → Date style** (in the browser too), or the command palette.
  Never guessed from locale; day divider lines stay unchanged; narrow windows hide the
  date before the time; and **Media and files** formats older items with the same style
  (`16 Dec` when `"off"`).
- **Stepping through pictures in chat.** In the picture viewer opened from a chat message
  (`o`, `v`, or click/tap), `←` / `→` (or `h` / `l`, clicking/tapping `‹` / `›`, or swiping
  sideways at `1×` zoom in the browser) now steps through the room's pictures (`←` older,
  `→` newer) with a position counter in the title, loading older history automatically at
  the oldest loaded picture and staying within the thread (including its root) when opened
  from a thread; `Esc` returns to the message of the picture shown last. In **Media and
  files**, which already stepped through pictures and videos with `←` / `→` (or a click
  on its sides), `h` / `l`, the `‹` / `›` buttons and a sideways swipe at `1×` in the
  browser are new (`Enter` still opens a video, `Esc` still returns to the list).
- **A much faster emoji picker.** On large windows, the emoji picker (terminal app and
  desktop browsers; phones unchanged) now stops growing at 55 × 16 cells (17 × 11 emoji
  visible at once instead of painting 600+ colour glyphs), filters its list once when it
  opens (up to four times before), and dims the browser behind popups with one see-through
  layer that fades everything behind the popup, colour emoji included, instead of
  restyling every cell. In headless Chromium at 1920×1080 with colour emoji, warm picker
  open drops from a median of 102.5 ms to 34.0 ms (reacting from 97.3 ms to 32.4 ms), with
  no long tasks.
- **Blank lines in formatted messages.** Rich messages now show one blank line wherever the
  sender put one (between paragraphs, after lists or quotes, between loose list items, and
  between blockquotes), never at the top or bottom and never doubled.
- **Snappy typing again in the terminal.** Fixed a 1.7.0 regression that could make typing
  feel sluggish in the terminal app: key-to-frame median in a pty drops from 199 ms in
  1.7.0 to 1.3 ms at 80×24 (1.5 ms at 320×90 with kitty pictures).

## Changed

- **Dates shown by default.** Older messages now show dates beside their times
  (`date_style = "day-month"`); set `"off"` for the previous time-only display.
- **Faster draft saving.** Drafts now save to the encrypted store 1 second after you stop
  typing (was 3 seconds).
- **Emoji picker size cap.** On large windows, the emoji picker (terminal app and desktop
  browsers; phones unchanged) now stops growing at 55 × 16 cells.
- **Log pruning (terminal app and `serve`).** Only the newest 14 daily log files
  (`matrix-rat.log.<date>`) are kept per profile; older ones are deleted at start and
  when a new day's log file begins (days in UTC).
- **1 MiB limit on `$EDITOR` text (terminal app).** Text over 1 MiB that the editor leaves
  is no longer taken: the draft stays as it was, and the file is kept as `edit-….md`
  (readable by you only) in the profile's `kept-edits/` folder, which matrix-rat never
  empties.
- **`--demo` uses its own profile (terminal app).** `--demo` now always uses a hidden
  `.demo` profile (`~/.local/share/matrix-rat/.demo` and
  `~/.local/state/matrix-rat/.demo`), whatever `--profile` says, so it starts alongside a
  running `matrix-rat`.
- **Settings saved through a link (terminal app).** Saving a setting writes the file a
  linked `config.toml` points to (home-manager, say) and keeps the link; where that file is
  read-only, a change made in the menu lasts until you quit, and the app says so.
- **Browser memory limits (browser app).** Inactive room timelines now drop sooner in the
  browser (keeping 3 resident with a 5-minute idle expiry, versus 6 and 20 minutes in the
  terminal app), and the browser media cache is capped at 50 MiB.
- **`serve` exit code `75`.** Transient startup errors (such as a locked keyring after
  boot) now exit `75` instead of `78`, so supervisors configured to skip restarts on `78`
  retry automatically.
- **Slow and stalled downloads.** In the terminal app, a picture, sound or file on a slow
  connection is no longer cut off after 30 seconds; it now goes on while data comes,
  within its usual time (a minute for a picture, ten for a sound). A file forwarded between
  an encrypted and an unencrypted room now gets 30 minutes instead of one (both apps). In
  both apps, a download that brings less than 4 KiB in 30 seconds is given up. In the
  terminal app, saving an attachment into a folder now writes it to disk as it arrives, up
  to 4 GB and 24 hours, instead of holding it in memory.
- **Shorter request retries (terminal app, `serve` and `mcp`).** A request without its own
  retry policy to a failing or rate-limiting server is now tried once more after at most
  5 seconds instead of for up to 15 minutes (the sync and sending keep their own policies).

## Keeping your keys, text, and session safe

- **Earlier logins and encryption keys are kept.** When a start cannot open the saved
  session (locked keyring, unreadable store), the login screen explains why and offers
  **Try again** first instead of pushing a fresh login. Logging in again sets the previous
  store and its key aside in `store.previous.1`..`20` in the terminal app (and in browser
  `localStorage` as `mr.previous.<n>.session` and `mr.previous.<n>.passphrase`, up to 20)
  instead of deleting them (the README says how to switch back to one in the terminal app;
  the browser keeps them, including their IndexedDB stores until logout, but cannot open
  one yet); a keyring entry that would be overwritten is copied to a separate entry first. A
  damaged message or media cache is set aside in `store/damaged-cache.1`.. and rebuilt
  without logging in again, while a missing or empty key database is refused instead of
  silently generating new keys. **Log out** warns if key backup is off, messages are
  unsent, or earlier set-aside stores of that account will be removed, and deletes only the
  active account's data. Stores (and the search index on logout or expiry) close cleanly
  before anything moves or deletes them, and a login refuses to touch a store still open.
- **Unsent text, drafts, and edits are kept.**
  - Drafts save to the encrypted store 1 second after you stop typing (was 3 seconds),
    warn and retry if the store refuses a save, and also save when closing a browser tab.
    Sent messages and (in the browser) big-upload captions stay stored as drafts until the
    send queue accepts them, and queued messages from an earlier run go out automatically
    after catch-up without opening their room.
  - Discarding a failed message (`Del`) puts its text (with `/me` or `/notice`) back into
    the composer; discarding a failed edit restores the original text. Typing indicators
    are sent only while you actually type, not when restored text lands in the composer.
  - In the terminal app, `$EDITOR` saves text back into the composer even if the editor
    exits with an error after saving. Text over 1 MiB that the editor leaves is no longer
    taken: the draft stays as it was, and the file is kept as `edit-….md` (readable by
    you only) in the profile's `kept-edits/` folder, which matrix-rat never empties.
  - Quitting while a voice message is recording or unsent now takes a second `Ctrl-Q` within
    a few seconds (the browser's update **Reload** asks the same way). For an unconfirmed
    new recovery key, an update started in another browser tab now waits for it too, and
    if matrix-rat ends unexpectedly before **I've saved it**, the next start prompts
    **Make a new key**, **I have it**, or **Later**.
  - In the browser, a big upload (over 20 MB) that a closed page cut short, and files
    queued behind it, are reported once on the next start, so you can attach them again. In
    the terminal app, half-written `.matrix-rat-….part` downloads left by a killed run are
    removed at the next start.
  - A stopped browser page (crash or another tab taking over) offers **Copy unsent draft**
    without flashing the text on screen, falling back to a pre-selected box if the browser
    blocks clipboard writes.
- **Background worker recovery and hung network mounts (terminal app).** If the terminal
  app's background Matrix connection crashes or stops, it restarts automatically (up to 3
  times within 5 minutes, after `2 s`, `5 s` and `15 s`); if it stays down, the status line
  shows `✕ connection stopped [ Restart ]` and the command palette offers **Restart
  connection**. In-flight messages, captions, and files return to the composer oldest-first.
  If you quit while the connection is down, unsent drafts edited meanwhile (plus drafts
  saved in the last 10 seconds before it stopped, and those kept when a session expires)
  are written to `pending-drafts.json` in the profile's data folder (readable by you only,
  **plain text outside the encrypted store**; it holds one account's drafts). When that
  account is connected again they go back into the encrypted store and the file is removed
  (or renamed `.flushed`); a damaged file is moved to `.damaged`. Slow or hung network
  mounts are tracked per folder, share, or symlink with bounded open and read-progress
  timeouts so one dead mount cannot freeze the UI or Tab completion.
- **Local crash note.** On a panic, the terminal app restores the terminal and clears kitty
  pictures before flushing, and writes
  `~/.local/state/matrix-rat/<profile>/last-crash.txt` (mode `0600`, never following
  symlinks), or `mr.crash_note` in browser `localStorage`, holding only version, build,
  target, platform, component, sanitized `file:line`, and UTC time (never the panic message,
  message text, IDs, or paths). View it from the status bar (`Last run crashed [ View ]`),
  the command palette (**View last crash note**), or `matrix-rat doctor`; nothing is sent
  automatically. In the browser, the stopped-page overlay provides **Copy note** and **Clear
  note** buttons built into the page's own script so they still work if WebAssembly aborted.
  (`MATRIX_RAT_RAW_PANIC=1` also prints the raw panic message, which can contain message
  text, IDs or paths, to the terminal: for local debugging only.)
- **Network trouble and recovery.**
  - **Stalled sync, wake and server sync errors.** A sync that gets no answer for
    90 seconds is treated as stalled and restarted automatically; if the restart brings no
    answer either, the status bar says `offline` instead of staying on `synced`. In the
    terminal app, returning to the window after 30 seconds or more away checks the
    connection (restarting a running sync only if no answer landed in the last 40 seconds,
    leaving healthy 30-second long polls alone), and a 30-second clock jump (such as waking
    from sleep) checks right away (restarting if no answer landed in the last 10 seconds).
    When the homeserver itself fails on sync twice in a row (HTTP 500, not a 502, 503 or
    504 gateway error), matrix-rat starts its sync afresh once, so a server stuck on one
    sync position does not hold back new messages.
  - **Automatic send retries.** Messages whose room send queue stopped on a passing
    failure (lost connection, server restart or rate limit) now show `trying again` and
    retry automatically once a sync answers again, with growing pauses (`5 s`, `10 s`,
    `20 s`, `40 s`, `60 s`, resetting after 2 minutes quiet) and without spinning while
    offline.
  - **Failed history pages.** A history page that fails or hits its 45-second budget never
    claims the start of the room or the end of a jumped-to slice. Older history shows
    `older messages could not be loaded` and retries by itself while the view is not yet
    full (after `5 s`, `15 s`, `45 s`, then every minute) or when you scroll up or
    reconnect; newer history after a jump stops auto-filling after a failure until you
    scroll down or reconnect. Searching within the room says so too (`Enter` tries again)
    instead of finding no older matches.
  - **Bounded popups and downloads.** Requests that popups wait on now have time budgets
    and report `the server did not answer in time`: 30 seconds for sessions, ignoring,
    reporting and unread marks; 60 seconds for signing a session out and for keyword
    changes; up to 3 minutes for room and space settings and other room actions (joining,
    leaving, inviting, moderating, upgrading). People search in the new-chat and invite
    popups stops after 30 seconds (in the browser it could search on until you typed
    again). Downloads follow the rules under **Changed**; in the terminal app, a folder
    save refuses a file declared larger than 4 GB at once, leaves no file behind on
    failure, and says when the disk is full.

## Browser and phone

- **Browser crash safety and tab handoff.** Stops writing to IndexedDB immediately when the
  app hits a crash, panic, or Chromium tab freeze, waiting up to 3 seconds for the worker to
  stop and abort `/sync` before releasing Web Locks. Commands arriving while a tab is
  frozen buffer up to 32 items and refuse excess cleanly. Two runtime crashes within 60
  seconds automatically reset only the message cache on the next load (or click **Reload &
  reset message cache** manually) while keeping login and encryption keys intact. **Reload**
  on update banners now works even on a first visit before the offline helper controls the
  page, and browsers without Web Locks use a tab-channel heartbeat fallback with a one-tab
  warning.
- **Lower memory use on phones.** Streaming decryption runs in place without full-file
  copies; multi-file sends past 20 MB stream big files one at a time in pick order;
  inactive room timelines drop sooner in the browser (keeping 3 resident with a 5-minute
  idle expiry, versus 6 and 20 minutes in the terminal app); the browser media cache is
  capped at 50 MiB; avatars and custom emoji are decoded by the browser with concurrency,
  byte, and timeout bounds (animated images stay still); and voice recording streams WebM
  to Ogg in 64 KiB slices.
- **Unreadable saved settings.** Saved settings the browser cannot read are set aside, with
  a notice, and the app starts with the defaults instead of not starting.

## For `serve`, `mcp`, `push-gateway`, and outside programs

- **`push-gateway` hardening.** It now serves its own connections: one request each
  (`Connection: close`), at most 128 at once, 10 seconds for a request's headers, and
  16 KiB buffered. It asks a busy push service once more (after 1 s, or the pause the
  service asks for up to 5 s), and `SIGHUP` now stops it cleanly like `SIGTERM` (open
  requests get 15 seconds to finish). The 64 KiB body limit and 32 deliveries at once are
  unchanged.
- **`serve` and `mcp` reliability.** `serve` keeps each watched room's timeline bounded
  (reopened once it grows past about 2,000 items), so it no longer grows over weeks of
  running, and separates transient startup failures (exit `75`) from manual-action exits
  (`78`). `mcp` exits cleanly if its host stops reading answers for 10 seconds, reports a
  dead or silent `serve` or a left room promptly, answers unexpected tool panics with an
  internal error reply (`-32603`) while serving later calls, and keeps progress alive on
  long waits. Daily logs keep the newest 14 files by filename date (same as the terminal
  app; see **Before you upgrade**).
- **Outside programs and desktop notifications (terminal app).** Link openers, clipboard
  helpers, window raise, text commands, and catch-up helpers run in their own process
  groups with timeouts; `Ctrl-Z` pauses helpers and timers cleanly; `$EDITOR` receives
  `SIGTERM`/`SIGHUP` with 3 seconds to save when `matrix-rat` is told to exit; stalled
  audio capture stops after 5 seconds and keeps what was recorded; desktop notifications
  use a dedicated D-Bus connection with a 5-second timeout and keep the newest 32 queued.

## Hardening and fuzzing

- **Hostile input.** A crash in one part of the app no longer leaves shared state unusable
  for the rest (25 places); malformed `matrix.to` links and crafted EXIF metadata no longer
  panic; link scanning now runs in a single pass; huge starting numbers on numbered lists
  and slow spoiler patterns are bounded; combining marks are capped at 16 per character;
  and code-block syntax colouring has a per-block budget.
- **Fuzzing.** Added a standalone `fuzz/` workspace with 14 fuzz targets: message HTML and
  text, links and addresses, pictures, code colouring, `[keys]`, JSON from the server and
  from `serve`'s socket, the terminal's replies, and voice-recording conversion; committed
  regressions replay in `cargo test`.

## Fixed

- **A key with a letter beyond ASCII in `[keys]` (such as `alt-ü`) no longer crashes
  every start.**
- **A message with a very long `geo:` link (or a 1 MB message full of links) no longer
  freezes the room** (`geo:` links are capped at 256 bytes and link scanning is
  single-pass).
- **Arabic and other lines with several styles are no longer cut off or overlapped.**
- **Stack overflow on quit (regression since 1.7.0).** Fixed recursive waker chains in
  state-stream draining that could overflow the stack when quitting and leak wakers over
  long runs.
- **Background sync stopping race.** Fixed an SDK race where stopping sync right after
  starting could leave sync running in the background.
- **A joined room no longer stays stuck as an invitation or knock.** On homeservers that
  do not resend your own membership event, a room joined right after an invitation, or
  accepted on another device, could stay listed as an invitation across restarts. Both
  apps now check rooms that look invited or knocked against the server's joined-room list
  and mark them joined again; rooms left stuck by earlier versions are put right at start.
- **A refused session renewal ends the session right away.** When a homeserver or OAuth
  provider rejects a token refresh (an expired or soft-logged-out session), both apps now
  ask you to sign in again immediately instead of briefly showing connection trouble
  first; temporary refresh errors still retry without asking for a new login.

## Good to know (the browser)

- **What only the terminal app does:** search across all rooms (`Ctrl-G`), converting HEVC
  videos, local transcripts, translations and catch-up summaries, writing in `$EDITOR`
  (and `kept-edits/` for edits over 1 MiB), opening a picture or file in the system's
  viewer (`O`; the browser downloads the original), streaming folder saves up to 4 GB,
  theme files of your own, exporting and importing room keys to a file, **Restart
  connection** after a background connection crash, drafts kept in `pending-drafts.json`
  across a quit while disconnected, protection against hung network folders, and `serve`,
  `mcp` and `push-gateway`.
- **Not yet:** calls, and converting HEVC videos in the page.
- **Size:** the first visit loads about 4.91 MiB compressed where the server sends the
  Brotli copies (4.60 MiB for the 17.27 MiB WebAssembly module; 18.19 MiB uncompressed
  across 16 files, the grammars among them but fetched only with the first code block),
  and 6.97 MiB where it compresses on the fly; 4.77 and 6.76 MiB with 1.7.0. Later visits
  start from the browser's cache.
- **Testing:** 3,528 unit tests (`matrix-rat` 8, `matrix-rat-engine` 3,292,
  `matrix-rat-web` 228, plus 3 unit and 6 doc-tests in vendored `ratzilla`), 99 tests
  against a real homeserver (the whole server suite passing in one run on Continuwuity
  26.11.1 and in one on Tuwunel 2.1.0), 51 browser-tool tests, 29 tests of the release
  workflow, 9 of the fuzz runner and 20 of the typing-latency measurement, and 422 headless
  Chromium checks plus 13 around a deliberate crash (0 CSP violations, no console errors).
  Each of the 14 fuzz targets ran 30 minutes before the release without a finding. The
  emoji picker was measured in headless Chromium at 1920×1080 with colour emoji, typing in
  a pseudo-terminal. The usual round on a OnePlus 8 Pro was blocked by an unrelated Chrome
  crash on the phone (before any page loaded) and follows after the release.

## Dependencies

- No new crates are added. Apart from matrix-rat's own three crates, only the ten
  `matrix-sdk*` crates move from `0.20.0` to `0.20.1` (`matrix-sdk`, `matrix-sdk-ui`,
  `matrix-sdk-base` and `matrix-sdk-indexeddb` pinned at `=0.20.1`, security fixes only);
  `wasm-bindgen` stays at `=0.2.130`.
- `hyper` 1.13.1 (`server`, `http1`) and `hyper-util` 0.1.22 (`tokio`, `service`), already
  in the dependency tree via `axum`, are promoted to direct dependencies of
  `matrix-rat-engine` for `push-gateway` connection limits.
- `matrix-rat-engine` enables `tokio`'s `test-util` as a native dev-dependency (tests
  only), and `shell.nix` adds `nodejs` for the browser tool tests.
- `web-sys` enables `IdbDatabase` and `IdbTransaction` in `matrix-rat-engine`, and
  `AbortController`, `AbortSignal`, `BroadcastChannel`, `FocusOptions`,
  `ServiceWorkerState`, and `StorageEvent` in `matrix-rat-web`.
