# Web app, phase 3: the phone version (1.3.0)

Part of 1.3.0 ([`PLAN.md`](PLAN.md) §6.1, where the user's decisions stand; this document
does not reopen them). Written 2026-11-30 from the code at `v1.2.0` (`1eef3ec`; this branch
is `main` at `52fea8c`, which adds only a review-log row), and revised the same day after the
user's final answers and matrix-claude's review. Phase 2
([`WEB-PHASE-2.md`](WEB-PHASE-2.md), released in 1.2.0) put the real app into a browser and
onto phones. Phase 3 makes it a phone app: "Enter on phones" and mobile input fixes, the
matrix-sdk 0.20 items the user chose, and a few things the phone tests showed.

The facts below come from a read-only research on 2026-11-30: the code at `1eef3ec`; the
crate sources of `matrix-sdk` and `matrix-sdk-ui` 0.20.0, `matrix-sdk-indexeddb` 0.20.0,
`ruma-events` 0.36.0, `ruma-client-api` 0.26.0 and ratzilla at `2f6f7ef`; unauthenticated
requests to `matrix-client.matrix.org`; and the published `gh-pages` wasm (18 003 595 bytes).
Nothing was built or run for it. A claim without a file and line was not checked in code.

## Decisions so far

The user's of 2026-11-27 ([`PLAN.md`](PLAN.md) §6.1): 1.3.0 is the phone version, with the
items from matrix-sdk 0.20 (image packs, room info, the doctor); the compact keyboard
layout was later dropped on 2026-11-30 after testing on the phones (see section A below).

The user's of 2026-11-30:
- Items B2, B3 and B4 are agreed (item A was built in step 1 and dropped on 2026-11-30),
  to be worked "the way it was over the weekend": this document first, then bounded steps
  (the coding agent codes, the other reviews, the build and tests run on the test machine,
  all local).
- **D1, all of candidates 1 to 6 are in 1.3.0** ("do all, time is irrelevant"). Every step
  below is approved.
