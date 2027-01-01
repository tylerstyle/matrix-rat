//! The windows over the app: which one is drawn by whom, and what all of them have: their place in
//! the middle, the frame, and the hint line, whose `Esc` can be tapped. Here, too, the button that
//! pastes, how a lone button looks, and a text brought to the width of its row ([`fit`]).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};

use super::form::fit_lines;
use super::hit::HitId;
use crate::app::App;
use crate::modal::Modal;
use crate::text::{sanitize_line, truncate, width, wrap_at_spaces};
use crate::theme::{Role, Theme};

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    // Taken out while drawing so the popup state and the rest of the app can be
    // borrowed independently.
    let Some(mut modal) = app.modal.take() else {
        return;
    };
    match &mut modal {
        Modal::Login(form) => super::login::login(frame, app, area, form),
        Modal::Recovery(form) => super::recovery::draw(frame, app, area, form),
        Modal::Emoji(picker) => super::emoji::emoji(frame, app, area, picker),
        Modal::QuickReact(popup) => {
            if !super::menu::draw_quick_react_pill(
                frame,
                app,
                area,
                &popup.slots,
                Some(popup.selected),
                popup.anchor,
                None,
            ) {
                let Some(mut picker) = app.promote_quick_react_for_draw(&popup.target) else {
                    return;
                };
                super::emoji::emoji(frame, app, area, &mut picker);
                modal = Modal::Emoji(picker);
            }
        }
        Modal::Settings(menu) => super::settings::settings(frame, app, area, menu),
        Modal::Verify(popup) => super::verify::draw(frame, app, area, popup),
        Modal::Palette(palette) => super::palette::draw(frame, app, area, palette),
        Modal::Search(bar) => super::search::draw(frame, app, area, bar),
        Modal::GlobalSearch(search) => super::global_search::draw(frame, app, area, search),
        Modal::New(form) => super::roominfo::draw_new(frame, app, area, form),
        Modal::RoomInfo(info) => super::roominfo::draw_info(frame, app, area, info),
        Modal::UserInfo(popup) => super::people::draw_user_info(frame, app, area, popup),
        Modal::OwnProfile(popup) => super::people::draw_own_profile(frame, app, area, popup),
        Modal::Menu(menu) => super::menu::draw(frame, app, area, menu),
        Modal::Keybinds(editor) => super::keybinds::draw(frame, app, area, editor),
        Modal::IgnoredUsers(popup) => super::ignored_users::ignored_users(frame, app, area, popup),
        Modal::Report(form) => super::report::draw(frame, app, area, form),
        Modal::Pinned(popup) => super::pinned::pinned(frame, app, area, popup),
        Modal::ReasonConfirm(confirm) => super::reason_confirm::draw(frame, app, area, confirm),
        Modal::Sessions(popup) => super::devices::draw_sessions(frame, app, area, popup),
        Modal::Keys(popup) => super::devices::draw_keys(frame, app, area, popup),
        Modal::PollForm(form) => super::poll::draw_form(frame, app, area, form),
        Modal::PollVote(vote) => super::poll::draw_vote(frame, app, area, vote),
        Modal::Stickers(picker) => super::stickers::draw(frame, app, area, picker),
        Modal::Details(details) => super::details::draw(frame, app, area, details),
        Modal::Threads(list) => super::threads::draw(frame, app, area, list),
        Modal::Keywords(popup) => super::keywords::draw(frame, app, area, popup),
        Modal::Identities(popup) => super::identity::draw(frame, app, area, popup),
        Modal::Doctor(popup) => super::doctor::draw(frame, app, area, popup),
        Modal::CrashNote(popup) => super::crash::draw(frame, app, area, popup),
        Modal::Saved(popup) => super::saved::draw(frame, app, area, popup),
        Modal::Collect(popup) => super::collect::draw(frame, app, area, popup),
        Modal::Gallery(list) => super::gallery::draw(frame, app, area, list),
        Modal::Toast(popup) => super::toast::toast(frame, app, area, popup),
    }
    app.modal = Some(modal);
}

