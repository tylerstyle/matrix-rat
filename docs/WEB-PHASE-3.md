# Web app, phase 3: the phone version (1.3.0)

**Status: draft.** Part of 1.3.0 ([`PLAN.md`](PLAN.md) §6.1, where the user's decisions stand;
this document does not reopen them). Written 2026-11-30 from the code at `v1.2.0`
(`1eef3ec`; this branch is `main` at `52fea8c`, which adds only a review-log row). Phase 2
([`WEB-PHASE-2.md`](WEB-PHASE-2.md), released in 1.2.0) put the real app into a browser and
onto phones. Phase 3 makes it a phone app: the screen shaped around the keyboard, the
matrix-sdk 0.20 items the user chose, and a few things the phone tests showed.

The facts below come from a read-only research on 2026-11-30: the code at `1eef3ec`; the
crate sources of `matrix-sdk` and `matrix-sdk-ui` 0.20.0, `matrix-sdk-indexeddb` 0.20.0,
`ruma-events` 0.36.0, `ruma-client-api` 0.26.0 and ratzilla at `2f6f7ef`; unauthenticated
requests to `matrix-client.matrix.org`; and the published `gh-pages` wasm (18 003 595 bytes).
Nothing was built or run for it. A claim without a file and line was not checked in code.

## Decisions so far

The user's of 2026-11-27 ([`PLAN.md`](PLAN.md) §6.1): 1.3.0 is the phone version, with only
the message field and the last messages while the keyboard is open; the items from
matrix-sdk 0.20 (image packs, room info, the doctor).

The user's of 2026-11-30:
- Items A, B2, B3 and B4 are agreed, to be worked "the way it was over the weekend": this
  document first, then bounded steps (the coding agent codes, the other reviews, the build
  and tests run on the test machine, all local).
- **D1, all of candidates 1 to 6 are in 1.3.0** ("do all, time is irrelevant"). Every step
  below is approved.
- **D2, previews stay local.** `github.io` serves only releases from now on. The user tries
  previews on an iPhone and an iPad over the local network, against a server on the test
  machine (HTTPS through Caddy's internal CA, one LAN port; matrix-claude sets it up once
  the user says so). So no preview shares the release's origin and no `mr-next.` namespace
  is needed (see "Not in 1.3"). `web/tools/check_live_version.py` and the preview path of
  `web/publish-preview.sh` stay as they are for now; whether to retire them is a later
  question.
- **D3, the ratzilla patch lives in our repository** (`web/vendor/ratzilla/`). A
  `web/vendor/ratzilla/PATCHES.md` lists each change and why. At every ratzilla update we
  check each entry against upstream and drop our change once upstream has fixed it.
- **D4, resolved:** the user tries item A (with D5) on the local server as soon as it is
  built, before the rest.
- **D5, a setting for phones: "Enter: new line (default) / send".** Designed below.