- **D2, previews stay local.** `github.io` serves only releases from now on. The user tries
  builds on an iPhone and an iPad over the local network (see "Testing places" under "The
  steps"). So no preview shares the release's origin and no `mr-next.` namespace is needed
  (see "Not in 1.3"). `web/tools/check_live_version.py` and the preview path of
  `web/publish-preview.sh` stay as they are for now; whether to retire them is a later
  question.
- **D3, the ratzilla patch lives in our repository** (`web/vendor/ratzilla/`). A
  `web/vendor/ratzilla/PATCHES.md` lists each change and why. At every ratzilla update we
  check each entry against upstream and drop our change once upstream has fixed it.
- **D4:** the user asked for a local build of step 1 (originally A and D5) to check before
  the rest; after testing on the phones on 2026-11-30, A was dropped and D5 stays. Its
  build goes to the local test server, never to `github.io`.
- **D5, a setting for phones: "Enter on phones", new line (default) or send.** Designed
  below.
- **D6, invite blocking is dropped** ("I already answered to drop it"), final. The research
  is kept under "Dropped" below.
- **Real pictures in the browser are in 1.3.0** ("take the real pictures in like
  suggested"): moved up from phase 4. Its own section and step below.

Nothing is open on the original 1.3 scope (D1 to D6, real pictures, local server); the
phone key bar's layout choices from the 2026-11-30 iPhone round are open on mock-ups (see
section A2 and "Open questions").

## The items

### A. The layout while the keyboard is open (built in step 1; dropped 2026-11-30)

Built in step 1 (hiding `#bar`, the rooms bar, and the idle status line and capping the
composer when the soft keyboard was open over a focused field) and **dropped by the user
on 2026-11-30** after testing on the phones: hiding and showing the top bar twitched and
felt laggy for only a few pixels, and landscape on iPhone in a browser tab has no room
anyway. When the keyboard opens, the screen simply gets shorter as in 1.2.0 — nothing
hides, nothing jumps.

### D5. The setting "Enter on phones" (approved; size S)

On a phone the soft keyboard's Return inserts a line break and only Send sends
(`field.rs:385-417`, `attrs_for` at `field.rs:268-277`). The setting turns Return into Send;
the default stays the line break.

**Where it lives.** `Config.phone_enter` (`engine/src/config.rs`), `"newline"` (default) or
`"send"`, in the browser's `mr.config` like the other settings, shown in the debug output as
the name of the enum only. A row `Setting::PhoneEnter` (`engine/src/modal.rs:630`, `:693`,
group "Behaviour", label "Enter on phones", values "new line" and "send") with a palette entry as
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
- A line break stays reachable with the setting on, in ways that need no new button. A
  long press on the box opens the composer's menu only while the field is *not* focused;
  with the keyboard up the long press belongs to Android's own text selection, and that
  stays so (the OnePlus run of 2026-11-30 showed it). So, with the keyboard up: latch Alt
  on the key bar and press Return (Alt-Enter is the line break,
  `engine/src/keymap.rs:828-838`; the latched modifier goes with the Return, which today
  `beforeinput_action` does only for typed characters, so a line break joins them), or
  "Line break" in the command palette (☰ on the key bar): the palette offers it while
  the composer has the text focus, runs it at the caret, and the keyboard stays up with the
  field focused. With the keyboard down, "Line break" in the composer's menu
  (`engine/src/menu.rs:892`, held by the inventory test `app/inventory.rs:358`) goes in at
  the last caret the field had. The setting's hint names the two that work with the
  keyboard up: "Alt then Return, or Line break in the palette (☰)". The Send block and the
  key bar do not change in either mode.

**Tests.** Native: the config round trip and the ignored native value; the browser-only list
(offered in the browser, never in the terminal); `attrs_for`; `route_field_key` and
`beforeinput_action` with the setting on and off, for Return with and without Alt, a
completion open, composing, an empty draft, and a hardware keyboard; the one-line and secret
fields unchanged. Headless: the setting flipped at run time. By hand: Gboard and the iPhone
keyboard, each with the setting both ways.

### A2. The phone key bar and Send button (pending choice on mock-ups; size M)

Found by the user on an iPhone (`fabac9d`, 2026-11-30): the 1-row key bar's arrow chips
(`3×1` = `27 × 18 px`) are too small and narrow to press reliably, `☰` (`2×1` = `18 × 18 px`)
sits directly above the Send button where a missed tap opens the command palette, and the
key row touches the message box with no vertical buffer.

**Shared geometry (all options).** Measured cell metrics in the bundled 15 px DejaVu Sans
Mono font are `9.0156 × 18.0 px` (`1 : 1.997`, ~`1:2`).
- **Helper key height:** every key on the phone key bar (`engine/src/ui/keybar.rs`) is
  **3 rows tall (`54 px`)**, matching the standard single-line message box height (1 text row
  + top and bottom borders) and clearing the 44 pt / 48 dp touch-target guidelines. Keys
  render as solid filled tiles (`Role::Reaction` — `surface` fill, `11.26:1` dark / `16.68:1`
  light text contrast; elevating to `surface_high` for stronger tile-vs-gap contrast is an
  easy tweak if preferred), with labels vertically centred on the middle row and blank
  `Role::Text` gaps between tiles.
- **Text key widths:** `Paste` (`5` cols, shrinking to `Pst` `3` cols on narrow screens),
  `Esc` (`3`), `Tab` (`3`), `Ctrl` (`4`), and `Alt` (`3`) stay the width of their letters
  (`Esc Tab Ctrl Alt` with 1-col gaps = `16` cols).
- **Arrow key widths:** rectangular 3-row boxes, wider where horizontal room allows:
  `5×3` (`45 × 54 px`, exact centre `"  ←  "`) on wide screens (60-col one-pane), `4×3`
  (`36 × 54 px`) or `3×3` (`27 × 54 px`) at 41 cols depending on Option (a) vs (b) below,
  never narrower than `2×3` (`18 × 54 px`).
- **Send button (`➤`):** `engine/src/ui/composer.rs` (`SEND_BLOCK_WIDE` `7 → 6`,
  `SEND_BLOCK_HEIGHT = 3`). At **`6 × 3` cells** = **`54.1 × 54.0 px` (`1.002:1` square)**,
  Send matches the standard message box's height and is as wide as it is high (giving +1 col
  back to the message box at 41 cols; stays 3 rows tall and bottom-aligned when a multi-line
  draft grows the composer). Trade-off vs current `7 × 3` (`63.1 × 54.0 px`, `1.17:1`): `➤`
  is 1 cell wide, so inside 6 cols it sits 0.5 cell (`4.5 px`) left of geometric centre
  (`"  ➤   "`) instead of dead-centre (`"   ➤   "`). Below `36` cols, `SEND_BLOCK_NARROW`
  stays `5 × 3` (`45.1 × 54.0 px`).
