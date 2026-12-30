//! Phone key bar drawn in the grid (` ☰   Esc Tab Ctrl Alt  ↵  ←  ↑  ↓  →  Paste`).
//!
//! Shown only when `App::key_bar_visible()` is true (coarse-pointer browsers or
//! `mr.keybar=always`). Always sits in a 3-row band (54 px) with 1-row inert margins
//! above and below whenever the chat fits it (popups included, so the composer keeps its
//! full box and border), degrading gracefully on short screens before falling back above
//! the status line on views without a composer (room list, login, no chat, or tiny
//! landscape screens).
//!
//! Order left to right (3.2 b): `☰` on the far left away from the bottom-right Send
//! block, `Esc Tab Ctrl Alt` at their letter widths, the five rectangular `↵ ← ↑ ↓ →`
//! tiles, and `Paste`/`Pst` anchored flush right above Send (dimmed and inert when no
//! text target is focused while keeping its reserved width so keys never shift
//! horizontally on focus changes). `↵` is Enter, for what the arrows reach with the
//! on-screen keyboard closed (the user, 1.4.2): it acts as Enter on a keyboard does,
//! except in the composer, where it does what the phone keyboard's Enter does (Settings →
//! Enter on phones: a line break by default, or send). `Alt` then `↵` is always a line
//! break there, and the `6×3` Send block beside the composer sends.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::hit::HitId;
use crate::app::App;
use crate::keybar::{BarKey, LatchState};
use crate::text::width;
use crate::theme::{Role, Theme};

/// Compact 1-cell menu glyph used when the 2-cell `☰` must shrink (step 8 of the narrow
/// cascade); natively 1 cell wide in the bundled DejaVu Sans Mono font (`U+2261`).
pub const COMPACT_PALETTE_GLYPH: &str = "≡";
/// Padded 4-cell palette tile used at `>= 45` columns (`" ☰ "` = 4×3 = 36×54 px).
const WIDE_PALETTE_LABEL: &str = " ☰ ";

/// One placed key on the key-bar row.
#[derive(Debug, Clone)]
struct PlacedKey {
    key: BarKey,
    text: String,
    x: u16,
    w: u16,
    style: Style,
    interactive: bool,
}

/// Dimmed style for the inert `Paste` key when no text target is focused: matches the
/// other key-bar chips' surface background where present, avoids `fg == bg` in every
/// theme (including `terminal`, 256-colour, and `NO_COLOR`), and carries `Modifier::DIM`.
pub(super) fn disabled_paste_style(theme: &Theme) -> Style {
    let base = theme.style(Role::Reaction);
    if let Some(bg) = base.bg.filter(|&c| c != Color::Reset) {
        let fg = theme
            .style(Role::Muted)
            .fg
            .filter(|&c| c != bg && c != Color::Reset)
            .or_else(|| theme.style(Role::Text).fg.filter(|&c| c != bg))
            .unwrap_or(Color::Reset);
        Style::new().fg(fg).bg(bg).add_modifier(Modifier::DIM)
    } else if base.add_modifier.contains(Modifier::REVERSED) {
        Style::new().add_modifier(Modifier::REVERSED | Modifier::DIM)
    } else {
        let text_bg = theme.style(Role::Text).bg;
        let fg = theme
            .style(Role::Muted)
            .fg
            .filter(|&c| Some(c) != text_bg)
            .unwrap_or(Color::Reset);
        Style::new().fg(fg).add_modifier(Modifier::DIM)
    }
}

fn key_style(
    theme: &Theme,
    key: BarKey,
    latch: crate::keybar::ModifierLatch,
    paste_enabled: bool,
) -> Style {
    match key {
        BarKey::Ctrl => modifier_style(theme, latch.ctrl),
        BarKey::Alt => modifier_style(theme, latch.alt),
        BarKey::Paste if !paste_enabled => disabled_paste_style(theme),
        BarKey::Record => theme.style(Role::Reaction),
        BarKey::Paste
        | BarKey::Esc
        | BarKey::Tab
        | BarKey::Enter
        | BarKey::Left
        | BarKey::Up
        | BarKey::Down
        | BarKey::Right
        | BarKey::Palette => theme.style(Role::Reaction),
    }
}