Still open with the user:
- **Real pictures in the browser in 1.3.0** (proposed by matrix-claude, **pending the
  user's veto**): moved up from phase 4; pictures in the timeline and the viewer drawn as a
  canvas over the grid cells, as 1.2's picture avatars are. Its own section and step below.
- **D6, invite blocking** (`m.invite_permission_config`): the user dropped it from 1.3.0,
  and was then told that `matrix.org` supports it today. Open; what the research found is
  kept under "Later".
- The local server's setup (above) waits for the user's word.

## The items

### A. The layout while the keyboard is open (approved; size M)

The user's wish: with the keyboard open, the message field and the last two or three
messages, without the top bar or the room list; on the user's iPhone only the field is left
("you can't design away that iOS flaw").

**Detection.** `HardwareKeyboard::observe_viewport` (`web/src/field.rs:82-106`) already
decides `soft_open` from `full_height - visualViewport.height >= SOFT_KEYBOARD_SHRINK_PX`
(120 px, `field.rs:25`) at normal zoom. It uses only what Enter in the field needs, and it
misses a page that loads or turns with the keyboard already open. New: the baseline becomes
`full_height.max(window.innerHeight)`, since iOS shrinks only the visual viewport and
Android's Chrome (`interactive-widget=resizes-content`, `web/index.html:19`) shrinks both,
and the result counts only on a coarse pointer, so a narrow desktop window never hides the
bar. It is a pure function over samples, tested natively; the shell reads
`visualViewport.height` only, never `#term`'s, so hiding the bar cannot feed back.

**The page.** `body.mr-kb-open` hides the top bar (`#bar`, 32 px where the pointer is a
finger, `web/style.css:150`, about two rows) unless the update prompt or a note is showing
in it, and then calls `dom::dispatch_resize()` (`web/src/dom.rs:433`), so ratzilla measures
again. The shell tells the engine with one new `ShellCommand::SoftKeyboard(bool)`.

**The engine.** `App.soft_keyboard` (always false in the terminal). With
`compact_kb = soft_keyboard && narrow && chat_visible && !overlay_open`, in
`ui::draw` (`engine/src/ui/mod.rs:90-139`):
- `rooms_bar::height` (`ui/rooms_bar.rs:38-57`) is 0 and the idle status line
  (`status::height`) is 0; a toast, offline, an error, a recording or an urgent notice keeps
  it.
- `composer::height` caps its text rows (`MAX_TEXT_ROWS = 6`, `ui/composer.rs:12`) at two or
  three, so two or three message rows stay when the screen has eight rows or more.
- Below that the existing guards (`show_keybar`, `chat_fits_keybar`) drop the key bar first,
  then the messages; the composer and the Send block stay, so a short iPhone viewport ends
  with the field alone.
- A popup leaves `compact_kb` and keeps today's sizing (`shrinks_composer`,
  `POPUP_MIN_HEIGHT = 6`); with the bar hidden it gains two rows.
- The height refit is in already: the draw keeps the selected message or the newest in view
  across a height change (`ui/timeline.rs:1943-1949`, 1.2).

**Risks.** The order hide, resize, measure, `Resize`, `SoftKeyboard`, one draw; the avatar
canvases and the field's overlay rectangle must follow it. The keyboard's closing animation
(about 250 ms) must not leave the bar hidden. An update prompt that arrives while typing
brings the bar back. **Tests.** Native: `soft_open` for iOS-shaped (`innerHeight` fixed) and
Android-shaped (both shrink) samples, and zoom. Snapshots at 41×11, 41×8, 36×6 and 36×4 with
`soft_keyboard` on, with a draft, a popup and a toast. Headless: 390×844 to 390×300 with the
composer focused. By hand: an Android phone (portrait and landscape) and the user's iPhone
(Safari and the home-screen app).

### D5. The setting "Phone Enter" (approved; size S)

On a phone the soft keyboard's Return inserts a line break and only Send sends
(`field.rs:385-417`, `attrs_for` at `field.rs:268-277`). The setting turns Return into Send;
the default stays the line break.

**Where it lives.** `Config.phone_enter` (`engine/src/config.rs`), `"newline"` (default) or
`"send"`, in the browser's `mr.config` like the other settings, shown in the debug output as
the name of the enum only. A row `Setting::PhoneEnter` (`engine/src/modal.rs:630`, `:693`,
group "Behaviour", label "Phone Enter", values "new line" and "send") with a palette entry as
every row has. **The terminal is untouched:** `engine/src/platform.rs` gets a list beside
`BROWSER_HIDDEN_SETTINGS` (`platform.rs:69`) of rows only the browser offers, so the row, its
palette entry and its help line do not exist in the terminal, and a `phone_enter` in a
native `config.toml` is read and ignored there, as the browser ignores the fields of
`config.rs:54-98` that have no row. The inventory tests take the list, so the two lists
cannot drift. The shell reads it through `App::phone_enter_sends()`.

**The field.** The setting changes only the composer on a coarse pointer with no hardware
keyboard (`!hardware_keyboard.is_active()`); a hardware Return, a fine pointer, the one-line
fields and the secret fields stay as they are.
- `attrs_for` sets `enterkeyhint` to `send` instead of `enter` for the composer;
  `TextField::sync` (`web/src/field_dom.rs:293`) writes it on every change, so no reload.
