use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use super::hit::HitId;
use super::modal::{popup_footer, register_popup_escape};
use crate::action::Action;
use crate::app::App;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Context, Keymap, Preset};
use crate::platform::Platform;
use crate::theme::{Role, Theme};

const MOUSE_HINT: &str =
    "Mouse: click to focus · right click for a menu · wheel scrolls · drag the room list's edge";
const KEYBAR_HINT: &str = "Ctrl/Alt: tap = next key, hold = lock, tap = release";
const MISMATCH_LEGEND: &str = "by a sender's name: sent on their behalf (not this room's bridge)";

/// The keys of every list, whatever window it is in. The arrows, a page up and down go without
/// saying.
fn list_keys(keymap: &Keymap) -> [(&'static str, &'static str); 4] {
    // The key that opens the palette closes it.
    let ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
    let up = match keymap.lookup(Context::Global, ctrl_p) {
        Some(Action::OpenPalette) => "Up (in the command palette: Alt-P)",
        _ => "Up",
    };
    [
        ("Ctrl-N", "Down"),
        ("Ctrl-P", up),
        ("j / k", "Down / up, where letters are free"),
        ("Home / End", "First / last, unless in a text field"),
    ]
}

/// Appends the keys that nobody can bind to something else: those of the lists, and those of
/// the picture viewer (`← → / h l`, browser `1×` swipe, and `Esc`).
fn append_fixed_keys(
    columns: &mut [Vec<Line<'static>>],
    theme: &Theme,
    keymap: &Keymap,
    platform: Platform,
    col_w: usize,
    spaced: bool,
) {
    let mut viewer = vec![("← → / h l", "Older / newer (gallery: + videos)")];
    if platform.is_browser() {
        viewer.push(("Swipe (1×)", "Older (right) / newer (left)"));
    }
    viewer.push(("Esc", "Back to chat (gallery: back to list)"));
    let Some(target) = columns.last_mut() else {
        return;
    };
    let lists = list_keys(keymap);
    for (title, rows) in [("Lists", &lists[..]), ("Picture viewer", &viewer)] {
        if spaced && !target.is_empty() {
            target.push(Line::default());
        }
        target.push(Line::from(Span::styled(
            title,
            theme.style(Role::SidebarSection),
        )));
        for (key, description) in rows {
            let label = format!(" {key:<11} ");
            for (idx, (prefix, part)) in super::wrap_choice(&label, description, col_w)
                .into_iter()
                .enumerate()
            {
                let role = if idx == 0 {
                    Role::StatusKey
                } else {
                    Role::Text
                };
                target.push(Line::from(vec![
                    Span::styled(prefix, theme.style(role)),
                    Span::raw(part),
                ]));
            }
        }
    }
}

/// Appends the short timeline warning-sign legend at the end of the flowed columns so it
/// stays reachable when scrolling `?` on both desktop and narrow phone screens.
fn append_signs_legend(
    columns: &mut [Vec<Line<'static>>],
    theme: &Theme,
    keymap: &Keymap,
    col_w: usize,
    spaced: bool,
) {
    let Some(target) = columns.last_mut() else {
        return;
    };
    if spaced && !target.is_empty() {
        target.push(Line::default());
    }
    target.push(Line::from(Span::styled(
        "Signs",
        theme.style(Role::SidebarSection),
    )));
    let legend = match keymap.label_in(Context::Timeline, Action::MessageDetails) {
        Some(key) => format!("{MISMATCH_LEGEND}; press {key} for details"),
        None => MISMATCH_LEGEND.to_owned(),
    };
    for (idx, (prefix, part)) in super::wrap_choice(" \u{26a0} ", &legend, col_w)
        .into_iter()
        .enumerate()
    {
        if idx == 0 {
            if let Some(rest) = prefix.strip_prefix(" \u{26a0}") {
                target.push(Line::from(vec![
                    Span::raw(" "),
                    Span::styled("\u{26a0}", theme.style(Role::Error)),
                    Span::raw(rest.to_owned()),
                    Span::raw(part),
                ]));
            } else {
                target.push(Line::from(vec![
                    Span::styled(prefix, theme.style(Role::Error)),
                    Span::raw(part),
                ]));
            }
        } else {
            target.push(Line::from(vec![Span::raw(prefix), Span::raw(part)]));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Heading,
    Blank,
    BindingStart,
    BindingCont,
}

/// The heading and the bindings of one context. When `max_width` is given, descriptions
/// that exceed the column wrap onto indented continuation lines (like `wrap_choice`) so
/// nothing is cut at narrow widths.
fn section_rows(
    theme: &Theme,
    keymap: &Keymap,
    context: Context,
    platform: Platform,
    browser_voice: bool,
    max_width: Option<usize>,
) -> Vec<(RowKind, Line<'static>)> {
    let mut lines = vec![(
        RowKind::Heading,
        Line::from(Span::styled(
            context.title(),
            theme.style(Role::SidebarSection),
        )),
    )];
    for binding in keymap
        .bindings()
        .iter()
        .filter(|b| b.context == context && b.action.available_with_voice(platform, browser_voice))
    {
        let label = format!(" {:<11} ", binding.label);
        let description =
            crate::platform::action_description(platform, binding.action, binding.description);
        if let Some(max_w) = max_width {
            for (idx, (prefix, part)) in super::wrap_choice(&label, description, max_w)
                .into_iter()
                .enumerate()
            {
                if idx == 0 {
                    lines.push((
                        RowKind::BindingStart,
                        Line::from(vec![
                            Span::styled(prefix, theme.style(Role::StatusKey)),
                            Span::raw(part),
                        ]),
                    ));
                } else {
                    lines.push((
                        RowKind::BindingCont,
                        Line::from(vec![Span::raw(prefix), Span::raw(part)]),
                    ));
                }
            }
        } else {
            lines.push((
                RowKind::BindingStart,
                Line::from(vec![
                    Span::styled(label, theme.style(Role::StatusKey)),
                    Span::raw(description),
                ]),
            ));
        }
    }
    lines
}

/// Lays the sections out in `columns` columns of about the same length, so that the
/// overlay is as low as it can be. `spaced` puts a blank line between sections. A
/// section that runs on into the next column gets its heading again there, a heading
/// never ends up alone at the bottom of a column, and a wrapped binding is never split
/// across columns.
fn flow(
    theme: &Theme,
    sections: &[(Context, Vec<(RowKind, Line<'static>)>)],
    columns: usize,
    spaced: bool,
) -> Vec<Vec<Line<'static>>> {
    let mut flat: Vec<(RowKind, Context, Line<'static>)> = Vec::new();
    for (context, section) in sections {
        if spaced && !flat.is_empty() {
            flat.push((RowKind::Blank, *context, Line::default()));
        }
        for (kind, line) in section {
            flat.push((*kind, *context, line.clone()));
        }
    }
    let columns = columns.max(1);
    let mut out = Vec::new();
    let mut rest = flat.as_slice();
    for column in 0..columns {
        let mut lines: Vec<Line> = Vec::new();
        if let Some((RowKind::BindingStart | RowKind::BindingCont, context, _)) = rest.first() {
            lines.push(Line::from(Span::styled(
                format!("{} (continued)", context.title()),
                theme.style(Role::SidebarSection),
            )));
        }
        let mut take = (rest.len() + lines.len()).div_ceil(columns - column) - lines.len();
        take = take.min(rest.len());
        // Not a heading or a blank line as the last thing in a column, and never split
        // a wrapped binding between its key row and a continuation line.
        while take > 0
            && take < rest.len()
            && (matches!(rest[take - 1].0, RowKind::Heading | RowKind::Blank)
                || rest[take].0 == RowKind::BindingCont)
        {
            take -= 1;
        }
        let (now, later) = rest.split_at(take);
        lines.extend(now.iter().map(|(_, _, line)| line.clone()));
        out.push(lines);
        // No blank line at the top of the next column.
        rest = match later.first() {
            Some((RowKind::Blank, _, _)) => &later[1..],
            _ => later,
        };
    }
    out
}

fn sections_rows(
    theme: &Theme,
    keymap: &Keymap,
    platform: Platform,
    browser_voice: bool,
    max_width: Option<usize>,
) -> Vec<(Context, Vec<(RowKind, Line<'static>)>)> {
    Context::ALL
        .into_iter()
        .map(|context| {
            (
                context,
                section_rows(theme, keymap, context, platform, browser_voice, max_width),
            )
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn sections(
    theme: &Theme,
    keymap: &Keymap,
    platform: Platform,
) -> Vec<(Context, Vec<Line<'static>>)> {
    sections_rows(theme, keymap, platform, false, None)
        .into_iter()
        .map(|(context, rows)| (context, rows.into_iter().map(|(_, line)| line).collect()))
        .collect()
}

fn help_version_title(app: &App, left_title: &str, popup_width: u16) -> Option<String> {
    let left_w = crate::text::width(left_title) as u16;
    let avail = usize::from(popup_width.saturating_sub(left_w + 4));
    if avail < 3 {
        return None;
    }
    let full = format!(" {} ", app.app_version_label());
    if crate::text::width(&full) <= avail {
        return Some(full);
    }
    let short_raw = app.version_label();
    let short = format!(" {short_raw} ");
    if crate::text::width(&short) <= avail {
        return Some(short);
    }
    Some(format!(
        " {} ",
        crate::text::truncate(&short_raw, avail - 2)
    ))
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme.clone();

    // Two columns when there is room, otherwise one long one. Every key has to be
    // reachable: the blank lines go first, then the mouse hint, and what still does
    // not fit can be scrolled to.
    let columns_wanted = if area.width >= 100 { 2 } else { 1 };
    let width = if columns_wanted == 2 {
        96
    } else {
        56.min(area.width.saturating_sub(2))
    };
    let inner_text_w = width.saturating_sub(4).max(1) as usize;
    let col_w = (inner_text_w / columns_wanted).max(1);
    let sections = sections_rows(
        &theme,
        &app.keymap,
        app.platform,
        app.browser_voice_enabled(),
        Some(col_w),
    );
    // Rows for keys when the status line below stays visible.
    let room = area.height.saturating_sub(3) as usize;
    let rows_of = |columns: &[Vec<Line>]| columns.iter().map(Vec::len).max().unwrap_or(0);
    let mut columns = flow(&theme, &sections, columns_wanted, true);
    append_fixed_keys(&mut columns, &theme, &app.keymap, app.platform, col_w, true);
    append_signs_legend(&mut columns, &theme, &app.keymap, col_w, true);
    if rows_of(&columns) > room {
        columns = flow(&theme, &sections, columns_wanted, false);
        append_fixed_keys(
            &mut columns,
            &theme,
            &app.keymap,
            app.platform,
            col_w,
            false,
        );
        append_signs_legend(&mut columns, &theme, &app.keymap, col_w, false);
    }
    let rows = rows_of(&columns);
    let keybar_visible = app.key_bar_visible();
    // Tight: the overlay may cover the status line too, for one more row of keys, unless
    // a Reload offer (an update's, or the sync's) or a stopped-worker Restart pill needs
    // the status line visible and clickable.
    let keep_status = matches!(
        app.banner(),
        crate::app::UpdateBanner::Offer | crate::app::UpdateBanner::SyncReload
    ) || app.worker_stopped();
    let most = if rows > room && !keep_status {
        area.height
    } else {
        area.height.saturating_sub(1)
    };
    let hint_lines: Vec<String> = if keybar_visible {
        let mut wrapped = crate::text::wrap_at_spaces(KEYBAR_HINT, inner_text_w);
        if wrapped.len() > 2 {
            wrapped.truncate(2);
            if let Some(last) = wrapped.last_mut() {
                *last = crate::text::truncate(last, inner_text_w);
            }
        }
        if most.saturating_sub(2) >= wrapped.len() as u16 + 3 {
            wrapped
        } else {
            Vec::new()
        }
    } else if room > rows {
        vec![MOUSE_HINT.to_owned()]
    } else {
        Vec::new()
    };
    let hint_rows = hint_lines.len() as u16;
    let height = (rows as u16 + 2 + hint_rows).min(most);
    if width < 4 || height < 3 {
        return;
    }
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (most - height) / 2,
        width,
        height,
    );
    app.hits.add(area, HitId::Backdrop);
    app.hits.add(popup, HitId::Overlay);

    let visible = (height - 2 - hint_rows) as usize;
    let title = match app.keymap.preset() {
        Preset::Default => "Keys".to_owned(),
        preset => format!("Keys ({})", preset.name()),
    };
    let title = format!(" {} ", app.help_lines.drawn(visible, rows, &title));
    let footer = if rows > visible {
        "↑↓ scroll · Esc to close"
    } else {
        "Esc to close"
    };
    let (footer_text, esc_span) = popup_footer(footer, popup.width.saturating_sub(2) as usize);
    register_popup_escape(app, popup, &footer_text, esc_span);

    // Dim everything behind the overlay.
    super::dim_backdrop(frame, app, area, Some(popup));
    super::menu::clear_left_wide_glyph(frame, area, popup);
    frame.render_widget(Clear, popup);
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text))
        .title(Line::from(Span::styled(
            title.clone(),
            theme.style(Role::TitleFocused),
        )))
        .title_bottom(
            Line::from(Span::styled(footer_text, theme.style(Role::Muted))).right_aligned(),
        );
    if let Some(ver) = help_version_title(app, &title, popup.width) {
        block =
            block.title(Line::from(Span::styled(ver, theme.style(Role::Muted))).right_aligned());
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let inner = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let [keys, hint] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(hint_rows)]).areas(inner);
    let scroll = (app.help_lines.scroll as u16, 0);
    let count = columns.len() as u16;
    for (n, lines) in columns.into_iter().enumerate() {
        let column = keys.width / count.max(1);
        let rect = Rect::new(keys.x + n as u16 * column, keys.y, column, keys.height);
        frame.render_widget(Paragraph::new(lines).scroll(scroll), rect);
    }
    if !hint_lines.is_empty() {
        let style = theme.style(Role::Muted);
        let lines: Vec<Line<'static>> = hint_lines
            .into_iter()
            .map(|line| Line::from(Span::styled(line, style)))
            .collect();
        frame.render_widget(Paragraph::new(lines), hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections_text(columns: usize, spaced: bool) -> Vec<Vec<String>> {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let keymap = Keymap::default();
        text(&flow(
            &theme,
            &sections_rows(&theme, &keymap, Platform::Terminal, false, None),
            columns,
            spaced,
        ))
    }

    #[test]
    fn narrow_descriptions_wrap_without_cutting() {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let keymap = Keymap::default();
        for screen_w in [41u16, 36] {
            let popup_w = 56.min(screen_w.saturating_sub(2));
            let col_w = popup_w.saturating_sub(4).max(1) as usize;
            let rows = sections_rows(&theme, &keymap, Platform::Browser, false, Some(col_w));
            let flowed = flow(&theme, &rows, 1, false);
            assert_eq!(flowed.len(), 1);
            let lines: Vec<String> = flowed[0].iter().map(ToString::to_string).collect();
            for line in &lines {
                assert!(
                    crate::text::width(line) <= col_w,
                    "help line exceeds {col_w} cols at screen width {screen_w}: {line:?}"
                );
            }
            let joined = lines.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ");
            for expected in [
                "Close, cancel or go back",
                "Newest room with notifications",
                "Next space (then all rooms)",
                "Hide or show the room list",
            ] {
                assert!(
                    joined.contains(expected),
                    "expected full description {expected:?} at screen width {screen_w}"
                );
            }
        }
    }

    fn text(columns: &[Vec<Line<'static>>]) -> Vec<Vec<String>> {
        columns
            .iter()
            .map(|lines| lines.iter().map(ToString::to_string).collect())
            .collect()
    }

    #[test]
    fn columns_balance_and_keep_every_key() {
        let bindings = crate::keymap::DEFAULT.len();
        for spaced in [true, false] {
            for columns in [1, 2, 3] {
                let flowed = sections_text(columns, spaced);
                assert_eq!(flowed.len(), columns);
                // Nothing is lost, whatever the layout.
                let keys = flowed
                    .iter()
                    .flatten()
                    .filter(|line| line.starts_with(' '))
                    .count();
                assert_eq!(keys, bindings, "{columns} columns, spaced: {spaced}");
                for column in &flowed {
                    // No column starts or ends with a blank line or ends on a heading.
                    let (first, last) = (column.first().unwrap(), column.last().unwrap());
                    assert!(!first.is_empty() && !last.is_empty());
                    assert!(last.starts_with(' '), "{last:?} ends a column");
                }
                if columns == 2 {
                    let (a, b) = (flowed[0].len() as isize, flowed[1].len() as isize);
                    assert!((a - b).abs() <= 2, "{a} and {b} lines");
                    // A section that runs over says whose keys follow.
                    assert!(!flowed[1][0].starts_with(' '));
                }
            }
        }
    }

    #[test]
    fn signs_legend_explains_mismatch_mark_and_fits_column_width() {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let keymap = Keymap::default();
        let warn_style = theme.style(Role::Error);
        for col_w in [20, 32, 46] {
            let mut cols = vec![vec![Line::from("existing")]];
            append_signs_legend(&mut cols, &theme, &keymap, col_w, true);
            for line in &cols[0] {
                assert!(
                    crate::text::width(&line.to_string()) <= col_w,
                    "legend line wider than {col_w}: {:?}",
                    line.to_string()
                );
            }
            let joined: String = cols[0]
                .iter()
                .map(|l| l.to_string().trim().to_owned())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(joined.contains("Signs"), "{joined}");
            assert!(joined.contains("\u{26a0}"), "{joined}");
            assert!(joined.contains("not this room's bridge"), "{joined}");
            assert!(
                cols[0]
                    .iter()
                    .flat_map(|l| &l.spans)
                    .any(|s| s.content == "\u{26a0}" && s.style == warn_style),
                "legend ⚠ should use Role::Error"
            );
        }
    }

    #[test]
    fn the_keys_of_lists_and_of_the_picture_viewer_are_in_the_help_and_fit_its_columns() {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let keymap = Keymap::default();
        for platform in [Platform::Terminal, Platform::Browser] {
            for col_w in [20, 32, 46] {
                let mut cols = vec![vec![Line::from("existing")]];
                append_fixed_keys(&mut cols, &theme, &keymap, platform, col_w, true);
                for line in &cols[0] {
                    assert!(
                        crate::text::width(&line.to_string()) <= col_w,
                        "help line wider than {col_w} on {platform:?}: {:?}",
                        line.to_string()
                    );
                }
                let joined: String = cols[0]
                    .iter()
                    .map(|l| l.to_string().trim().to_owned())
                    .collect::<Vec<_>>()
                    .join(" ");
                for (key, _) in list_keys(&keymap) {
                    assert!(joined.contains(key), "{key} in {joined}");
                }
                assert!(joined.contains("Picture viewer"), "{joined}");
                assert!(joined.contains("← → / h l"), "{joined}");
                assert!(joined.contains("Older / newer"), "{joined}");
                assert_eq!(joined.contains("Swipe (1×)"), platform.is_browser());
                assert!(joined.contains("Esc"), "{joined}");
            }
        }
    }

    #[test]
    fn the_help_names_other_keys_where_others_are_bound() {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let shown = |keys: &str| {
            let config = crate::config::Config::parse(keys).unwrap();
            let keymap = Keymap::from_config(&config).0;
            let mut cols = vec![Vec::new()];
            append_fixed_keys(&mut cols, &theme, &keymap, Platform::Terminal, 200, false);
            append_signs_legend(&mut cols, &theme, &keymap, 200, false);
            text(&cols).concat().join("\n")
        };
        let preset = shown("");
        assert!(preset.contains("Up (in the command palette: Alt-P)"));
        assert!(preset.ends_with("; press i for details"), "{preset}");
        let other = shown("[keys]\npalette = \"f9\"\n[keys.timeline]\nmessage_details = \"alt-d\"");
        assert!(
            other.contains("Ctrl-P") && !other.contains("Alt-P"),
            "{other}"
        );
        assert!(other.ends_with("; press Alt-D for details"), "{other}");
        let none = shown("[keys.timeline]\nmessage_details = \"none\"");
        assert!(none.ends_with("(not this room's bridge)"), "{none}");
    }
}