pub(super) fn modifier_style(theme: &Theme, state: LatchState) -> Style {
    match state {
        LatchState::Off => theme.style(Role::Reaction),
        // Latched: armed for one key — bold accent text on the elevated chip surface
        // (distinct from plain Off, without inversion or underline).
        LatchState::Latched => theme.style(Role::ReactionOwn),
        // Locked: held across keys — solid inverted accent block with underline so it is
        // unmistakably different from Latched in every theme, 256-colour, and NO_COLOR.
        LatchState::Locked => theme
            .style(Role::StatusKey)
            .add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
    }
}

/// A tile of the `↵ ← ↑ ↓ →` group: its glyph centred in `tile_w` cells.
fn tile_text(key: BarKey, tile_w: usize) -> String {
    let sym = key.fixed_label();
    if tile_w >= 3 {
        let left_pad = (tile_w - 1) / 2;
        let right_pad = tile_w - 1 - left_pad;
        format!("{}{sym}{}", " ".repeat(left_pad), " ".repeat(right_pad))
    } else if tile_w == 2 {
        format!(" {sym}")
    } else {
        sym.to_owned()
    }
}

/// How the key bar is sized at one width: the state the shrink cascade works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sizing {
    /// `" ☰ "` (4 cells), `"☰"` (2) or `"≡"` (1).
    pal: &'static str,
    pal_gap: usize,
    /// The gap between the last letter key and the `↵ ← ↑ ↓ →` group.
    group_gap: usize,
    /// Each tile of the `↵ ← ↑ ↓ →` group (5 cells down to 1, 1-cell gaps between).
    tile_w: usize,
    /// `"Paste"`, `"Pst"` or dropped.
    paste: Option<&'static str>,
    paste_gap: usize,
    tab: bool,
    /// `"Ctrl"`, `"Ctl"` or dropped.
    ctrl: Option<&'static str>,
    alt: bool,
    enter: bool,
}

impl Sizing {
    const FULL: Self = Self {
        pal: WIDE_PALETTE_LABEL,
        pal_gap: 2,
        group_gap: 2,
        tile_w: 5,
        paste: Some("Paste"),
        paste_gap: 2,
        tab: true,
        ctrl: Some("Ctrl"),
        alt: true,
        enter: true,
    };

    /// The columns this sizing takes (`Paste` counted even while inert, so keys never
    /// shift when a text target gains or loses focus).
    fn needed(&self) -> usize {
        let letters = 3 // Esc
            + usize::from(self.tab) * (1 + 3)
            + self.ctrl.map_or(0, |c| 1 + width(c))
            + usize::from(self.alt) * (1 + 3);
        let tiles = 4 + usize::from(self.enter);
        let group = tiles * self.tile_w + (tiles - 1);
        let paste = self.paste.map_or(0, |p| self.paste_gap + width(p));
        width(self.pal) + self.pal_gap + letters + self.group_gap + group + paste
    }

    /// After a step: takes back `Ctl -> Ctrl`, then `≡ -> ☰`, each only where it fits.
    fn give_back(&mut self, avail: usize) {
        if self.ctrl == Some("Ctl") {
            let wider = Self {
                ctrl: Some("Ctrl"),
                ..*self
            };
            if wider.needed() <= avail {
                *self = wider;
            }
        }
        if self.pal == COMPACT_PALETTE_GLYPH {
            let wider = Self {
                pal: BarKey::Palette.fixed_label(),
                ..*self
            };
            if wider.needed() <= avail {
                *self = wider;
            }
        }
    }
}

/// The shrink cascade, tried in this order until the bar fits (see [`layout_keys_with_record`]).
const SHRINK_STEPS: [fn(&mut Sizing); 15] = [
    |s| {
        s.group_gap = 1;
        s.paste_gap = 1;
    },
    |s| s.tile_w = 4,
    |s| s.pal_gap = 1,
    |s| s.paste = Some("Pst"),
    |s| s.tile_w = 3,
    |s| s.pal = BarKey::Palette.fixed_label(),
    |s| s.ctrl = Some("Ctl"),
    |s| s.pal = COMPACT_PALETTE_GLYPH,
    |s| s.tile_w = 2,
    |s| s.tile_w = 1,
    |s| s.tab = false,
    |s| s.ctrl = None,
    |s| s.alt = false,
    |s| {
        s.paste = None;
        s.paste_gap = 0;
    },
    |s| s.enter = false,
];