- `route_field_key` (`web/src/field.rs:385-417`): with the setting on, a plain Return goes
  to the engine as `ShellCommand::Submit` (`engine/src/app/text_field.rs:1266-1272`, which
  does nothing for an empty draft, so no line break appears either), with `preventDefault`
  and `GestureFocus::Preserve`, so the keyboard stays as it is. An open completion still
  takes Return for itself (`field.rs:397`), as does a Ctrl or Alt chord.
- `beforeinput_action` (`field.rs:479-506`) does the same for the keyboards that report
  Return as `insertLineBreak`, `insertParagraph` or `insertText("\n")` with no useful
  `keydown` (`keyCode` 229): composing is left alone; a latched Alt or Ctrl, then an open
  completion, then the setting decide, in that order.
- A line break stays reachable with the setting on, in two ways that need no new button:
  latch Alt on the key bar and press Return (Alt-Enter is the line break,
  `engine/src/keymap.rs:828-838`; the latched modifier goes with the Return, which today
  `beforeinput_action` does only for typed characters, so a line break joins them), or
  "Line break" in the composer's menu (`engine/src/menu.rs:892`, held by the inventory test
  `app/inventory.rs:358`). The Send block and the key bar do not change in either mode.

**Tests.** Native: the config round trip and the ignored native value; the browser-only list
(offered in the browser, never in the terminal); `attrs_for`; `route_field_key` and
`beforeinput_action` with the setting on and off, for Return with and without Alt, a
completion open, composing, an empty draft, and a hardware keyboard; the one-line and secret
fields unchanged. Headless: the setting flipped at run time. By hand: Gboard and the iPhone
keyboard, each with the setting both ways.

### B2. Image packs through the SDK (approved; size M)

`matrix_sdk_ui::image_packs::image_packs(&Room, &SpaceService)`
(`matrix-sdk-ui-0.20.0/src/image_packs.rs:93`) gives the packs of the room and of the spaces
it is in, in the spec's order with `is_enabled_globally`, and
`Account::set_image_pack_enabled_globally(room_id, state_key, enabled)`
(`matrix-sdk-0.20.0/src/account.rs:1165`) turns a pack on for every room. We run a
`SpaceService` already (`engine/src/matrix/mod.rs:2183`) and the room list asks for
`m.room.image_pack` (`room_list_service/mod.rs:107`).

Our own loader (`engine/src/matrix/emotes.rs`, 954 lines) is not to be dropped. The SDK reads
only the stable events; the loader also reads `im.ponies.user_emotes`, `.room_emotes` and
`.emote_rooms` (`emotes.rs:40`, `:218`, `:335`, `:452-454`, `:608-619`), which Cinny and
FluffyChat still write, and it holds the limits the SDK has none of: 24 packs, 300 images a
pack, shortcodes up to 64 characters, `mxc://` addresses up to 255 and `sanitize_line`. So:
stable packs come from the SDK and then pass the same limits and cleaning; a slim loader
keeps the `im.ponies.*` forms, the stable pack winning on a clash; `EmotePack` keeps its room
id, state key and `is_enabled_globally`. New: "Use this pack in all rooms" (stable packs
only). **Risks:** silently losing the `im.ponies.*` packs; whether the test homeserver
delivers `m.room.image_pack` through the room list. **Tests:** native (the conversion, the
limits, the precedence); a server test (a pack in a room and in its space, the toggle, seen
from another room).

### B3. Room info: spaces and retention (approved; size S)

`SpaceService::joined_ancestors_of(&RoomId)` (`matrix-sdk-ui-0.20.0/src/spaces/mod.rs:420`)
gives the joined spaces a room is in, nearest first (in memory; empty for a room joined a
moment ago). `Room::effective_retention(true)` (`matrix-sdk-0.20.0/src/room/mod.rs:4368`)
asks `GET /_matrix/client/unstable/org.matrix.msc1763/retention/configuration`
(`ruma-client-api-0.26.0/src/retention/get_retention_configuration.rs:27`) and gives `None`
where the server has no such thing. `matrix.org` answered 404 on 2026-11-30, so the line is
not shown there; that is by design in the SDK and not an error. The loader in
`engine/src/matrix/manage.rs` adds both to room info with a timeout, never fatal;
`ui/roominfo.rs` shows "In spaces" and "Messages kept for …" and nothing otherwise.
**Tests:** native (the wording for minimum, maximum, both, none; wrapping at 36 and 41
columns); a server test (a space with a child room lists the space).

