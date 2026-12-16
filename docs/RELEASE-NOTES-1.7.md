# matrix-rat 1.7.0

A release for speed. Both apps show the room list sooner, whatever the number of rooms,
and do less work for each change. The browser app downloads less on a first visit and
loads its code once, starts sooner, scrolls one row per row of finger travel with a quicker
flick, and no longer runs out of memory when a phone sends a large photo. The terminal app
takes keys and mouse moves in batches and writes each frame in one piece, so fast
scrolling and resizing no longer tear, also over SSH.

## Before you upgrade

- **The terminal app: nothing changes in your profile.** 1.7.0 reads and writes the profile
  as 1.6.2 did (`matrix-sdk` is still 0.20.0, so its stores are not migrated); going back
  to 1.6.2 with the same profile works. No setting, action or key is new or gone.
- **The browser app needs a newer browser: Safari 16.4 (iOS and iPadOS 16.4), Chrome or
  Edge 91, or Firefox 89, or later.** The app now uses WebAssembly SIMD, which older
  browsers lack. An iPhone or iPad that cannot go past iOS 15 (iPhone 6s, 7 and the first
  SE, for example) cannot run 1.7.0; such a browser shows "This browser is too old for
  matrix-rat (Safari 16.4, Chrome 91, or Firefox 89 or later)." instead of a blank page.
  Otherwise nothing to do: the page offers the update in its status line as always, and
  what the browser keeps (your login, the encrypted store) is read as 1.6.2 left it.
- **For those who host the browser app.** The archive now carries a Brotli (`.br`) and a
  zstd (`.zst`) copy beside each file that compresses (all but the fonts and icons). A server that hands these out saves
  compressing on the fly and sends less (Caddy: `file_server { precompressed br zstd gzip }`);
  without them it works as before. One new file, `syntaxes-<hash>.packdump`, is fetched
  only when a code block first needs colours; like the other hashed files, it can be
  cached for good. The page's security policy does not change.
- **For packagers:** no crate is new and none changes version: in `Cargo.lock` only
  matrix-rat's own three crates change (their version, and the browser crate's new
  `tracing` line). `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base`
  and `matrix-sdk-indexeddb` stay pinned at `=0.20.0`. The Nix package (`default.nix`)
  strips its binary (86.3 to 71.3 MiB). The browser build turns on WebAssembly SIMD for
  `wasm32` (`.cargo/config.toml`, and the release job's `RUSTFLAGS`), compiles 13 crypto
  crates at full optimisation in its `web` profile, compiles `tracing` out
  (`release_max_level_off`), and leaves syntect's built-in grammars to the terminal build;
  it turns on five more `web-sys` features (`Request`, `RequestInit`, `RequestMode`,
  `RequestRedirect`, `Response`), to fetch the grammars.

## Faster in both apps

- **The room list comes first.** After a start, the list is made from what the app holds in
  memory and shown at once. Checking your own membership in each room, and reading the
  latest message for each room's preview line, now happen afterwards, a few rooms at a
  time from the top of the list, and the list fills in as they land. Before, both ran one
  room after another before the list appeared. On an account with 200 rooms, in Chromium
  slowed four times to stand in for a phone, the list now shows after 1.3 s (2.7 s before)
  and the first chat after 2.1 s (3.0 to 3.6 s before). A room keeps its preview line
  while a newer one is worked out.
- **Less work per change.** The room list's summary is made once for the changes that come
  within 30 ms, not once per change. Switching rooms no longer lays the timeline out a
  second time, unless the new members make two people's names need telling apart.
  Completion in the message box gathers only what the key needs; threads remember their
  read checks; code colours forget the least lately used block instead of all of them.

## Faster in the browser

- **A smaller first visit, downloaded once.** The app's code now travels at about
  4.46 MiB (7.09 MiB in 1.6.2) where the server sends the new Brotli copies. A first
  visit used to download it twice, once for the page and once for the offline copy; the
  offline copy now comes from the browser's cache. The bold font is loaded with the
  regular one, which the first screen waits for too.
- **Syntax colours when they are needed.** The grammars for code blocks (334 KB) are no
  longer part of the first download: the first message with a code block in a known
  language fetches them once, checks them against a hash fixed in the page, keeps them for
  offline use, and colours the block. Until then code shows plain. Writing code works as
  before, languages included.
- **A quicker start.** Opening the encrypted store (its key is derived from a passphrase
  with 200,000 rounds) is about a quarter faster: 151 to 112 ms on a OnePlus 8 Pro. With
  the room list first, a 20-room account showed its rooms after 0.96 s on that phone,
  against 1.32 s for the same build without it.
- **Smoother drawing.** Updates from the Matrix worker are applied in short batches between
  frames; the screen's cells keep their text nodes and styles and change only what
  changed (83% fewer page nodes made while scrolling text), and the grid is kept out of the
  browser's translation, which would freeze it.

## Faster in the terminal

- **Input in batches.** Keys, pastes and mouse events that arrive together are handled
  together, with resizes and drags folded into the last one, and a burst of updates from
  the Matrix worker is folded together before the next frame.
- **Each frame in one piece.** A frame is written through one buffer, inside the terminal's
  synchronized output (DEC mode 2026, where the terminal supports it), with picture
  cleanup and the window title in the same frame: no tearing or half-drawn lines when
  scrolling fast, resizing or dragging the room list's edge, also over SSH.
- **Pictures don't stall the screen.** At most four new pictures are encoded per frame, and
  pictures of more than 16,384 pixels (128 × 128) go to kitty compressed. Media is decrypted
  on a thread of its own instead of the Matrix worker's, and a file too big for the media
  cache (over 20 MiB) is no longer copied in memory for it.
- **A quicker start.** The Matrix worker starts while the terminal is still being probed,
  and the probe asks the terminal everything in one round trip (two before), which counts
  over SSH.

## Changed

- **Scrolling in the browser.** Dragging a finger moves the chat one row per row of travel
  (three before), and a flick glides on at 1.5 times the finger's speed and slows more
  gently, so a quick flick goes nearly as far as before. A mouse wheel's notch now moves
  about 5 rows in Chrome (15 before) and 3 in Firefox (9 before). A
  sideways swipe on a trackpad still never pages the browser. The terminal's wheel is
  unchanged: 3 rows a notch.
- **Sending a photo from the browser.** The small preview of a picture is made by the
  browser, from the file: the picture is no longer decoded in the app's own memory, and
  the preview is all that is added there. Where the browser can't read the picture, it
  goes without a preview, with the size its file states.

## Fixed

- **Sending a large photo from a phone could crash the browser app.** To make the picture's
  small preview, the app decoded the whole photo in its WebAssembly memory: 192 MB for a
  48-megapixel photo, and as much again to turn it upright, in a memory that never shrinks
  back. On an iPhone that could end the page. Now the browser makes the preview (see
  **Changed**): sending a 12-megapixel photo grows the app's memory by about 8 MB
  (measured in headless Chromium). A video's poster frame is read before the file is
  copied in.
- **1.6.2's repair of a broken encrypted link could give up too early.** When the app had
  just started and the first message it could not open came from a device it did not know
  yet, the repair dropped that sender for good. Now it waits briefly for the sender's
  devices to arrive and, for a sender you share an encrypted room with, asks the server
  for them once (rate-limited; people you share no room with are never looked up).

## Good to know (the browser)

- **What only the terminal app does**: search across all rooms (`Ctrl-G`), converting HEVC
  videos, local transcripts, translations and catch-up summaries, writing in `$EDITOR`,
  opening a picture or file in the system's viewer (`O`; the browser downloads the
  original), theme files of your own, exporting and importing room keys to a file, and
  `serve`, `mcp` and `push-gateway`.