- **Hit targets and short-screen degradation:** each helper tile's `HitId::KeyBar` covers
  its full 3-row height (splitting horizontal 1–2 col gaps between neighbours, never crossing
  vertically into the margin row). Margin rows carry `HitId::Overlay` so a stray tap between
  the keys and the message box / Send is inert. On short screens (landscape + soft keyboard
  or tall popups), vertical layout sheds space in order: top margin row (if Reading 2) →
  bottom margin row → key bar height `3 → 1` row → bottom 1-row fallback above status line
  (same as `100×8` today). The terminal app (`key_bar == false`) is untouched.

**Choice 1 — Moving `☰` away from Send:**
- **Option (a): `☰` moves into the bottom bar (status line), far left.** Frees `3–4` cols on
  the key bar (9 keys remain), so at **41 cols** arrows grow to **`4 × 3` (`36 × 54 px`)**
  while keeping the 2-col `Pst`–`Esc` safety gap (`Pst  Esc Tab Ctrl Alt  ← ↑ ↓ →` = 41 cols
  exact), at **60 cols (one-pane)** arrows are `5 × 3` (`45 × 54 px`) ending 6 cols left of
  Send, and at **60 cols (two-pane, 36-col chat)** arrows stay `3 × 3` (`27 × 54 px`). On the
  status line, a 4-col `" ☰ "` tile (`Role::Reaction`) sits pinned at far left (maximally far
  from bottom-right Send, reserved even during toasts), and the duplicate `"☰ rooms"` status
  hint is dropped on phones while the top `" ☰ Rooms "` bar is shown so `☰` has one meaning.
  *Trade-off:* `" ☰ "` in the 1-row status bar is `36 × 18 px` (1 row tall) rather than 3 rows
  tall, and is dimmed behind modals (where `Esc` on the key bar closes the modal).
- **Option (b): `☰` and `Paste` swap places on the key bar.** All 10 keys stay 3 rows (`54 px`)
  tall: `" ☰ "` (`4 × 3` = `36 × 54 px`, 6× the old target area) moves to far left away from
  Send, and `Paste`/`Pst` moves to far right above Send (dimmed and inert whenever no text
  target is focused; accidental tap while typing only triggers paste rather than opening a
  full-screen modal). Status line is untouched. *Trade-off:* at **41 cols**, arrows fit at
  **`3 × 3` (`27 × 54 px`)** (`4+1+16+1+15+1+3 = 41`), and at **60 cols (two-pane, 36-col
  chat)** arrows must shrink to `2 × 3` (`18 × 54 px`).

