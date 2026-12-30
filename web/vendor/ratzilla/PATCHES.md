# Local patches to vendored `ratzilla` (`2f6f7ef`)

Vendored from `https://github.com/ratatui/ratzilla` at commit `2f6f7eff05d966b9e9efcbacbca0027991123b5a` (`0.3.1` + `#189`, `#191`, `#192`).
When updating `ratzilla`, walk every entry below, drop any whose upstream condition is met (strike it out or remove it), and re-apply the rest.

## 1. Less in the package: the `DomBackend` is the only backend
- **Files:** `src/backend/webgl2.rs` and `src/backend/canvas.rs` (gone), `Cargo.toml` (dependencies), `src/lib.rs`, `src/error.rs`, `src/backend/mod.rs`, `src/backend/color.rs`, `src/backend/event_callback.rs`, `src/backend/utils.rs`, `src/render.rs`
- **What:**
  - Left out `WebGl2Backend` and `CanvasBackend` with what only they use: the dependencies `beamterm-renderer`, `bitvec` and `compact_str`; the `web-sys` features for WebGL2, the canvas and `Performance`; `Error::WebGl2Error`; `actual_fg_color` / `actual_bg_color`; `MouseConfig::with_offset` / `with_cell_dimensions` and their test; `get_canvas_color`, `get_sized_buffer`, `get_size`, `get_sized_buffer_from_canvas`, `performance` and `create_canvas_in_element`.
  - Left out what no source file names, upstream's neither: the dependency `console_error_panic_hook` and the `web-sys` feature `console`.
  - Left out `homepage` from `Cargo.toml`, which repeats `repository` (cargo 1.100 warns about both this and an unused dependency).
  - Added `web-sys/CssStyleDeclaration` (for patch 3).
  - The `WebEventHandler` doc example in `src/render.rs` uses `DomBackend`; the docs of `src/backend/mod.rs` describe the one backend.
  - Kept as upstream has them, though nothing sets or returns them now: `MouseConfig::offset` / `cell_dimensions` (read where `DomBackend` turns a mouse position into a cell) and `Error::UnableToRetrieveCanvasContext` / `UnableToRetrieveComponent`.
- **Why:** `matrix-rat-web` uses only `DomBackend`, and cargo writes even the optional dependencies of a copy into `Cargo.lock`: nine packages (four `beamterm-*`, `glow`, `slotmap`, a second `hashbrown` and `lru`, and `rustc-std-workspace-core`, which only beamterm asks of `unicode-width`) that nothing was built from.
- **To get one back:** both files were unchanged from upstream; take them, and the items above, from the commit named at the top (`src/backend/webgl2.rs`, `src/backend/canvas.rs`, `Cargo.toml`).
- **Upstream issue:** None tracked.
- **Drop when:** Upstream moves the two backends into crates of their own (as optional features they would still be in `Cargo.lock`).

## 2. Replace `set_inner_html` with `set_text_content`
- **Files:** `src/backend/dom.rs` (lines 186, 231, 392, 404), `src/backend/utils.rs` (line 316)
- **What:** Replaced all `set_inner_html(...)` calls in `DomBackend::new_with_options` (resize clear), `DomBackend::measure_cell_size`, `DomBackend::draw`, and `create_span` with `set_text_content(Some(...))`.
- **Why:** Terminal cells contain plain text, never HTML; `set_text_content` avoids invoking the HTML parser on every cell and prevents accidental HTML interpretation of cell text.
- **Upstream issue:** None tracked.
- **Drop when:** Upstream replaces `set_inner_html` with `set_text_content` throughout `src/backend/dom.rs` and `src/backend/utils.rs`.