- **Not yet**: calls, and converting HEVC videos in the page.
- **Scrolling on a phone keeps pace**: on a OnePlus 8 Pro (120 Hz), 95% of the frames
  while scrolling are drawn within 16.7 ms (17.5 ms at most), so no rewrite of the
  screen's drawing is planned.
- **Size**: the first visit loads about 4.77 MiB compressed where the server sends the
  Brotli copies (4.46 MiB for the 16.86 MiB WebAssembly module; 17.75 MiB uncompressed
  across 16 files, the grammars among them but fetched only with the first code block),
  and 6.76 MiB where it compresses on the fly as before; 7.40 MiB with 1.6.2. Later visits
  start from the browser's cache.
- **Testing**: 2,809 unit tests (`matrix-rat` 7, `matrix-rat-engine` 2,612, `matrix-rat-web`
  190, plus 3 unit and 6 doc-tests in vendored `ratzilla`), 101 tests against a real
  homeserver (the whole server suite passing in one run on Continuwuity 26.11.1 and in one
  on Tuwunel 2.1.0), 45 browser-tool tests and 28 tests of the release workflow, and
  375 headless Chromium checks (0 CSP violations, 0 console errors). The speed was
  measured in headless Chromium slowed four times and on a OnePlus 8 Pro; sending photos
  and a video from the browser was tried by hand before the release.
  New among them: the room list sent before the per-room reads, and a preview kept while
  a newer one is made; the room list's 30 ms batching; input batches that end at an editor
  request; the browser's picture-thumbnail rules; the real grammar file read as the
  browser reads it, and grammars fetched on the first code block; scroll steps and the
  glide; and the Olm repair for a sender whose devices were not yet known (against the
  server).

## Dependencies

- No change: the lock file was not refreshed. `matrix-sdk`, `matrix-sdk-ui`,
  `matrix-sdk-base` and `matrix-sdk-indexeddb` stay pinned at `=0.20.0`.
- syntect 5.3.0 adds its `dump-load` feature (to read the grammars the browser fetches) and
  keeps `default-syntaxes` for the terminal build only.