**Choice 2 — Margin between helper keys and message box (two readings of the user's note):**
- **Reading 1 (recommended):** **1 blank inert row (`18 px`) below** the 3-row key bar down
  to the message box + `6×3` Send block, and `0` blank rows above (the timeline's bottom
  border `╰───╯` already separates messages from the key bar). Leaves 12 message rows inside
  borders on a `41×23` keyboard-open screen.
- **Reading 2:** **Symmetric 1 blank inert row (`18 px`) above AND 1 blank inert row (`18 px`)
  below** the 3-row key bar, floating the helper keys evenly between the timeline border and
  the message box. Leaves 11 message rows inside borders on `41×23`.
- *(Note: a 2-row `36 px` gap below is possible if 1 row still feels tight on a real thumb;
  a literal 3-row `54 px` blank band would eat too many message rows when the keyboard is up
  and is not recommended.)*

Engine snapshots of both options and both margin readings at `41` and `60` columns in
`rat-dark` and `rat-light` live in `.claude/agy/mockups-keybar.md`; implementation waits for
the user's choice. **Tests (once chosen):** native layout/cascade/hit/margin-inertness tests,
updated phone snapshots (41, 36, 60 cols, dark & light, multi-line draft, short viewport),
and headless touch checks.

### A3. Drop the top bar (`#bar`) while running, and "Paste text" in password popups (approved; size M)

Approved by the user on 2026-11-30 ("It would make the online version, especially without
the browser UI feel more like the terminal version"; "Do as suggested" for password fields).

**1. Dropping `#bar` while the app is running (PCs and phones alike):**
- **Visibility:** `<div id="bar" hidden>` starts hidden (`#bar[hidden] { display: none; }`
  in `web/style.css`) and stays hidden for the whole life of a running `Shell`, giving
  `#term-wrap` 100% of the viewport height (matching the terminal app). `#bar` is unhidden
  (`dom::show_bar(true)`) **only while the app is stopped or showing `#overlay`** (panic
  hook, framed refusal, lock failure, another-tab takeover / `Use here`, failed start),
  positioned above `#overlay` (`inset: var(--bar-height) 0 0 0`) so `#bar-version`,
  `#bar-note`, and `#bar-reload` remain reachable even after a panic. When `#overlay` hides
  and `Shell` starts (`dom::hide_overlay()`), `#bar` hides again. `<meta name="theme-color">`
  follows `colors.bg` (the top pixel of the grid) rather than `colors.surface`.
- **Version in Help and Doctor:** `App` holds an optional browser build suffix
  (`set_preview_commit`, sanitized from `<meta name="preview">`, never private data).
  - **Help (`engine/src/ui/help.rs`):** draws `" matrix-rat <version> "` (with
    `" · preview <commit>"` on preview builds, shortened cleanly on narrow screens) in the
    top-right border title of the Help popup (zero extra rows; shown in both apps).
  - **Doctor (`engine/src/doctor.rs`):** already renders `matrix-rat: <version>` in both
    browser and terminal sections (`doctor.rs:507`, `:553`); includes the preview commit
    suffix when present.
- **Update offer and page notes in the engine's status line (`engine/src/ui/status.rs`):**
  - `App` gains `UpdateBanner` (`None`, `Offer`, `AfterSending`, `Updating`) and a
    browser-only persistent `page_note: Option<&'static str>` (`set_update_banner`,
    `set_page_note`; `Debug` prints only presence/variant).
  - `web/src/service_worker.rs` keeps updating `#bar-update` / `#bar-reload` (for stopped
    mode) AND mirrors every `Prompt` transition into the running `Shell`'s
    `App::set_update_banner` (synced on `Shell::start` as well). Startup notes (`ONE_TAB`
    when Web Locks are absent, and invalid-config fallback in `shell.rs`) set both
    `#bar-note` and `App::set_page_note`.
  - In `engine/src/ui/status.rs`: an active toast keeps priority; next comes
    `UpdateBanner` (`Offer` draws `"Update available"` / `"New build"` + bold accent pill
    `" Reload "` with `HitId::UpdateReload`, fitting on a single row at both desktop and
    36–41 col phone widths by yielding right-side buttons/prefix as `FullWidthToast` does;
    `AfterSending` draws `"Updating when sending is done…"` / `"Updating after send…"`;
    `Updating` draws `"Updating…"`). Next comes `page_note` in `Role::Banner` (yielding
    buttons when narrow). Existing idle status-line items are otherwise untouched.
  - **Tappable/clickable + keyboard reachable:** tapping or clicking `HitId::UpdateReload`
    emits `OsRequest::ApplyUpdate` → `service_worker::choose_update()`. From the keyboard,
    browser-only `Action::ApplyUpdate` (`BROWSER_ONLY_ACTIONS` in `engine/src/platform.rs`,
    absent in the terminal) is offered in the Command Palette (`Ctrl-P` / `☰`, `"Reload for
    new build"`, aliases `"reload"`, `"update"`, `"new build"`) whenever
    `UpdateBanner::Offer` is active, emitting the same `OsRequest::ApplyUpdate`. While the
    app is stopped, HTML `#bar-reload` stays clickable and keyboard-focusable (`Enter` /
    `Space` / `Escape`).
- **Tests:** native tests for Help/Doctor version formatting, status-line update offer &
  page note rendering + `HitId::UpdateReload` + `Action::ApplyUpdate` palette entry
  (browser-only, absent in terminal) + narrow phone fit; snapshots; headless smoke keeping
  the full `SMOKE_NEXT` two-build update path (hidden `#bar` while running, version in Help,
  status-line update offer on desktop and 360 px phone, keyboard reload via palette, stopped
  `#bar` visibility on takeover).

**2. `" Paste text "` button in the three browser password popups:**
- Extends the recovery popup's browser-only `" Paste text "` row (`HitId::PasteText` →
  `request_clipboard_paste()` synchronously inside the tap/click gesture) to the three
  password-bearing browser popups:
  1. `Modal::Login` (`engine/src/ui/modal.rs`): full login and `ReauthKind::Password`
     (hidden while busy and hidden on `ReauthKind::Browser` which has no password field).
     Placed on the bottom row of the popup (both spacious and short-screen layouts).
  2. `Modal::Verify` (`engine/src/ui/verify.rs`): `PopupKind::SetUp` when the UIAA password
     field is shown (`has_field == true`, i.e., `password.is_some() && !state.setting_up`).
  3. `Modal::Sessions` (`engine/src/ui/devices.rs`): `SessionStage::SignOut` when the UIAA
     password field is shown (`sign_out.typing() && sign_out.password.is_some()`).
- If focus sits on a button in `Modal::Login` or `Modal::Verify` when `" Paste text "` is
  tapped, `HitId::PasteText` focuses the popup's Password field first so the paste lands
  predictably (when another text field in `Modal::Login` is focused, it pastes into the
  focused field). Plain-text modals (`Join`, `Direct`, `Invite`, `Rename`) and the terminal
  app stay untouched.
- **Tests:** native unit tests + browser/terminal contrast assertions + snapshots for all
  three popups (wide and narrow, busy vs ready); headless smoke verifying `"Paste text"` on
  the browser login screen.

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
960 KB of generated source). **First step:** `twiggy` on the file before `wasm-opt`
(`nix-shell -p twiggy` on the test machine, never on the server; it needs no further OK).