/// Picks what to draw in a popup's right-aligned bottom border (`avail` columns between
/// the corners) and, if `footer` has a `·`-separated part naming `Esc`, returns the
/// column `(offset, width)` inside the returned `" {shown} "` string for
/// [`HitId::PopupEscape`].
///
/// Where the whole footer fits, it is drawn unchanged. Where it does not fit and an
/// `Esc` part exists, that part is drawn alone (truncated only if even it exceeds the
/// available columns), so narrow popups keep a readable, tappable way out.
pub(super) fn popup_footer(footer: &str, avail: usize) -> (String, Option<(usize, usize)>) {
    let esc_part = footer.split('·').map(str::trim).find(|part| {
        part.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "Esc")
    });

    let max_text = avail.saturating_sub(2);
    let (shown, esc_range) = if width(footer) <= max_text {
        let range = esc_part.and_then(|part| {
            let mut offset = 0usize;
            for raw in footer.split('·') {
                let trimmed = raw.trim();
                let lead = raw.len() - raw.trim_start().len();
                if trimmed == part {
                    let start = width(&footer[..offset + lead]);
                    let len = width(trimmed);
                    return Some((start, len));
                }
                offset += raw.len() + '·'.len_utf8();
            }
            None
        });
        (footer.to_owned(), range)
    } else if let Some(part) = esc_part {
        let shown = truncate(part, max_text);
        let len = width(&shown);
        (shown, (len > 0).then_some((0, len)))
    } else {
        (footer.to_owned(), None)
    };

    let title_text = format!(" {shown} ");
    let hit_span = esc_range.map(|(col, len)| {
        let shown_w = width(&shown);
        let left = if col == 0 { 0 } else { 1 + col };
        let right = if col + len == shown_w {
            shown_w + 2
        } else {
            1 + col + len
        };
        (left, right - left)
    });
    (title_text, hit_span)
}

/// Registers [`HitId::PopupEscape`] on the bottom border of `rect` for the span
/// returned by [`popup_footer`]. Must be called after `HitId::Overlay` so it wins hit
/// testing on the border row.
pub(super) fn register_popup_escape(
    app: &mut App,
    rect: Rect,
    footer_text: &str,
    hit_span: Option<(usize, usize)>,
) {
    let Some((offset, len)) = hit_span else {
        return;
    };
    if rect.height < 2 || rect.width < 3 || len == 0 {
        return;
    }
    let avail = rect.width.saturating_sub(2) as usize;
    let total_w = width(footer_text).min(avail);
    let title_x = rect.right().saturating_sub(1 + total_w as u16);
    let x = title_x.saturating_add(offset as u16);
    let max_w = rect.right().saturating_sub(1).saturating_sub(x);
    let w = (len as u16).min(max_w);
    if w > 0 {
        app.hits
            .add(Rect::new(x, rect.bottom() - 1, w, 1), HitId::PopupEscape);
    }
}

/// Dims the screen, registers the backdrop and draws an empty popup frame.
/// Returns the area inside the border, with one column of padding.
pub(super) fn popup(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    title: &str,
    footer: &str,
) -> Rect {
    let title = (title, Role::TitleFocused);
    popup_titled(frame, app, area, rect, title, footer)
}

/// [`popup`] with its title in the look of `role`.
fn popup_titled(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    (title, role): (&str, Role),
    footer: &str,
) -> Rect {
    let (footer_text, esc_span) = popup_footer(footer, rect.width.saturating_sub(2) as usize);
    super::dim_backdrop(frame, app, area, Some(rect));
    app.hits.add(area, HitId::Backdrop);
    app.hits.add(rect, HitId::Overlay);
    register_popup_escape(app, rect, &footer_text, esc_span);
    let theme = &app.theme;
    // A wide glyph immediately to the left of the popup's left border occupies two
    // columns; leaving it intact makes ratatui skip the border cell at `rect.x`.
    super::menu::clear_left_wide_glyph(frame, area, rect);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            theme.style(role),
        )))
        .title_bottom(
            Line::from(Span::styled(footer_text, theme.style(Role::Muted))).right_aligned(),
        );
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    )
}

/// [`popup`] with what became of something in place of its title, in the look of `role`: for a
/// window with no row left for that, where the title says nothing that cannot be seen below it.
/// None of its rows moves when that comes, nor when it goes.
pub(super) fn popup_told(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    (text, role): (&str, Role),
    footer: &str,
) -> Rect {
    // (The corners, and a space on either side.)
    let room = usize::from(rect.width).saturating_sub(4);
    let title = truncate(&sanitize_line(text), room);
    popup_titled(frame, app, area, rect, (&title, role), footer)
}