## 3. Replace `set_attribute("style", ...)` / `remove_attribute("style")` with CSSOM `style()` calls and style diffing
- **Files:** `src/backend/dom.rs` (lines 81–90, 221–240, 287–311, 344–413, 591–676), `src/backend/utils.rs` (lines 16–348, 418–489), `src/lib.rs` (line 32)
- **What:**
  - Stored `cells: Vec<HtmlElement>` and `last_styles: Vec<DomCellStyle>` on `DomBackend` (cleared in `reset_grid` / `populate`).
  - Added pure, native-testable `DomCellStyle`, `TextDecoration`, `CssValue`, and `CssPropertyDiff` with `DomCellStyle::from_cell` and `DomCellStyle::diff` / `for_each_diff`, plus zero-allocation `apply_cell_style_diff`.
  - Replaced `get_cell_style_as_css`, `set_attribute("style", ...)`, and `remove_attribute("style")` in `measure_cell_size`, `populate`, `draw`, `create_span`, `create_anchor`, `update_css_field`, and tests with `HtmlElement::style().set_property(...)` / `remove_property(...)`.
  - Combined `Modifier::UNDERLINED` and `Modifier::CROSSED_OUT` into `"underline line-through"` so setting both does not clobber one.
  - Dropped per-cell `display: inline-block; width: ...ch` from cell inline styles (constant grid cell layout lives in `web/style.css`; `measure_cell_size` sets them on its probe element via CSSOM).
  - Guarded width-2 follower blanking with `x + 1 < self.size.width` and synced `last_styles[cell_position + 1]`.
- **Why:** Allows removing `style-src-attr 'unsafe-inline'` from the Content-Security-Policy (CSSOM `style.setProperty` does not trigger `style-src-attr` violations) and skips all CSSOM writes when a cell's style did not change (e.g. scrolling plain text).
- **Upstream issue:** None tracked.
- **Drop when:** Upstream uses CSSOM `HtmlElement::style().set_property` / `remove_property` (with zero `set_attribute("style", ...)` / `remove_attribute("style")` calls) and diffs cell styles without emitting inline `style` attributes.

## 4. `Modifier::DIM` via color mixing and theme-aware `default_fg` / `default_bg`
- **Files:** `src/backend/dom.rs` (lines 85–90, 161–166, 386–410), `src/backend/utils.rs` (lines 94–115)
- **What:**
  - Added `default_fg: (u8, u8, u8)` (default `(255, 255, 255)`) and `default_bg: (u8, u8, u8)` (default `(0, 0, 0)`) on `DomBackend` with `DomBackend::set_default_colors(fg, bg)`.
  - Resolved `Modifier::REVERSED` against `default_fg` / `default_bg` before swapping `(fg, bg)`.
  - Replaced `opacity: 0.5` for `Modifier::DIM` with 50% sRGB channel mixing of `fg` toward `bg.unwrap_or(default_bg)` (`(u16::from(f) + u16::from(b)).div_ceil(2) as u8`), leaving `bg` intact.
- **Why:** `opacity: 0.5` faded solid tile backgrounds and could create stacking contexts; color mixing keeps solid tiles opaque while dimming text accurately in both dark and light themes, and theme-aware defaults keep `REVERSED` and transparent `DIM` accurate on light themes.
- **Upstream issue:** None tracked.
- **Drop when:** Upstream renders `Modifier::DIM` by color mixing against the cell/default background instead of `opacity: 0.5` and allows configuring default `fg`/`bg` colors for `REVERSED`/`DIM`.

## 5. Clippy & doc lint cleanups for workspace `-D warnings`
- **Files:** `src/backend/dom.rs` (line 56), `src/backend/event_callback.rs` (line 46), `src/backend/utils.rs` (line 367), `src/error.rs` (line 54), `src/render.rs` (lines 51, 64)
- **What:** Fixed over-indented doc list item in `DomBackendOptions::grid_id`, replaced `io::Error::new(ErrorKind::Other, ...)` with `io::Error::other(...)`, and added `#[allow(clippy::unwrap_used)]` on upstream `get_raw_screen_size` and `WebRenderer::request_animation_frame` / `draw_web`. `EventCallback::new` has `#[allow(clippy::disallowed_methods)]`: matrix-rat's `scripts/wasm32/clippy.toml` lets only its own `web/src/listener.rs` add listeners, and ratzilla hands the error on.
- **Why:** Path dependencies inside the repository are linted with `-D warnings` by `cargo clippy --workspace --all-targets -- -D warnings`.
- **Upstream issue:** None tracked.
- **Drop when:** Upstream passes `cargo clippy --all-targets -- -D warnings` with no `unwrap_used` or doc/style warnings.