**2a, pictures in messages decoded by the browser** (avatars and custom emoji stay as they
are: 96×96 and 64×64). The memory is the point: wasm's linear memory never shrinks, so a
large RGBA buffer made inside wasm raises the tab's memory for its whole life. So the pixels
never go through wasm:
- The worker (`engine/src/matrix/media.rs:460`, `load`) downloads as now (a server thumbnail
  where it can, at most `MAX_DOWNLOAD`, `images.rs:64`) and reads the **declared size from
  the header** (below). Within the limits it hands the compressed bytes, a target size and an
  opaque number to the shell and drops them; they are not decoded in wasm.
- The shell decodes with `createImageBitmap(blob, { resizeWidth, resizeHeight })`, so the
  bitmap is the target size at once (a canvas scaling where the options are missing: Safari
  before 17), and keeps it in a map by that number. It tells `App` only the number, the
  original size and the bitmap's size.
- A canvas gets its pixels from the bitmap with `drawImage`, never through `ImageData`
  (see "Real pictures in the browser"). RGBA enters wasm only for the half blocks (the
  fallback), at today's small size (`BROWSER_THUMBNAIL_PIXELS`, `BROWSER_FULL_PIXELS`,
  `images.rs:57`, `:62`), taken from the bitmap through a small canvas on demand.
- **Budgets** (below, in the pictures section) are measured on the 4×-slowed phone profile.

**The guard stays.** `DecodeLimits::BROWSER` (`images.rs:97-102`) guards every decode today;
`createImageBitmap` has no limit of ours, so the check moves in front of it. The Rust side
reads the size from the file's header only (in 2a through `image`, which reads dimensions
without allocating pixels; after 2b took `image` out of the browser build, a small header
reader such as `imagesize` or our own, `cargo deny` checked) and refuses a picture over the
limits before the browser decodes anything. The source's ceiling for the bitmap path is
`MAX_DECODE_SIDE` (16 384, `images.rs:66`) and a pixel count that starts at 50 MP (a 48 MP
phone photo passes; the browser decodes a large source at full size before it scales) and
is lowered in step 6 if the slowed phone needs it; the 2048 side and 1.2 MP of
`DecodeLimits::BROWSER` stay for what is decoded in wasm (the half blocks). `image` is built
for PNG, JPEG, GIF, WebP and BMP only (`engine/Cargo.toml:51`), so the size of an HEIC or
AVIF file is read by the `imagesize` crate (header only, HEIF and AVIF included; `cargo
deny` checked), not by a parser of our own for untrusted input; with it in, 2a may use
`imagesize` for every format. A file whose size cannot be read is not given to the browser.
**Test:** a PNG and a JPEG that declare 30000×30000, and an HEIC whose `ispe` box is cut
short, are refused with no decode. **HEIC:** only Safari decodes it. On an iPhone or iPad an
HEIC photo shows; in Chrome and Firefox it stays the file line with Save.