/// The sizing for `avail` columns: [`SHRINK_STEPS`] in order until it fits, each followed
/// by [`Sizing::give_back`].
fn sizing(avail: usize) -> Sizing {
    let mut s = Sizing::FULL;
    for step in SHRINK_STEPS {
        if s.needed() <= avail {
            break;
        }
        step(&mut s);
        s.give_back(avail);
    }
    s
}

/// [`layout_keys_with_record`], without the chip of a voice recording.
#[cfg(test)]
fn layout_keys(
    area: Rect,
    paste_enabled: bool,
    theme: &Theme,
    latch: crate::keybar::ModifierLatch,
) -> Vec<PlacedKey> {
    layout_keys_with_record(area, paste_enabled, None, theme, latch)
}

/// Optional state of the opt-in voice-recording key bar chip (`None` when the browser's
/// `"Record voice messages"` setting is off and no recording runs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecordChip {
    recording: bool,
    interactive: bool,
}

/// Computes horizontal placement for all visible keys inside `area` (`width` columns).
///
/// The layout and shrink cascade always assume `Paste` is present so keys never shift
/// horizontally when a text target gains or loses focus (`paste_enabled` affects only
/// `Paste`'s style and interactivity).
///
/// Full layout width (60 columns):
/// - `" ☰ "` (4) + 2-col gap + `Esc Tab Ctrl Alt` (16) + 2-col gap + `↵ ← ↑ ↓ →` as five
///   5-col tiles with 1-col gaps (29) + 2-col gap + `Paste` (5) = **60 columns**.
///
/// When `area.width` is narrower, shrinks strictly in this order and stops as soon as it
/// fits; after each step `Ctl` becomes `Ctrl` again, then `≡` becomes `☰` again, where that
/// still fits:
/// 1. group gap and paste gap 1 (58 cols)
/// 2. tiles 4 wide (53 cols)
/// 3. palette gap 1 (52 cols)
/// 4. `Paste` -> `Pst` (50 cols)
/// 5. tiles 3 wide (45 cols)
/// 6. `" ☰ "` -> `"☰"` (2 cols; 43 cols)
/// 7. `Ctrl` -> `Ctl` (42 cols)
/// 8. `"☰"` -> `"≡"` (1 col; 41 cols: the tiles stay 3 cells wide)
/// 9. tiles 2 wide (36..=40 cols: `≡ Ctl` at 36, `≡ Ctrl` at 37, `☰ Ctrl` from 38)
/// 10. tiles 1 wide (31..=35 cols). All 11 keys stay down to here.
/// 11. Drop `Tab` (27..=30 cols): `≡ Esc Ctl Alt ↵ ← ↑ ↓ → Pst` at 27 (OnePlus at 23 px).
/// 12. Drop `Ctrl` (23..=26 cols; OnePlus at 24 px has 26).
/// 13. Drop `Alt` (19..=22 cols).
/// 14. Drop `Pst` (15..=18 cols).
/// 15. Drop `↵` (`< 15` cols; the arrows stay).
///
/// `Paste`/`Pst` sits flush at the right edge when present.
///
/// With `record` the chip of a voice recording takes 4 columns of a bar that has 18 or more: left
/// of `Paste`, or at the right edge without it. All else has to fit into the rest.
fn layout_keys_with_record(
    area: Rect,
    paste_enabled: bool,
    record: Option<RecordChip>,
    theme: &Theme,
    latch: crate::keybar::ModifierLatch,
) -> Vec<PlacedKey> {
    const REC_W: usize = 3; // "Rec" idle, " ■ " recording (no horizontal shift on toggle).
    let avail = usize::from(area.width);
    if avail == 0 {
        return Vec::new();
    }
    let show_record = record.filter(|_| avail >= 18);
    let rec_reserve = if show_record.is_some() { REC_W + 1 } else { 0 };
    let base_avail = avail.saturating_sub(rec_reserve);
    let s = sizing(base_avail);
    let paste_label = s.paste;
    let paste_gap = s.paste_gap;

    let paste_w = paste_label.map_or(0, width);
    let paste_reserve = if paste_w > 0 && paste_w + paste_gap < base_avail {
        paste_w + paste_gap
    } else {
        0
    };
    let left_limit = base_avail.saturating_sub(paste_reserve);

    let mut entries: Vec<(BarKey, String, usize)> = Vec::with_capacity(10);
    entries.push((BarKey::Palette, s.pal.to_owned(), 0));
    entries.push((BarKey::Esc, BarKey::Esc.fixed_label().to_owned(), s.pal_gap));
    if s.tab {
        entries.push((BarKey::Tab, BarKey::Tab.fixed_label().to_owned(), 1));
    }
    if let Some(ctrl) = s.ctrl {
        entries.push((BarKey::Ctrl, ctrl.to_owned(), 1));
    }
    if s.alt {
        entries.push((BarKey::Alt, BarKey::Alt.fixed_label().to_owned(), 1));
    }
    let mut gap = s.group_gap;
    if s.enter {
        entries.push((BarKey::Enter, tile_text(BarKey::Enter, s.tile_w), gap));
        gap = 1;
    }
    entries.push((BarKey::Left, tile_text(BarKey::Left, s.tile_w), gap));
    for arrow in [BarKey::Up, BarKey::Down, BarKey::Right] {
        entries.push((arrow, tile_text(arrow, s.tile_w), 1));
    }

    let mut placed: Vec<PlacedKey> = Vec::with_capacity(entries.len() + 2);
    let mut x = 0usize;
    for (idx, (key, text, gap_before)) in entries.into_iter().enumerate() {
        let gap = if idx == 0 { 0 } else { gap_before };
        let w = width(&text);
        if x + gap + w > left_limit {
            break;
        }
        x += gap;
        placed.push(PlacedKey {
            key,
            text,
            x: area.x + x as u16,
            w: w as u16,
            style: key_style(theme, key, latch, paste_enabled),
            interactive: true,
        });
        x += w;
    }

    let paste_x_opt = paste_label.and_then(|_| {
        (paste_w <= avail && (x == 0 || x + paste_gap.max(1) + rec_reserve + paste_w <= avail))
            .then(|| area.right().saturating_sub(paste_w as u16))
    });

    // Place the opt-in voice record chip just left of Paste (or flush right when Paste is
    // dropped on very narrow phones).
    if let Some(chip) = show_record {
        let rec_x = match paste_x_opt {
            Some(px) => px.saturating_sub((REC_W + 1) as u16),
            None => area.right().saturating_sub(REC_W as u16),
        };
        if usize::from(rec_x.saturating_sub(area.x)) >= x + usize::from(x > 0) {
            let (text, style) = if chip.recording {
                (
                    " ■ ".to_owned(),
                    if chip.interactive {
                        theme
                            .style(Role::Error)
                            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
                    } else {
                        disabled_paste_style(theme)
                    },
                )
            } else if chip.interactive {
                ("Rec".to_owned(), theme.style(Role::Reaction))
            } else {
                ("Rec".to_owned(), disabled_paste_style(theme))
            };
            placed.push(PlacedKey {
                key: BarKey::Record,
                text,
                x: rec_x,
                w: REC_W as u16,
                style,
                interactive: chip.interactive,
            });
        }
    }

    // Anchor Paste/Pst flush right whenever room allows.
    if let (Some(lbl), Some(paste_x)) = (paste_label, paste_x_opt) {
        placed.push(PlacedKey {
            key: BarKey::Paste,
            text: lbl.to_owned(),
            x: paste_x,
            w: paste_w as u16,
            style: key_style(theme, BarKey::Paste, latch, paste_enabled),
            interactive: paste_enabled,
        });
    }

    placed
}