## 6. Detached `populate()`, symbol/style FFI skip, and O(1) `cell_element()`
- **Files:** `src/backend/dom.rs` (lines 85–87, 170–178, 212, 290, 298–322, 398–450, 742–875), `src/backend/utils.rs` (lines 318–321)
- **What:**
  - Built all `<pre>` rows and `<span>` cells via `populate()` before calling `grid_parent.append_child(&self.grid)` so initial mount and grid resizes trigger one DOM insertion instead of `W × H` live-DOM mutations.
  - Guarded `apply_cell_style_diff(&elem.style(), ...)` in `create_span` and `DomBackend::draw` on `*prev_style != next_style` so `elem.style()` (`CssStyleDeclaration` wrapper) is never allocated when a cell's style did not change.
  - Added `last_symbols: Vec<String>` (parallel to `cells` and `last_styles`) to skip `elem.set_text_content(...)` whenever a cell's symbol (including fullwidth trailing blank cells) did not change.
  - Exposed `DomBackend::cell_element(x, y) -> Option<&HtmlElement>` for O(1) direct cell lookup without walking `grid.children().item(y).children().item(x)`.
- **Why:** Eliminates live-DOM mutation churn on mount/keyboard resize and cuts per-cell wasm-bindgen FFI calls during scrolling and cursor/wide-cell sync.
- **Upstream issue:** None tracked.
- **Drop when:** Upstream populates `self.grid` while detached, skips unchanged text/style FFI calls, and exposes direct cell element access.

## 7. Cached child `Text` node reuse (`set_node_value`) and `translate="no"` on the grid
- **Files:** `src/backend/dom.rs` (lines 13, 83–87, 214, 290–332, 424–457, 876–966)
- **What:**
  - Cached each cell `<span>`'s child `web_sys::Node` (`Text`) in `text_nodes: Vec<Option<Node>>` (cleared and rebuilt alongside `cells` in `reset_grid()` / `populate()`).
  - Updated changed cell symbols and fullwidth follower blanking via `Node::set_node_value(Some(...))` instead of `Element::set_text_content(Some(...))`.
  - Marked the grid `<div>` with `translate="no"` in `reset_grid()` so browser auto-translate (e.g. Chrome translate) cannot wrap cell `Text` nodes in `<font>` elements and detach the cached references.
- **Why:** Calling `set_text_content` on ~1,000 cells per scroll frame destroys and allocates ~1,000 DOM `Text` nodes per frame (spiking live DOM nodes to 14k–48k until GC); mutating the existing `Text` node in place keeps DOM node count constant and cuts text-scroll `rustDraw` time by ~27%.
- **Upstream issue:** None tracked.
- **Drop when:** Upstream updates existing child `Text` nodes via `nodeValue` / `CharacterData::set_data` and marks the grid `translate="no"`.

## 8. Blank every cell a glyph covers, as ratatui's `CellWidth` counts them
- **Files:** `src/backend/dom.rs` (lines 13–14, 443–469, 898–908), `src/backend/utils.rs` (lines 2–5, 403–408), `src/lib.rs` (line 32), `Cargo.toml`
- **What:** Replaced the follower check `symbol.len() > 1 && symbol.width() == 2` (unicode-width, one follower) in `DomBackend::draw` with a loop over `1..=covered_followers(cell)`, where the new `covered_followers` is `cell.cell_width() - 1` (ratatui's `CellWidth`: halfwidth katakana sound marks count one more column each, a `ForcedWidth` counts as given). Dropped the then unused `UnicodeWidthStr` import and the dependency `unicode-width`; exported `covered_followers` for native tests.
- **Why:** Ratatui's `Buffer::diff` skips `cell_width() - 1` cells after a glyph, so a follower the grid did not blank kept its old text, while the terminal showed it empty (e.g. `ｶﾞ`: unicode-width 0.2.3 gives the sound mark a column, and `CellWidth` adds one more for it, so ratatui leaves two followers out where the grid blanked one).
- **Upstream issue:** None tracked.
- **Drop when:** Upstream blanks the followers of a wide cell by ratatui's `CellWidth` rather than by `UnicodeWidthStr::width() == 2`.