**2b**, only if the numbers justify it: `image` is also used for the thumbnails of sent
photos (`engine/src/upload.rs:334-425`), so dropping it needs a canvas `toBlob` there and a
small frame type in place of `DynamicImage`, after which `image` and `jpeg-decoder` are
native-only; plus trimming syntect and the emoji tables. **Risks:** `toBlob` takes a
callback; the browser decodes a large source at full size inside before it scales. **Tests:**
native (fitting a size, the guard, the header reader); headless (JPEG with an EXIF turn, PNG,
WebP, GIF, corrupt bytes; the two 30000×30000 files; no growth over 50 decodes; the wasm's
size before and after); by hand (a 12 MP photo, an iPhone's HEIC).

**3. Phone feel (size M, seven small parts).** (1) Inertia after a swipe (`web/src/pointer.rs`,
`listen.rs`): a glide from the last touch samples that any new touch stops. (2) Text size,
by pinching and by a settings row; see below. (3) The Badging
API (`setAppBadge`, `clearAppBadge`) with the tab title's count, cleared on logout. (4) The
draft saved at once when the page is hidden (`visibilitychange`, `listen.rs:487`, and
`pagehide`). (5) After a return from the background (`visibilitychange`, `online`,
`pageshow`), a nudge to the sync, at most every two seconds (a bfcache `pageshow` reloads
already, `dom.rs:147`). (6) Every symbol the interface draws (the braille spinner,
`●◌○✕➤☰≡·›`, superscripts) against the bundled font's table, with a test in
`web/tools/test_tools.py`. (7) The same check as 1.2's for `mr.note` and the typed
homeserver in the back-forward cache. **Tests:** native (the glide, the step limits, the
badge text, the font coverage); headless (a glide, a draft saved when hidden); by hand.

**Text size by pinching** (the user was told "pinch makes text bigger or smaller"; 1.2's
`touch-action: pinch-zoom`, `web/style.css:173`, was a technical choice of phase 2, not the
user's). A pinch over the chat steps `--mr-font-size` (`web/style.css:30`, now 15 px) a
step at a time, clamped (10 to 24 px), saved like the setting, and then calls
`dom::dispatch_resize()` (`web/src/dom.rs:433`) so ratzilla measures again; Termux does the
same. The settings row "Text size" stays as the second way, and writes the same value. The
**picture viewer keeps the browser's own pinch**, so a photo can still be zoomed.
- `#term` gets `touch-action: none`, and `pinch-zoom` only while the viewer is open (a class
  the shell sets), so Safari does not zoom the page over the chat.
- *Chrome and Android:* two pointers on `#term` give a distance (`web/src/pointer.rs`); the
  second finger cancels a tap, a long press, a swipe and a glide; the ratio of the distance
  to its start moves the size with some hysteresis; nothing fires when one finger lifts,
  until all have.
- *iOS Safari:* it sends `gesturestart`, `gesturechange` and `gestureend` for a pinch.
  They are listened to as active (not passive) events (`on_active`, `web/src/listen.rs:74`)
  and stopped with `preventDefault` while no viewer is open; `event.scale` drives the same
  stepping. With the viewer open they are left alone.
- **The page is never left zoomed over the chat**: the browser's zoom does not engage there.
  In the viewer a zoomed photo changes `visualViewport.scale`; `viewport_pin`
  (`web/src/viewport.rs:58-72`, `ZOOM_EPSILON` at `:11`) and `observe_viewport`
  (`web/src/field.rs:88`) already ignore samples at any other scale than 1, so a zoomed
  photo cannot be mistaken for a keyboard or hide the bar.
- **Risk:** accessibility: the text size is the zoom now. The upper clamp is generous, and
  a real iPhone and iPad prove it (see "Testing places"). **Tests:** native (the distance to
  steps with hysteresis, the clamp, the cancel of other gestures); headless (two synthetic
  pointers; the value saved); by hand on both phones, in the chat and in the viewer.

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
"Decline", and a key that opens the call in the browser ([`PLAN.md`](PLAN.md) §6.2). The key
opens the room's `matrix.to` link, `https://matrix.to/#/<room id>`, which any client (Element
Web, Element X) takes over to join the call there. It is made from the room's id only
(`Room::matrix_to_permalink`, `matrix-sdk-0.20.0/src/room/mod.rs:3564`) and never from a
message's text or a call's data; the id goes to that site only when the user presses the
key, through `OsRequest::Open` (`window.open` with `noopener,noreferrer`, `web/src/dom.rs:464`).
No media, no new crate, both apps. **Tests:** native (the line, Decline); a server test with an
`m.call.member` event.

**6. Small extras (size S each, both apps).** *Previous room:* the last room on `App`, left
rooms skipped. *Jump to date:* `ruma_client_api::room::get_event_by_timestamp::v1` (Matrix
1.6) to the existing jump to a distant message, with `/goto YYYY-MM-DD` and a palette
entry. The date is local midnight in the device's time zone and the direction forward
(`Request::since`, `ruma-client-api-0.26.0/src/room/get_event_by_timestamp.rs:70`: the
first event at or after it); a date in the future or `M_NOT_FOUND` is a plain note.
*Who reacted:* `matrix-sdk-ui` hands out the senders
(`ReactionsByKeyBySender`, `event_item/mod.rs:201`, `:876-888`) and our `model::Reaction`
keeps only key, count, own and failed (`model.rs:62`); fetch them when Details opens, leave
out ignored users, at most 20 an emoji, and keep ids out of `Debug`.

### Real pictures in the browser (approved; size M)

In 1.2 a picture is drawn in half blocks (`engine/src/images/halfblocks.rs`; the cells are
`▀`, `▄` and spaces with two colours). Decided for 1.3.0: the real picture, in the
timeline and in the viewer, as a canvas over the cells reserved for it, on top of
candidate 2a's decoding. The way is the one 1.2's picture avatars already go: one `<canvas>`
for each placement in `#avatars` (`web/style.css:181-203`: `z-index: 2`, `pointer-events:
none`, the place set through the custom properties `--mr-av-x`, `-y`, `-w` and `-h` times
the cell size, so no `style` attribute and no `blob:` or `data:` address), reconciled by
`web/src/avatars.rs` and `avatars_dom.rs` and synced after each draw
(`web/src/shell.rs:1208-1210`) from `App::avatar_placements()` and `App::avatar_rgba()`. An
avatar is 96×96 pixels, so it can take its RGBA from wasm; a picture is far larger and does
not (next).

**Where the pixels live.** In the shell, as an `ImageBitmap` for each picture, kept in a map
by the opaque `id` and made by 2a's `createImageBitmap` with the target size. A canvas
draws from it with `drawImage(bitmap, sx, sy, sw, sh, 0, 0, w, h)`: no `ImageData`, no copy
into wasm, and the clipped band of a picture is the source rectangle `(sy, sh)`. A bitmap is
`close()`d when it is evicted, when the engine drops the picture, when its canvas goes and
the picture is not wanted, on a change of room, on logout and when the shell stops. The
engine's picture cache (`CACHE_BYTES`, 16 MB, `engine/src/images/store.rs:50`) then holds
the picture's numbers and the half blocks, no big buffer.

**Cells and the contract.** The cells are reserved already: the timeline gives each picture
its rows (`engine/src/ui/timeline.rs:2120-2150`, at most 40×12 cells,
`engine/src/images.rs:46-51`) and the viewer fits one into the window
(`engine/src/ui/image.rs:525-540`, `fit_cells`). Both assume a cell of 10×20 pixels
(`NOMINAL_FONT`, `images.rs:203`); the shell hands the engine the measured cell size
(`cell_size_css_px()`, `web/src/shell.rs:1199`) so a picture's box has its own proportions.
New: `PicturePlacement { id, x, y, width, height, skip, total_rows, kind }` with `kind` an
inline picture (with or without the play mark of a video) or the viewer, recorded while
drawing and emptied at each frame (`ImageStore::begin_frame`, `engine/src/images/store.rs:729`),
with `App::picture_placements()` and a way to report a canvas that could not be made. The
pixels are not in `App` at all: the `id` names a bitmap in the shell (below). It is an
opaque number, never an `mxc://` address or an event id.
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
(`ui/image.rs:519`). While it is open `#term` takes the browser's own pinch
(`touch-action: pinch-zoom`; over the chat a pinch resizes the text instead, candidate 3), so
a photo can still be zoomed. The ceilings made for half blocks do not bind the bitmap: an
inline picture is the box's device pixels at most (the box is 40×12 cells at most,
`images.rs:46-47`, about 1080×650 on a phone at three times), the viewer's the window's
device pixels at most `BROWSER_MAX_DECODE_SIDE` (2048, `images.rs:74`).