/// Computes non-overlapping hit rectangles for interactive `placed` keys across `area`
/// (spanning `area.height`, i.e. all 3 tile rows or 1 row on compact screens).
///
/// Adjacent gaps of 1 or 2 cells are split between their neighbours (`prev_right +
/// gap.div_ceil(2)`) using the full `placed` layout so `→`'s right hit edge never shifts
/// when `Paste` is dimmed and inert (its omitted cells stay `HitId::Overlay`). Wider
/// empty spans (such as between `→` and flush-right `Paste` on wide viewports) give each
/// side at most 1 cell of overhang and leave the middle empty space as `HitId::Overlay`.
fn hit_rects(area: Rect, placed: &[PlacedKey]) -> Vec<(Rect, BarKey)> {
    let mut out = Vec::with_capacity(placed.len());
    for (idx, item) in placed.iter().enumerate() {
        if !item.interactive {
            continue;
        }
        let left = if idx == 0 {
            item.x
        } else {
            let prev = &placed[idx - 1];
            let prev_right = prev.x + prev.w;
            let gap = item.x.saturating_sub(prev_right);
            if gap == 0 {
                item.x
            } else if gap <= 2 {
                prev_right + gap.div_ceil(2)
            } else {
                item.x.saturating_sub(1)
            }
        };
        let right = if idx + 1 == placed.len() {
            (item.x + item.w).min(area.right())
        } else {
            let next = &placed[idx + 1];
            let item_right = item.x + item.w;
            let gap = next.x.saturating_sub(item_right);
            if gap == 0 {
                next.x
            } else if gap <= 2 {
                item_right + gap.div_ceil(2)
            } else {
                item_right + 1
            }
        };
        if right > left {
            out.push((Rect::new(left, area.y, right - left, area.height), item.key));
        }
    }
    out
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let row_bg = app.theme.style(Role::Text);
    // Clear any cells or DIM modifiers left from an overlay or dimmed backdrop on these rows.
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.buffer_mut().set_style(area, row_bg);
    let blank_area = " ".repeat(usize::from(area.width));
    for y in area.y..area.bottom() {
        frame.render_widget(
            Line::from(Span::styled(blank_area.as_str(), row_bg)),
            Rect::new(area.x, y, area.width, 1),
        );
    }
    app.hits.add(area, HitId::Overlay);

    let paste = app.text_paste_available();
    let record = if let Some(rec) = app.recording() {
        Some(RecordChip {
            recording: true,
            interactive: rec.phase != crate::app::TakePhase::Saving,
        })
    } else if app.browser_voice_enabled() {
        Some(RecordChip {
            recording: false,
            interactive: !app.chat_closed()
                && app.room().is_some()
                && app.modal.is_none()
                && !app.help_open
                && !app.images.viewer_open()
                && !app.video_open(),
        })
    } else {
        None
    };
    let placed = layout_keys_with_record(area, paste, record, &app.theme, app.key_bar_latch);

    // Render each key tile across `area.height` (normally 3 rows, or 1 on tiny screens),
    // with blank top/bottom padding rows and the label vertically centred on the middle row.
    let mid_row = area.y + area.height / 2;
    for item in &placed {
        let tile_blank = " ".repeat(usize::from(item.w));
        for y in area.y..area.bottom() {
            let text = if y == mid_row {
                item.text.as_str()
            } else {
                tile_blank.as_str()
            };
            let row_rect = Rect::new(item.x, y, item.w, 1);
            frame.render_widget(Line::from(Span::styled(text, item.style)), row_rect);
        }
    }

    for (rect, key) in hit_rects(area, &placed) {
        app.hits.add(rect, HitId::KeyBar(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybar::ModifierLatch;

    fn by_key(placed: &[PlacedKey], key: BarKey) -> &PlacedKey {
        placed
            .iter()
            .find(|p| p.key == key)
            .unwrap_or_else(|| panic!("missing {key:?} in {placed:?}"))
    }

    #[test]
    fn shrink_cascade_keeps_enter_and_the_arrows_wide_on_phones() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();
        // (widths, palette, palette gap, group gap, tile width, paste, Tab, Ctrl, Alt, ↵)
        type Row = (
            std::ops::RangeInclusive<u16>,
            &'static str,
            u16,
            u16,
            u16,
            Option<&'static str>,
            bool,
            Option<&'static str>,
            bool,
            bool,
        );
        let (p4, p2, p1) = (" ☰ ", "☰", COMPACT_PALETTE_GLYPH);
        let (full, short) = (Some("Ctrl"), Some("Ctl"));
        let rows: [Row; 26] = [
            (60..=64, p4, 2, 2, 5, Some("Paste"), true, full, true, true),
            (58..=59, p4, 2, 1, 5, Some("Paste"), true, full, true, true),
            (53..=57, p4, 2, 1, 4, Some("Paste"), true, full, true, true),
            (52..=52, p4, 1, 1, 4, Some("Paste"), true, full, true, true),
            (50..=51, p4, 1, 1, 4, Some("Pst"), true, full, true, true),
            (45..=49, p4, 1, 1, 3, Some("Pst"), true, full, true, true),
            (43..=44, p2, 1, 1, 3, Some("Pst"), true, full, true, true),
            (42..=42, p2, 1, 1, 3, Some("Pst"), true, short, true, true),
            // 41 columns keep 3-cell tiles.
            (41..=41, p1, 1, 1, 3, Some("Pst"), true, short, true, true),
            (38..=40, p2, 1, 1, 2, Some("Pst"), true, full, true, true),
            (37..=37, p1, 1, 1, 2, Some("Pst"), true, full, true, true),
            // 36 columns keep 2-cell tiles and every key.
            (36..=36, p1, 1, 1, 2, Some("Pst"), true, short, true, true),
            (33..=35, p2, 1, 1, 1, Some("Pst"), true, full, true, true),
            (32..=32, p1, 1, 1, 1, Some("Pst"), true, full, true, true),
            (31..=31, p1, 1, 1, 1, Some("Pst"), true, short, true, true),
            (29..=30, p2, 1, 1, 1, Some("Pst"), false, full, true, true),
            (28..=28, p1, 1, 1, 1, Some("Pst"), false, full, true, true),
            // OnePlus at 23 px (27 columns) and 24 px (26 columns).
            (27..=27, p1, 1, 1, 1, Some("Pst"), false, short, true, true),
            (24..=26, p2, 1, 1, 1, Some("Pst"), false, None, true, true),
            (23..=23, p1, 1, 1, 1, Some("Pst"), false, None, true, true),
            (20..=22, p2, 1, 1, 1, Some("Pst"), false, None, false, true),
            (19..=19, p1, 1, 1, 1, Some("Pst"), false, None, false, true),
            (16..=18, p2, 1, 1, 1, None, false, None, false, true),
            (15..=15, p1, 1, 1, 1, None, false, None, false, true),
            (14..=14, p2, 1, 1, 1, None, false, None, false, false),
            (13..=13, p1, 1, 1, 1, None, false, None, false, false),
        ];
        let mut covered = 0;
        for (widths, pal, pal_gap, group_gap, tile, paste, tab, ctrl, alt, enter) in rows {
            for w in widths {
                covered += 1;
                for paste_enabled in [true, false] {
                    let p = layout_keys(Rect::new(0, 0, w, 3), paste_enabled, &theme, latch);
                    let mut keys = vec![BarKey::Palette, BarKey::Esc];
                    keys.extend(tab.then_some(BarKey::Tab));
                    keys.extend(ctrl.map(|_| BarKey::Ctrl));
                    keys.extend(alt.then_some(BarKey::Alt));
                    keys.extend(enter.then_some(BarKey::Enter));
                    keys.extend([BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right]);
                    keys.extend(paste.map(|_| BarKey::Paste));
                    let got: Vec<BarKey> = p.iter().map(|k| k.key).collect();
                    assert_eq!(got, keys, "keys at {w} cols");
                    assert_eq!(by_key(&p, BarKey::Palette).text, pal, "palette at {w}");
                    assert_eq!(by_key(&p, BarKey::Palette).x, 0);
                    assert_eq!(by_key(&p, BarKey::Esc).x, width(pal) as u16 + pal_gap);
                    if let Some(ctrl) = ctrl {
                        assert_eq!(by_key(&p, BarKey::Ctrl).text, ctrl, "Ctrl at {w}");
                    }
                    // The ↵ ← ↑ ↓ → group: equal tiles, 1-cell gaps, after the group gap.
                    let group: Vec<&PlacedKey> = p
                        .iter()
                        .filter(|k| {
                            matches!(
                                k.key,
                                BarKey::Enter
                                    | BarKey::Left
                                    | BarKey::Up
                                    | BarKey::Down
                                    | BarKey::Right
                            )
                        })
                        .collect();
                    let before = &p[p.iter().position(|k| k.key == group[0].key).unwrap() - 1];
                    assert_eq!(group[0].x - (before.x + before.w), group_gap, "at {w}");
                    for t in &group {
                        assert_eq!(t.w, tile, "{:?} at {w} cols", t.key);
                        assert_eq!(t.text, tile_text(t.key, usize::from(t.w)));
                    }
                    for pair in group.windows(2) {
                        assert_eq!(pair[1].x - (pair[0].x + pair[0].w), 1, "at {w}");
                    }
                    if let Some(paste) = paste {
                        let k = by_key(&p, BarKey::Paste);
                        assert_eq!(k.text, paste, "paste at {w}");
                        assert_eq!(k.x, w - width(paste) as u16, "Paste flush right at {w}");
                    }
                    // Inside the bar and without overlap.
                    for pair in p.windows(2) {
                        assert!(pair[0].x + pair[0].w <= pair[1].x, "overlap at {w}");
                    }
                    let last = p.last().unwrap();
                    assert!(last.x + last.w <= w, "past the edge at {w}");
                    let rects = hit_rects(Rect::new(0, 0, w, 3), &p);
                    for pair in rects.windows(2) {
                        assert!(pair[0].0.right() <= pair[1].0.x, "hits overlap at {w}");
                    }
                }
            }
        }
        assert_eq!(covered, 64 - 13 + 1, "every width from 13 to 64 columns");
    }

    #[test]
    fn key_positions_and_non_paste_hits_are_identical_with_and_without_text_target() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        for w in 13u16..=62 {
            let area = Rect::new(0, 5, w, 3);
            let with_text = layout_keys(area, true, &theme, latch);
            let without_text = layout_keys(area, false, &theme, latch);
            assert_eq!(with_text.len(), without_text.len(), "key count at {w} cols");
            for (a, b) in with_text.iter().zip(without_text.iter()) {
                assert_eq!(a.key, b.key, "key order at {w} cols");
                assert_eq!(a.text, b.text, "label for {:?} at {w} cols", a.key);
                assert_eq!(a.x, b.x, "x for {:?} at {w} cols", a.key);
                assert_eq!(a.w, b.w, "w for {:?} at {w} cols", a.key);
                if a.key == BarKey::Paste {
                    assert!(a.interactive);
                    assert!(!b.interactive);
                    assert!(
                        b.style.add_modifier.contains(Modifier::DIM),
                        "disabled Paste must be dimmed at {w} cols"
                    );
                } else {
                    assert_eq!(a.style, b.style, "style for {:?} at {w} cols", a.key);
                    assert!(a.interactive && b.interactive);
                }
            }

            // Every non-Paste hit rect is byte-identical in both states, spans all 3 rows,
            // and disabled Paste emits no hit rect (leaving its cells as inert HitId::Overlay).
            let hits_with = hit_rects(area, &with_text);
            let hits_without = hit_rects(area, &without_text);
            assert!(
                hits_without.iter().all(|(_, k)| *k != BarKey::Paste),
                "disabled Paste must be inert at {w} cols"
            );
            let non_paste_with: Vec<_> = hits_with
                .into_iter()
                .filter(|(_, k)| *k != BarKey::Paste)
                .collect();
            assert_eq!(
                non_paste_with, hits_without,
                "non-Paste hit rects shifted at {w} cols"
            );
        }
    }

    #[test]
    fn hit_rects_split_gaps_across_full_height_without_dead_zones_or_overlap() {
        let theme = Theme::builtin("rat-dark").unwrap();
        let latch = ModifierLatch::default();

        for width in [66u16, 60, 54, 48, 41, 36] {
            let area = Rect::new(0, 5, width, 3);
            let placed = layout_keys(area, true, &theme, latch);
            let rects = hit_rects(area, &placed);
            assert_eq!(rects.len(), 11);

            for (r, k) in &rects {
                assert_eq!(r.y, 5, "{k:?} y at {width}");
                assert_eq!(r.height, 3, "{k:?} height at {width}");
            }

            // No overlap between any pair of hit rects.
            for pair in rects.windows(2) {
                assert!(
                    pair[0].0.right() <= pair[1].0.x,
                    "overlap at {width}: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
            // No dead zone across Palette -> Esc -> Tab -> Ctrl -> Alt -> Enter -> Left -> Up
            // -> Down -> Right.
            let right_idx = rects.iter().position(|(_, k)| *k == BarKey::Right).unwrap();
            for pair in rects[..=right_idx].windows(2) {
                assert_eq!(
                    pair[0].0.right(),
                    pair[1].0.x,
                    "dead zone at {width} between {:?} and {:?}",
                    pair[0].1,
                    pair[1].1
                );
            }
            // At 66 cols (8-col gap between → and flush-right Paste), middle remains Overlay.
            if width == 66 {
                let right_hit = rects.iter().find(|(_, k)| *k == BarKey::Right).unwrap().0;
                let paste_hit = rects.iter().find(|(_, k)| *k == BarKey::Paste).unwrap().0;
                assert_eq!(right_hit.right(), by_key(&placed, BarKey::Right).x + 5 + 1);
                assert_eq!(paste_hit.x, by_key(&placed, BarKey::Paste).x - 1);
                assert!(paste_hit.x - right_hit.right() >= 5);
            }
            // Every tile's hit rect (↵ and the arrows) covers its full chip plus gap share.
            for a in [
                BarKey::Enter,
                BarKey::Left,
                BarKey::Up,
                BarKey::Down,
                BarKey::Right,
            ] {
                let chip = by_key(&placed, a);
                let hit = rects.iter().find(|(_, k)| *k == a).unwrap().0;
                assert!(hit.x <= chip.x && hit.right() >= chip.x + chip.w);
                assert!(
                    hit.width > chip.w,
                    "arrow {a:?} at {width} should include gap share"
                );
            }
        }
    }

    #[test]
    fn draw_paints_three_row_solid_tiles_with_centered_labels_and_blank_gaps() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.theme = Theme::builtin("rat-dark").unwrap();
        let tile_bg = app.theme.style(Role::Reaction).bg.unwrap();
        let page_bg = app.theme.style(Role::Text).bg.unwrap();

        let area = Rect::new(0, 2, 45, 3);
        let mut term = Terminal::new(TestBackend::new(45, 6)).unwrap();
        term.draw(|frame| draw(frame, &mut app, area)).unwrap();
        let buf = term.backend().buffer();

        // " ☰ " at x=0..4, gap at x=4, "Esc" at x=5..8, ..., " ↵ " at x=22..25, ...,
        // "Pst" at x=42..45.
        for y in 2..5 {
            for x in 0..4u16 {
                // Cell (2, 3) is the trailing continuation cell of 2-col "☰" at (1, 3).
                if !(y == 3 && x == 2) {
                    assert_eq!(buf[(x, y)].bg, tile_bg, "palette tile bg at ({x},{y})");
                }
                if y != 3 {
                    assert_eq!(buf[(x, y)].symbol(), " ", "palette padding at ({x},{y})");
                }
            }
            assert_eq!(buf[(4, y)].bg, page_bg, "gap bg at (4,{y})");
            assert_eq!(buf[(4, y)].symbol(), " ");
            for x in 42..45u16 {
                assert_eq!(buf[(x, y)].bg, tile_bg, "Pst tile bg at ({x},{y})");
            }
            for x in 22..25u16 {
                assert_eq!(buf[(x, y)].bg, tile_bg, "↵ tile bg at ({x},{y})");
            }
            // Hit targets cover all 3 rows of each tile.
            assert_eq!(app.hits.at(1, y), Some(HitId::KeyBar(BarKey::Palette)));
            assert_eq!(app.hits.at(6, y), Some(HitId::KeyBar(BarKey::Esc)));
            assert_eq!(app.hits.at(23, y), Some(HitId::KeyBar(BarKey::Enter)));
            assert_eq!(app.hits.at(43, y), Some(HitId::KeyBar(BarKey::Paste)));
        }
        assert_eq!(buf[(1, 3)].symbol(), "☰");
        assert_eq!(buf[(5, 3)].symbol(), "E");
        assert_eq!(buf[(23, 3)].symbol(), "↵");
        assert_eq!(buf[(27, 3)].symbol(), "←");
        assert_eq!(buf[(42, 3)].symbol(), "P");
    }

    #[test]
    fn modifier_states_are_distinct_across_every_theme_256_and_no_color() {
        let mut themes: Vec<(String, Theme)> = Vec::new();
        for name in Theme::builtin_names() {
            let base = Theme::builtin(&name).unwrap();
            let mut c256 = base.clone();
            c256.downgrade_to_256();
            let mut no_color = base.clone();
            no_color.strip_colors();
            themes.push((name.clone(), base));
            themes.push((format!("{name} (256)"), c256));
            themes.push((format!("{name} (NO_COLOR)"), no_color));
        }
        for (label, theme) in &themes {
            let off = modifier_style(theme, LatchState::Off);
            let latched = modifier_style(theme, LatchState::Latched);
            let locked = modifier_style(theme, LatchState::Locked);
            assert_ne!(off, latched, "{label}: Off and Latched must differ");
            assert_ne!(latched, locked, "{label}: Latched and Locked must differ");
            assert_ne!(off, locked, "{label}: Off and Locked must differ");
            assert!(
                !latched.add_modifier.contains(Modifier::UNDERLINED),
                "{label}: Latched must not be underlined"
            );
            assert!(
                locked
                    .add_modifier
                    .contains(Modifier::REVERSED | Modifier::UNDERLINED),
                "{label}: Locked must be inverted and underlined"
            );
        }
    }
}