/// Draws what a window says in its last row, `inner` being its inside. What became of something is
/// not cut for want of a second row where there is one to spare: it begins in the blank rows right
/// above, as far up as it needs. So this comes after all else is drawn. A hint (muted) keeps to one.
/// A row that takes a click is not blank, whatever it shows: a name may be of nothing but spaces.
pub(super) fn draw_last_row(frame: &mut Frame, app: &App, inner: Rect, (text, role): (&str, Role)) {
    if inner.is_empty() {
        return;
    }
    let theme = &app.theme;
    let text = &sanitize_line(text);
    let room = usize::from(inner.width);
    let lines = match role == Role::Muted {
        true => vec![text.to_owned()],
        false => wrap_at_spaces(text, room),
    };
    let last = inner.bottom() - 1;
    let buffer = frame.buffer_mut();
    // (What was drawn before the window lies below it.)
    let hits = app.hits.entries().iter().rev();
    let targets = hits.take_while(|(_, hit)| *hit != HitId::Overlay);
    let is_free = |y: u16| {
        let row = Rect::new(inner.x, y, inner.width, 1);
        targets.clone().all(|(at, _)| !at.intersects(row))
    };
    let is_blank =
        |y: &u16| is_free(*y) && (inner.x..inner.right()).all(|x| buffer[(x, *y)].symbol() == " ");
    let above = (inner.y..last).rev().take(lines.len().saturating_sub(1));
    let rows = 1 + above.take_while(is_blank).count();
    let lines = lines.into_iter().map(|line| (line, ())).collect();
    let lines = fit_lines(lines, rows, room);
    let first = inner.bottom() - lines.len() as u16;
    for ((line, ()), y) in lines.into_iter().zip(first..) {
        // (With blanks up to the end, over whatever stood there.)
        let line = Line::from(Span::styled(fit(&line, room), theme.style(role)));
        let at = Rect::new(inner.x, y, inner.width, 1);
        super::draw_line(frame.buffer_mut(), at, &line);
    }
}

/// How many of the last `free` rows a list leaves to [`draw_last_row`] for `error`, so that it is
/// there whole. One row at least stays the list's.
pub(super) fn rows_of_error(error: &str, columns: u16, free: u16) -> u16 {
    let lines = wrap_at_spaces(&sanitize_line(error), columns.into()).len();
    (lines as u16).min(free.saturating_sub(1)).max(1)
}

/// `text` cut or padded to exactly `columns` on screen.
pub(super) fn fit(text: &str, columns: usize) -> String {
    let mut out = truncate(text, columns);
    let used = width(&out);
    out.extend(std::iter::repeat_n(' ', columns.saturating_sub(used)));
    out
}

pub(super) fn centered(area: Rect, width: u16, height: u16) -> Option<Rect> {
    let width = width.min(area.width.saturating_sub(2));
    let height = height.min(area.height.saturating_sub(1));
    (width >= 20 && height >= 5).then(|| {
        Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        )
    })
}

pub(super) fn row(inner: Rect, n: u16) -> Rect {
    if n < inner.height {
        Rect::new(inner.x, inner.y + n, inner.width, 1)
    } else {
        Rect::default()
    }
}

pub(super) fn button(frame: &mut Frame, theme: &Theme, rect: Rect, label: &str, focused: bool) {
    let style = if focused {
        theme.style(Role::Pill)
    } else {
        theme.style(Role::StatusKey)
    };
    frame.render_widget(Line::from(Span::styled(label.to_owned(), style)), rect);
}