### B4. The doctor: disk the caches take (approved; size S to M)

`Client::get_store_sizes()` (`matrix-sdk-0.20.0/src/client/mod.rs:4403-4440`) returns all
five sizes on SQLite. On IndexedDB it returns `None` for the state, the crypto and the event
cache stores (`matrix-sdk-indexeddb-0.20.0/src/state_store/mod.rs:2190`,
`crypto_store/mod.rs:1772`, `event_cache_store/mod.rs:763`) and a size only for the media
store (`media_store/mod.rs:267`). So the browser's doctor shows what exists and adds
`navigator.storage.estimate()` for the whole origin (`StorageManager` is enabled,
`web/Cargo.toml:93`; the `StorageEstimate` feature is new). `Client::media_metrics()`
(`media_metrics.rs:85`) works on both backends (`media_store/mod.rs:275`) but walks the cached
events of every room (`media_metrics.rs:125-130`), on the one thread of the browser: it runs
only when the doctor is opened, asynchronously, under "measuring…" with a request generation
so an old answer is dropped, and it shows totals and counts only. `matrix-rat doctor` on the
command line runs before the profile is locked and opens no store (`src/main.rs:195`), so
the new rows belong to the in-app doctor. **Risks:** a very large cache blocks the page;
measure on the 4× slowed phone, and fall back to the media size and the estimate if it is
slow. **Tests:** native (the wording, a missing size, nothing private in `Debug`); a server
test (a cached picture gives a size above zero); headless (the doctor opens in `?demo` and
logged in).

### Candidates 1 to 6 (all approved by D1)