**Memory and budgets**, each measured on the 4×-slowed phone profile and on the phones:
- an inline bitmap: at most its box's device pixels and never more than the source;
- all inline bitmaps of the tab: 16 MB of pixels (width × height × 4), the ones unused for
  longest closed first;
- the viewer: one picture, at most the window's device pixels, closed when the viewer closes;
- a canvas's store: the visible device pixels, never more than its bitmap's, set to zero
  size before it is removed (`avatars_dom.rs:57-59`, `:179-189`); canvases exist only for
  pictures on screen.
`MAX_DOWNLOAD` (20 MB) and `browser_skip_download_reason` (`images.rs:64`, `:133-162`) stay,
and so does the header guard of candidate 2.

**The blocks stay as the fallback:** while a picture decodes, where a canvas, its context or
the bitmap cannot be made (reported to the store, which retries after a cooldown that doubles, as for
avatars: `store.rs:80-81`), where half blocks are chosen (`images = "halfblocks"`), and in
the terminal. Custom emoji stay as they are in 1.3.

**Risks.** A canvas above something drawn later; blocks showing through a sticker; the
memory of the bitmaps on a phone. **Tests.** Native: the keyed reconciliation, the band
of a clipped picture with no crop, the occlusion and verification, the retry cooldown.
Headless: a photo, a sticker with transparency and a video in the timeline; scrolling them
half out of view; a popup and a pill over them; the viewer opened and closed by a tap; no
canvas left after 50 pictures. By hand: sharpness on an iPhone, pinch in the viewer, scroll
smoothness on both phones.