pub(super) fn draw_paste_text(frame: &mut Frame, app: &mut App, row_rect: Rect) {
    if row_rect.width == 0 || row_rect.height == 0 {
        return;
    }
    const PASTE: &str = " Paste text ";
    let w = (width(PASTE) as u16).min(row_rect.width);
    let paste_rect = Rect::new(row_rect.x, row_rect.y, w, row_rect.height);
    button(frame, &app.theme, paste_rect, PASTE, false);
    app.hits.add(paste_rect, HitId::PasteText);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice_span(text: &str, span: (usize, usize)) -> String {
        let (start, len) = span;
        let mut col = 0usize;
        let mut out = String::new();
        for ch in text.chars() {
            let cw = width(&ch.to_string());
            if col >= start && col < start + len {
                out.push(ch);
            }
            col += cw;
        }
        out
    }

    #[test]
    fn popup_footer_wide_unchanged_and_spans_only_the_esc_part() {
        // Esc part at the start.
        let (text, span) = popup_footer("Esc close · Enter open", 40);
        assert_eq!(text, " Esc close · Enter open ");
        assert_eq!(slice_span(&text, span.unwrap()), " Esc close");

        // Esc part in the middle.
        let (text, span) = popup_footer("↑↓ move · Esc back · Enter ok", 40);
        assert_eq!(text, " ↑↓ move · Esc back · Enter ok ");
        assert_eq!(slice_span(&text, span.unwrap()), "Esc back");

        // Esc part at the end.
        let (text, span) = popup_footer("↑↓ move · Enter pick · Esc close", 40);
        assert_eq!(text, " ↑↓ move · Enter pick · Esc close ");
        assert_eq!(slice_span(&text, span.unwrap()), "Esc close ");
    }

    #[test]
    fn popup_footer_narrow_draws_esc_part_alone_and_truncates_when_even_it_overflows() {
        // Whole footer (32 cols + 2 spaces = 34) does not fit in avail=20 -> Esc part alone.
        let (text, span) = popup_footer("↑↓ move · Enter pick · Esc close", 20);
        assert_eq!(text, " Esc close ");
        assert_eq!(span, Some((0, width(&text))));

        // Even the Esc part ("Enter or Esc close", 18 cols) overflows avail=12 (max_text=10).
        let (text, span) = popup_footer("↑↓ move · Enter or Esc close", 12);
        assert!(width(&text) <= 12, "{text:?}");
        assert!(!text.contains('·'), "{text:?}");
        assert_eq!(span, Some((0, width(&text))));
    }

    #[test]
    fn popup_footer_without_esc_part_stays_unchanged_with_no_hit_span() {
        assert_eq!(
            popup_footer("Enter close", 40),
            (" Enter close ".to_owned(), None)
        );
        assert_eq!(
            popup_footer("Enter close", 6),
            (" Enter close ".to_owned(), None)
        );
        assert_eq!(popup_footer("", 40), ("  ".to_owned(), None));
    }

    /// The rows of a window of 20 columns with these in it, after this was told in the last one.
    fn told(rows: &[&str], text: &str, role: Role) -> Vec<String> {
        told_above(rows, None, text, role)
    }

    /// The same, where the row `target` takes a click.
    fn told_above(rows: &[&str], target: Option<u16>, text: &str, role: Role) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let area = Rect::new(0, 0, 20, rows.len() as u16);
        let mut app = App::demo();
        app.hits.clear();
        app.hits.add(area, HitId::KeywordRow(1));
        app.hits.add(area, HitId::Backdrop);
        app.hits.add(area, HitId::Overlay);
        if let Some(y) = target {
            app.hits.add(Rect::new(0, y, 20, 1), HitId::KeywordRow(0));
        }
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                for (text, at) in rows.iter().zip(area.rows()) {
                    frame.render_widget(*text, at);
                }
                draw_last_row(frame, &app, area, (text, role));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| (0..area.width).map(move |x| buffer[(x, y)].symbol());
        (0..area.height)
            .map(|y| row(y).collect::<String>().trim_end().to_owned())
            .collect()
    }

    /// In place of a title: in its own look, and not bold as the title is.
    #[test]
    fn what_is_told_in_the_title_looks_as_it_does_in_a_row() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::style::Modifier;

        let mut app = App::demo();
        let theme = app.theme.clone();
        let area = Rect::new(0, 0, 30, 5);
        let mut looks = |role| {
            let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            let told = ("Saving…", role);
            let draw = |frame: &mut Frame| {
                popup_told(frame, &mut app, area, area, told, "Esc close");
            };
            terminal.draw(draw).unwrap();
            let buffer = terminal.backend().buffer();
            // With the blank on either side.
            let cells = (1..10).map(|x| buffer[(x, 0)].clone());
            cells.collect::<Vec<_>>()
        };
        for role in [Role::Muted, Role::Error, Role::StatusOk] {
            let cells = looks(role);
            let text: String = cells.iter().map(|cell| cell.symbol()).collect();
            assert_eq!(text, " Saving… ");
            for cell in cells {
                assert_eq!(Some(cell.fg), theme.style(role).fg, "{role:?}");
                assert!(!cell.modifier.contains(Modifier::BOLD), "{role:?}");
            }
        }
    }

    #[test]
    fn what_became_of_it_takes_blank_rows_and_no_others() {
        const ERROR: &str = "The server is not there just now";
        let error = |rows: &[&str]| told(rows, ERROR, Role::Error);
        assert_eq!(
            error(&["a", "", "", "a hint"]),
            ["a", "", "The server is not", "there just now"]
        );
        assert_eq!(
            error(&["", "a", "b", "a hint that is long"]),
            ["", "a", "b", "The server is not…"]
        );
        assert_eq!(error(&[""]), ["The server is not…"]);
        // A short one leaves the rows above it, and a hint does so however long it is.
        assert_eq!(
            told(&["a", "", ""], "Saved.", Role::StatusOk),
            ["a", "", "Saved."]
        );
        assert_eq!(
            told(&["a", "", ""], ERROR, Role::Muted),
            ["a", "", "The server is not t…"]
        );
        assert_eq!(told(&["a", "b"], "", Role::Muted), ["a", ""]);
        // A row that takes a click stays free, also where it shows nothing.
        assert_eq!(
            told_above(&["a", "", ""], Some(1), ERROR, Role::Error),
            ["a", "", "The server is not…"]
        );
        // What a server says stands there as text.
        assert_eq!(
            told(&["a", "b"], "No\u{1b}[2J\nway", Role::Error),
            ["a", "No[2J way"]
        );
    }
}