**1. A patched ratzilla in `web/vendor/ratzilla/` (size M; the rules are D3's).** Copy
`2f6f7ef` (MIT or Apache-2.0, as ours; keep both licence files, a line in `NOTICE`). Change
`dom.rs` and `utils.rs`: `set_inner_html` to `set_text_content` (`dom.rs:173`, `:214`,
`:354`, `:362`; `utils.rs:26`); `set_attribute("style", …)` (`dom.rs:209`, `:215`, `:276`,
`:321`, `:355`, `:364`; `utils.rs:29`, `:143`) to the style object's `set_property`, with the
constant parts in `web/style.css` and a cell's last style remembered so an unchanged one is
not written; `Modifier::DIM` (`utils.rs:79-81`) by mixing the colour with the background
instead of `opacity: 0.5`; `contain: layout paint style` on the rows; the `beamterm` renderer
off by feature. `web/src/` writes no `style` attribute, `cssText` or `innerHTML` anywhere, so
afterwards `style-src-attr 'unsafe-inline'` can leave the policy (`web/index.html:12`,
`web/tools/check_dist.py:42`, and the test of `EXPECTED_CSP`). `web/Cargo.toml` names
`ratzilla = { path = "vendor/ratzilla" }`, not `[patch]`: the git source leaves `Cargo.lock`,
`allow-git` (`deny.toml:73`) and `outputHashes` (`default.nix:37`) go, and `./web/vendor`
joins the fileset in `default.nix`; with the renderer off the lock should also lose
`beamterm-*`, `glow`, `slotmap` and a second `hashbrown` (to check). **PATCHES.md** has one
entry per change: file and lines, what, why, the upstream issue if any, and "drop when
upstream does X"; at each update the entries are walked and the dropped ones struck out.
**Risks:** the style object under the stricter policy must be proved on a real Safari; `DIM`
on a transparent background needs a colour to fall back to; `GridBackend` (`web/src/shell.rs`)
needs one `<span>` a cell, `<pre>` rows and the id `term_ratzilla_grid`. **Tests:** native
(the style diff, the `DIM` mix); headless (no `securitypolicyviolation`, the existing suite,
and the 4× slowed scroll benchmark of 1.2: 25.8 ms a draw, before and after); by hand
(smoothness, `DIM` in both themes).

**2. Pictures decoded by the browser, and a smaller wasm (size M to L).** The published wasm
is 18 003 595 bytes: code 14 644 351 (81 %), data 3 264 141 (18 %). Known data: syntect's
two dumps of 360 KB each (whether both are linked wants a tool), the `emojis` tables (about
960 KB of generated source). **First step, with the user's OK on the test machine:**
`twiggy` on the file before `wasm-opt`. **2a:** received pictures and avatars through
`createImageBitmap` to a canvas and `getImageData`, the bitmap closed by a drop guard, and a
canvas scaling where the resize options are missing (Safari before 17); the limits stay
(`MAX_DOWNLOAD`, `browser_skip_download_reason`). **2b**, only if the numbers justify it:
`image` is also used for the thumbnails of sent photos (`engine/src/upload.rs:334-425`), so
dropping it needs a canvas `toBlob` there and a small frame type in place of `DynamicImage`,
after which `image` and `jpeg-decoder` are native-only; plus trimming syntect and the emoji
tables. **Risks:** the pixel round trip is premultiplied (invisible in half blocks); `toBlob`
takes a callback. **Tests:** native (fitting a size, the guard); headless (JPEG with an EXIF
turn, PNG, WebP, GIF, corrupt bytes; no growth over 50 decodes; the wasm's size before and
after); by hand (a 12 MP photo, an iPhone's HEIC).

**3. Phone feel (size M, seven small parts).** (1) Inertia after a swipe (`web/src/pointer.rs`,
`listen.rs`): a glide from the last touch samples that any new touch stops. (2) A settings
row "Text size" for `--mr-font-size` (`web/style.css:30`, now 15 px), then
`dom::dispatch_resize()`; no pinch to resize, 1.2 left pinch to the browser. (3) The Badging
API (`setAppBadge`, `clearAppBadge`) with the tab title's count, cleared on logout. (4) The
draft saved at once when the page is hidden (`visibilitychange`, `listen.rs:487`, and
`pagehide`). (5) After a return from the background (`visibilitychange`, `online`,
`pageshow`), a nudge to the sync, at most every two seconds (a bfcache `pageshow` reloads
already, `dom.rs:147`). (6) Every symbol the interface draws (the braille spinner,
`●◌○✕➤☰≡·›`, superscripts) against the bundled font's table, with a test in
`web/tools/test_tools.py`. (7) The same check as 1.2's for `mr.note` and the typed
homeserver in the back-forward cache. **Tests:** native (the glide, the step limits, the
badge text, the font coverage); headless (a glide, a draft saved when hidden); by hand.

**4. Input methods and hybrid devices (size S).** In 1.2 already: `interactive-widget`
(`web/index.html:19`), the skipping of key code 229 and composing (`web/src/keys.rs:62-70`,
`field.rs:336-357`), the field's value read at `compositionend` (`listen.rs:392-399`), and
Enter from a soft or a hardware keyboard (`field.rs:27-77`). Left: (a) Safari sends
`compositionend` before the confirming Enter without `isComposing`, so an Enter within 50 ms
of it is ignored; (b) the field's use follows the last `pointerType` (`listen.rs:836` reads
it), not `(pointer: coarse)` alone, so an iPad with a keyboard or a touch laptop gets the
field for a finger and not for a mouse; (c) the cell under a tap is taken at `pointerdown`,
so a keyboard rising under the finger cannot move it; (d) the value read again one tick after
`compositionend`, cancelled by Send, Esc or a room change, so a late read can never bring
back text that was sent. **Tests:** native (10 ms against 60 ms, mouse against touch, the
cancel); headless (synthetic composition and pointer events); by hand (Gboard; the iPhone with
a CJK keyboard).

**5. Calls, step 0 (size S).** All in matrix-sdk 0.20.0: `Room::has_active_room_call`,
`active_room_call_participants`, `make_decline_call_event`,
`Client::subscribe_to_call_decline_events`, and the timeline items for an invite and a
notification (`engine/src/matrix/convert.rs:887` shows "started a call" already). New: a line
"call in progress · N people" and a mark in the room list, a notice when a call rings,
"Decline", and a key that opens the call in the browser ([`PLAN.md`](PLAN.md) §6.2). No
media, no new crate, both apps. **Tests:** native (the line, Decline); a server test with an
`m.call.member` event.

**6. Small extras (size S each, both apps).** *Previous room:* the last room on `App`, left
rooms skipped. *Jump to date:* `ruma_client_api::room::get_event_by_timestamp::v1` (Matrix
1.6) to the existing jump to a distant message, with `/goto YYYY-MM-DD` and a palette entry;
`M_NOT_FOUND` is a plain note. *Who reacted:* `matrix-sdk-ui` hands out the senders
(`ReactionsByKeyBySender`, `event_item/mod.rs:201`, `:876-888`) and our `model::Reaction`
keeps only key, count, own and failed (`model.rs:62`); fetch them when Details opens, leave
out ignored users, at most 20 an emoji, and keep ids out of `Debug`.

### Real pictures in the browser (proposed, pending the user's veto; size M)

In 1.2 a picture is drawn in half blocks (`engine/src/images/halfblocks.rs`; the cells are
`▀`, `▄` and spaces with two colours). Proposed for 1.3.0: the real picture, in the
timeline and in the viewer, as a canvas over the cells reserved for it, on top of
candidate 2a's decoding. The way is the one 1.2's picture avatars already go: one `<canvas>`
for each placement in `#avatars` (`web/style.css:181-203`: `z-index: 2`, `pointer-events:
none`, the place set through the custom properties `--mr-av-x`, `-y`, `-w` and `-h` times
the cell size, so no `style` attribute and no `blob:` or `data:` address), reconciled by
`web/src/avatars.rs` and `avatars_dom.rs` and synced after each draw
(`web/src/shell.rs:1208-1210`) from `App::avatar_placements()` and `App::avatar_rgba()`.

**Cells and the contract.** The cells are reserved already: the timeline gives each picture
its rows (`engine/src/ui/timeline.rs:2120-2150`, at most 40×12 cells,
`engine/src/images.rs:46-51`) and the viewer fits one into the window
(`engine/src/ui/image.rs:525-540`, `fit_cells`). Both assume a cell of 10×20 pixels
(`NOMINAL_FONT`, `images.rs:203`); the shell hands the engine the measured cell size
(`cell_size_css_px()`, `web/src/shell.rs:1199`) so a picture's box has its own proportions.
New: `PicturePlacement { id, x, y, width, height, skip, total_rows, kind }` with `kind` an
inline picture (with or without the play mark of a video) or the viewer, recorded while
drawing and emptied at each frame (`ImageStore::begin_frame`, `engine/src/images/store.rs:729`),
with `App::picture_placements()`, `App::picture_rgba(id)` and a way to report a canvas that
could not be made. The `id` is an opaque number, never an `mxc://` address or an event id.
A placed picture clears its cells to the row's background with the sentinel the avatars use
(`BROWSER_AVATAR_SENTINEL`, `engine/src/ui/image.rs:181-246`), so a sticker with transparent
parts shows no blocks through it.

**Scrolling.** A placement carries the visible rectangle and `skip`, the rows scrolled out
above (`timeline.rs:2126-2142`). Canvases are reused by key (id, `skip`, visible rows, total
rows, as `CanvasKey` in `web/src/avatars.rs:63-70`), so scrolling a picture whole into view
moves only a custom property. A picture cut at the top or bottom shows the matching band of
the image; unlike an avatar it is never cropped to fill (`cover_crop`, `avatars.rs:211`):
it keeps its proportions. The play mark of a video (`ui/image.rs:76-84`) is drawn into the
canvas, since the canvases lie above the grid.

**What covers a picture.** `covered` already holds a picture back while a popup, the help or
the viewer is open (`timeline.rs:2108`). Over the picture itself, a corner pill or the
completion list is tested today at the picture's first cell only (`timeline.rs:2145`), enough
for a terminal's transmission and not for a canvas: it becomes a test of the whole
rectangle. `occlude_browser_avatars` (`ui/image.rs:252`, called at `ui/mod.rs:214`) and
`verify` (`ui/image.rs:571`, last in the frame, `ui/mod.rs:284`) take the pictures as they
take avatars: a placement whose cleared cells were drawn over is dropped, so a canvas never
shows above a popup, menu, toast or pill.

**The viewer** (`ui/image.rs:460-567`) places one picture inside its frame. The canvases do
not take the pointer (as `#avatars`), so a tap reaches the backdrop and closes it
(`ui/image.rs:519`), and a pinch stays with `#term` (`touch-action: pinch-zoom`,
`web/style.css:173`). The ceilings made for half blocks rise with the decoding of 2a:
inline from 160×120 to 640×480 (`BROWSER_THUMBNAIL_PIXELS`, `THUMBNAIL_PIXELS`,
`images.rs:53-57`), the viewer from 480×360 to the window's device pixels, at most
`BROWSER_MAX_DECODE_SIDE` (2048, `images.rs:74`).

**Memory.** The cache stays at 16 MB (`store.rs:50`) and the viewer's one picture goes when
it closes. A canvas's store is the visible device pixels and never more than the source's
(`backing_size`, `avatars.rs:183-207`); a canvas exists only while its picture is on
screen and is set to zero size before it is removed (`avatars_dom.rs:57-59`, `:179-189`).
`MAX_DOWNLOAD` (20 MB) and `browser_skip_download_reason` (`images.rs:64`, `:133-162`) stay.

**The blocks stay as the fallback:** while a picture decodes, where a canvas or its context
cannot be made (reported to the store, which retries after a cooldown that doubles, as for
avatars: `store.rs:80-81`), where half blocks are chosen (`images = "halfblocks"`), and in
the terminal. Custom emoji stay as they are in 1.3.

**Risks.** A canvas above something drawn later; blocks showing through a sticker; the
memory of a retina viewer on a phone. **Tests.** Native: the keyed reconciliation, the band
of a clipped picture with no crop, the occlusion and verification, the retry cooldown.
Headless: a photo, a sticker with transparency and a video in the timeline; scrolling them
half out of view; a popup and a pill over them; the viewer opened and closed by a tap; no
canvas left after 50 pictures. By hand: sharpness on an iPhone, pinch in the viewer, scroll
smoothness on both phones.

### Later: invite blocking (D6, open)

`m.invite_permission_config` (MSC4380, stable in Matrix 1.19; `ruma-events-0.36.0/src/invite_permission_config.rs`), content `{"default_action": "block"}` or `{}`. The SDK has
`get_`, `fetch_`, `set_` and `observe_invite_permission_config`
(`matrix-sdk-0.20.0/src/account.rs:1213-1286`). On 2026-11-30 `matrix.org` listed versions up
to `v1.17` yet advertised `org.matrix.msc4380.stable: true` in `unstable_features`, so
support must be tested as "version 1.18 or later, or that flag". The row would be greyed
with the reason where the server does not say so.

### Carried over from 1.2.0

When `web/tools/` is first touched (the ratzilla step, which edits `check_dist.py`),
`communicate_after_stdin_closed` in
`web/tools/test_tools.py` closes an open stdin itself, and `test_tools.py` runs on Python
3.12 as well as the newest. Independent of 1.3.0: `chrono` to `jiff` (about 14 places,
[`PLAN.md`](PLAN.md) §7).

## The steps

Each step merges on its own, as in [`WEB-PHASE-2.md`](WEB-PHASE-2.md) §7: the terminal app
unchanged except for what a step gives both, `scripts/check.sh` and `cargo deny --workspace
check` green, the headless check for web steps and the server tests for Matrix steps, and a
review by the agent that did not write it. matrix-agy codes every step unless matrix-claude
says otherwise; matrix-claude reviews, serves each step to the user's phones on the local
server and does the release. All steps are approved (D1) once this document is merged; the
one marked "proposed" waits for the user's veto.

1. **The keyboard layout and the setting "Phone Enter"** (A and D5; both change
   `web/src/field.rs`, so one step). The user tries it on the local server as soon as it is
   built, before the rest (D4).
2. **The doctor's store sizes** (B4).
3. **Room info: spaces and retention** (B3).
4. **Image packs through the SDK** (B2; `im.ponies.*` kept, the limits and cleaning kept).
5. **The patched ratzilla** (candidate 1), with its PATCHES.md and the CSP tightened, and
   the Python tools' carry (the first step to touch `web/tools/`).
6. **`twiggy` numbers, then pictures decoded by the browser** (candidate 2a).
7. **Real pictures in the browser** (proposed, pending the user's veto): canvases over the
   cells, on top of step 6, with the blocks as the fallback.
8. **A smaller wasm** (candidate 2b, if the numbers of step 6 justify it): thumbnails of
   sent photos through a canvas, `image` and `jpeg-decoder` native-only, syntect and the
   emoji tables trimmed.
9. **Phone feel, part 1:** inertia, text size, the glyph check (candidate 3).
10. **Phone feel, part 2:** badge, draft on hide, nudge after a return, the note audit.
11. **Input methods and hybrid devices** (candidate 4).
12. **Calls, step 0** (candidate 5).
13. **Small extras:** previous room, who reacted, jump to date (candidate 6).
14. **1.3.0:** checks on the user's phones against the local server, the version in
    `[workspace.package]`, [`PLAN.md`](PLAN.md), the README, the gate, the server tests, the
    Nix build, the headless check on the release commit, the reviewer's release check
    (matrix-agy), the tag, GitHub, Pages (the release only) and the NUR.

## Risks

- **One thread.** `media_metrics` and picture decoding run where the screen is drawn; both
  are on demand and measured on the slowed phone before they stay.
- **The keyboard layout** depends on two browsers that report the keyboard differently; it is
  tested on a real iPhone and a real Android phone, not only headless.
- **Real pictures:** a canvas left above a popup or pill that drew later; blocks showing
  through a sticker's transparent parts; the memory of a retina viewer on a phone. The
  tests of the section catch the first two; the third is measured on the phones.
- **ratzilla's style object under the stricter policy, `DIM`, and `GridBackend`'s shape**
  (candidate 1): proved on a real Safari before the policy changes.
- **`im.ponies.*` packs** lost by taking the SDK's loader whole (B2).
- **`createImageBitmap`** differs between browsers and Safari versions (candidate 2).
- The security rules of [`WEB-PHASE-2.md`](WEB-PHASE-2.md) §8 hold: no inline script, the
  strict policy, nothing from another origin, `textContent` only for our own text, one
  grapheme a cell, and nothing private in a log, a note or an error.

## Not in 1.3

- **A preview namespace (`mr-next.`).** The research mapped every storage, lock and
  notification-tag name a preview would have to prefix (the IndexedDB stores, `mr.*` in
  `localStorage` and `sessionStorage`, the Web Locks, the tags, the service worker's cache).
  It is not needed while previews stay local (D2): none shares the `github.io` origin with
  the release, so a store a preview's newer SDK migrated cannot reach the release's users.
  If previews ever return to that address, the work is a small step of its own and the
  research is where to start.
- Phase 4: voice (playing and recording), notifications while the app is closed (push), the
  app stores. Real pictures were phase 4 and are proposed for 1.3.0 above.
- Invite blocking (while D6 is open); QR login (`unstable-msc4388`); replacing the file of a
  sent message (`edit_with_attachment`); custom emoji as canvases; the rest of
  [`PLAN.md`](PLAN.md) §6.2.
- Moving the terminal-only code out of the engine, a Nix build of the web app, the headless
  check in CI, `WebGl2Backend`, Pages from Actions.

## Open questions

- **Real pictures in the browser in 1.3.0.** Proposed by matrix-claude; in the list as step
  7 unless the user vetoes it.
- **D6, invite blocking.** Dropped by the user, who was then told `matrix.org` supports it
  (`org.matrix.msc4380.stable`); the research is under "Later" until the user says.
- **The local server for phones** (HTTPS through Caddy's internal CA, one LAN port): waits
  for the user's word. Whether `web/publish-preview.sh`'s preview path and the matching mode
  of `check_live_version.py` are retired is left for later.