### Dropped: invite blocking (D6)

Dropped by the user, final; what the research found, in case it returns.
`m.invite_permission_config` (MSC4380, stable in Matrix 1.19;
`ruma-events-0.36.0/src/invite_permission_config.rs`), content `{"default_action": "block"}`
or `{}`. The SDK has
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
server and does the release. All steps are approved once this document is merged.

**Testing places.** The local server on the test machine serves the build of the step being
tried, never `github.io`. The OnePlus opens `http://localhost:8170` over adb. The iPhone and
iPad open `https://hpfury.local:8443/matrix-rat/` on the local network, with the homeserver
on the same origin; its certificate is from our own authority, restricted to that name and
the machine's address, whose key was destroyed after issuing, and the port opens with the
user's next system update on that machine. What only real Safari can prove happens there:
the stricter policy without `style-src-attr 'unsafe-inline'` (candidate 1), pinch
(candidate 3), HEIC and the real pictures. `twiggy` runs on the test machine, never on the
server.

1. **The setting "Enter on phones"** (D5; A was built in step 1 and dropped on 2026-11-30,
   leaving D5). The user tries it on the local server before the rest (D4).
2. **The doctor's store sizes** (B4).
3. **Room info: spaces and retention** (B3).
4. **Image packs through the SDK** (B2; `im.ponies.*` kept, the limits and cleaning kept).
5. **The patched ratzilla** (candidate 1), with its PATCHES.md and the CSP tightened, and
   the Python tools' carry (the first step to touch `web/tools/`).
6. **`twiggy` numbers, then pictures decoded by the browser** (candidate 2a).
7. **Real pictures in the browser:** canvases over the cells, drawn from bitmaps in the
   shell, on top of step 6, with the blocks as the fallback.
8. **A smaller wasm** (candidate 2b, if the numbers of step 6 justify it): thumbnails of
   sent photos through a canvas, `image` and `jpeg-decoder` native-only, syntect and the
   emoji tables trimmed.
9. **Phone feel, part 1:** inertia, pinch to resize and the text size row, the glyph check
   (candidate 3).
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
- **Real pictures:** a canvas left above a popup or pill that drew later; blocks showing
  through a sticker's transparent parts; the memory of the bitmaps on a phone, and a
  browser that decodes a large source at full size inside before it scales. The tests of
  the section catch the first two; the others are measured on the slowed profile and the
  phones, behind the header guard.
- **Pinch to resize** makes the text size the zoom: the accessibility risk of candidate 3,
  proved on a real iPhone and iPad.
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
  app stores. Real pictures were phase 4 and are in 1.3.0 above.
- Invite blocking (D6, dropped, final); QR login (`unstable-msc4388`); replacing the file of a
  sent message (`edit_with_attachment`); custom emoji as canvases; the rest of
  [`PLAN.md`](PLAN.md) §6.2.
- Moving the terminal-only code out of the engine, a Nix build of the web app, the headless
  check in CI, `WebGl2Backend`, Pages from Actions.

## Open questions

- **Phone key bar redesign (section A2, `.claude/agy/mockups-keybar.md`):** awaiting the
  user's choice between (1) `☰` in the bottom status bar (Option a) vs `☰` and `Paste`
  swapped on the key bar (Option b), (2) 1 blank row below the key bar (Reading 1) vs
  symmetric 1 blank row above and below (Reading 2), and (3) `6 × 3` square Send block
  (`54.1 × 54.0 px`) vs current `7 × 3` (`63.1 × 54.0 px`, centred `➤`).
- **Status line items in the browser (TODO, not now):** the user noted "We have to talk
  about the Items on the bottom bar in the near future though." Revisit which items belong
  on the browser's bottom status line (and how they pair with phone/PC layouts) with the
  user before changing status-line items beyond what section A3 needs.
- Left for later, not for 1.3.0's start: whether `web/publish-preview.sh`'s preview path and
  the matching mode of `check_live_version.py` are retired.
