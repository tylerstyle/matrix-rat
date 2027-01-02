//! The notification keywords popup: what keywords do, a field to add one, the list with
//! a remove mark on the selected row, and a line for what is going on.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::field::{Field, form_field};
use super::hit::{HitId, InputTarget};
use super::modal::{centered, draw_last_row, popup, row, rows_of_error};
use crate::app::App;
use crate::app::question::About;
use crate::keywords::{KeywordsPopup, Pending, confirm_prompt};
use crate::manage::confirm_keys;
use crate::scroll;
use crate::text::{sanitize_line, truncate, width, wrap, wrap_at_spaces};
use crate::theme::{Role, Theme};

const WIDTH: u16 = 72;
/// List rows the popup grows to; beyond, the list scrolls.
const MOST_ROWS: usize = 12;
const INTRO: &str = "Messages with one of these words notify you like a mention. Your \
                     server keeps them, so your other clients use them too.";
const REMOVE: &str = " remove ";

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, state: &mut KeywordsPopup) {
    let inner_width = WIDTH.min(area.width.saturating_sub(2)).saturating_sub(4) as usize;
    let intro = wrap(INTRO, inner_width.max(1));
    let rows = state.keywords().len().clamp(3, MOST_ROWS);
    // The explanation, the field, a blank line before each, the list, the status line.
    let height = 2 + intro.len() + 1 + 2 + rows + 1;
    let Some(rect) = centered(area, WIDTH, height as u16) else {
        return;
    };
    let footer = if app.key_bar {
        // (No Del key there: the button `remove` stands with the keyword.)
        "Enter add · ↑↓ select · Esc close"
    } else {
        "Enter add · Del remove · ↑↓ select · Esc close"
    };
    let inner = popup(frame, app, area, rect, "Notification keywords", footer);
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height < 3 {
        return;
    }
    let asked = match app.question() {
        Some(About::Keyword(keyword)) => Some(keyword.clone()),
        _ => None,
    };
    let (status, status_role) = status_text(state);
    let told = match asked {
        Some(_) => state.made_way.as_deref(),
        None => (status_role == Role::Error).then_some(&*status),
    };
    let status_rows = |free| told.map_or(1, |error| rows_of_error(error, inner.width, free));
    // Where the screen is low, the explanation makes way for the list. It stays when
    // there is room for it and a blank line, the field and a blank line, three rows of
    // the list, and the status line. It also makes way for why something did not work, if
    // that would be cut below it.
    let mut y = 0u16;
    let below_intro = inner.height.saturating_sub(intro.len() as u16 + 1 + 2);
    if below_intro > 3 && status_rows(below_intro) == status_rows(u16::MAX) {
        for line in &intro {
            frame.render_widget(
                Line::from(Span::styled(line.as_str(), theme.style(Role::Muted))),
                row(inner, y),
            );
            y += 1;
        }
        y += 1;
    }
    let input_y = y;
    let input_row = row(inner, input_y);
    let add = Field::new("Add", &mut state.input, InputTarget::Keyword).focused(true);
    form_field(frame, &mut app.hits, &theme, input_row, add);
    let list_top = if inner.height >= input_y + 4 {
        input_y + 2
    } else {
        input_y + 1
    };

    // Why something did not work is there whole: the list gives way to it from below, down to its
    // last row.
    let free = inner.height.saturating_sub(list_top);
    let list = Rect::new(
        inner.x,
        inner.y + list_top,
        inner.width,
        free.saturating_sub(status_rows(free)),
    );
    let rows = list.height as usize;
    state
        .place
        .show(rows, 1, state.list.as_ref().map_or(0, Vec::len));
    let confirm_block: Option<(Vec<String>, Range<u16>)> = asked.as_ref().and_then(|keyword| {
        let prompt = confirm_prompt(keyword, app.key_bar);
        let lines = wrap_at_spaces(&prompt, inner.width as usize);
        let keys_rows =
            wrap_at_spaces(confirm_keys(&sanitize_line(&prompt)), inner.width as usize).len();
        let pressed = state.list.as_ref().and_then(|keywords| {
            let idx = keywords.iter().position(|k| k == keyword)?;
            let offset = idx.checked_sub(state.place.scroll)?;
            (offset < rows).then_some(list_top + offset as u16)
        });
        // The field stays uncovered, and the row that is asked about, so that a second tap
        // meets what the first one did. Where that row is scrolled out of view, the first one
        // in view does: a list that shows none of its rows looks empty.
        let free_start = input_y + 1;
        let area_h = inner.height.saturating_sub(free_start);
        let kept = pressed.unwrap_or(list_top).saturating_sub(free_start);
        let range = scroll::question_rows(area_h, kept..kept + 1, lines.len());
        let q_rows = (free_start + range.start)..(free_start + range.end);
        // A question stays open only while its key instruction can be read.
        (q_rows.len() >= keys_rows).then_some((lines, q_rows))
    });
    if confirm_block.is_some() {
        app.question_is_shown();
    }

    let question = (asked.as_deref()).zip(confirm_block.as_ref().map(|(_, q_rows)| q_rows));
    draw_list(frame, app, &theme, list, state, list_top, question);

    if let Some((lines, q_rows)) = confirm_block {
        let style = theme.style(Role::Error);
        for (line, y_rel) in lines.iter().zip(q_rows) {
            let at = row(inner, y_rel);
            crate::ui::draw_line(
                frame.buffer_mut(),
                at,
                &Line::from(Span::styled(line.as_str(), style)),
            );
        }
    } else {
        draw_last_row(frame, app, inner, (&status, status_role));
    }
}

fn draw_list(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    state: &mut KeywordsPopup,
    list_top: u16,
    question: Option<(&str, &Range<u16>)>,
) {
    let covered = question.map(|(_, q_rows)| q_rows);
    let rows = area.height as usize;
    if rows == 0 {
        return;
    }
    let Some(keywords) = &state.list else {
        if !covered.is_some_and(|r| r.contains(&list_top)) {
            frame.render_widget(
                Line::from(Span::styled("Loading…", theme.style(Role::Muted))),
                Rect::new(area.x, area.y, area.width, 1),
            );
        }
        return;
    };
    if keywords.is_empty() {
        if !covered.is_some_and(|r| r.contains(&list_top)) {
            frame.render_widget(
                Line::from(Span::styled(
                    truncate("Type a word above and press Enter.", area.width as usize),
                    theme.style(Role::Muted),
                )),
                Rect::new(area.x, area.y, area.width, 1),
            );
        }
        return;
    }
    let mark_width = width(REMOVE) as u16;
    for (offset, keyword) in keywords
        .iter()
        .skip(state.place.scroll)
        .take(rows)
        .enumerate()
    {
        if covered.is_some_and(|r| r.contains(&(list_top + offset as u16))) {
            continue;
        }
        let index = state.place.scroll + offset;
        let at = Rect::new(area.x, area.y + offset as u16, area.width, 1);
        let selected = index == state.place.selected;
        let shows_mark = selected && at.width > mark_width + 6;
        let room = (at.width as usize).saturating_sub(
            2 + if shows_mark {
                mark_width as usize + 1
            } else {
                0
            },
        );
        let style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        crate::ui::draw_line(
            frame.buffer_mut(),
            at,
            &Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    theme.style(Role::TitleFocused),
                ),
                Span::styled(truncate(&sanitize_line(keyword), room), style),
            ]),
        );
        app.hits.add(at, HitId::KeywordRow(index));
        if shows_mark {
            let mark = Rect::new(at.right() - mark_width, at.y, mark_width, 1);
            let asked = question.is_some_and(|(about, _)| about == keyword);
            let role = if asked { Role::Error } else { Role::Pill };
            frame.render_widget(Line::from(Span::styled(REMOVE, theme.style(role))), mark);
            app.hits.add(mark, HitId::KeywordRemove(index));
        }
    }
}

/// The bottom line, where nothing is asked: what is under way, what went wrong, or how many
/// there are.
fn status_text(state: &KeywordsPopup) -> (String, Role) {
    match &state.pending {
        Some((_, Pending::Add(_))) => return ("Adding…".to_owned(), Role::Muted),
        Some((_, Pending::Remove(_))) => return ("Removing…".to_owned(), Role::Muted),
        None => {}
    }
    if let Some(error) = &state.error {
        return (sanitize_line(error), Role::Error);
    }
    let Some(keywords) = &state.list else {
        return (String::new(), Role::Muted);
    };
    let text = match (keywords.len(), state.total) {
        (_, 0) => "No keywords yet".to_owned(),
        (_, 1) => "1 keyword".to_owned(),
        (shown, total) if shown < total => format!("{shown} of {total} keywords shown"),
        (_, total) => format!("{total} keywords"),
    };
    (text, Role::Muted)
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::modal::Modal;

    fn render_keywords(app: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let overlay = app.hits.rect_of(HitId::Overlay).expect("keywords overlay");
        let buf = terminal.backend().buffer();
        let x0 = overlay.x.saturating_add(1);
        let x1 = overlay.right().saturating_sub(1);
        let y0 = overlay.y.saturating_add(1);
        let y1 = overlay.bottom().saturating_sub(1);
        let mut words = Vec::new();
        for y in y0..y1 {
            let line: String = (x0..x1).map(|x| buf[(x, y)].symbol()).collect();
            words.push(line);
        }
        words
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn confirm_prompt_wraps_and_keeps_confirmed_row_in_place() {
        for (w, h) in [(34u16, 20u16), (30, 14), (24, 10)] {
            let mut app = App::demo();
            let list = vec![
                "alpha".to_owned(),
                "beta".to_owned(),
                "gamma".to_owned(),
                "delta".to_owned(),
            ];
            let mut popup = KeywordsPopup::new(Some((list, 4)));
            popup.place.selected = 2;
            app.modal = Some(Modal::Keywords(popup));
            let _ = render_keywords(&mut app, w, h);
            let before = app.hits.rect_of(HitId::KeywordRemove(2));
            app.set_window_asks(Some(About::Keyword("gamma".to_owned())));
            let shown = render_keywords(&mut app, w, h);
            assert!(
                shown.contains("Del again removes, Esc keeps"),
                "{w}x{h}: {shown}"
            );
            assert_eq!(
                app.hits.rect_of(HitId::KeywordRemove(2)),
                before,
                "confirmed row shifted at {w}x{h}"
            );
        }
    }

    /// A keyword of nothing but blanks looks like a free row, and is none: a click there selects it.
    #[test]
    fn an_error_covers_no_keyword_that_shows_nothing() {
        const ERROR: &str = "The server said that this is not allowed here, try it again later.";
        for (width, height) in [(41, 10), (41, 16), (60, 12), (80, 24)] {
            let mut app = App::demo();
            let blank = "  ".to_owned();
            let mut popup = KeywordsPopup::new(Some((vec![blank; 40], 40)));
            popup.error = Some(ERROR.to_owned());
            app.modal = Some(Modal::Keywords(popup));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let draw = |frame: &mut Frame| crate::ui::draw(frame, &mut app);
            terminal.draw(draw).unwrap();
            let buffer = terminal.backend().buffer();
            let rows = app.hits.entries().iter();
            let rows = rows.filter(|(_, hit)| matches!(hit, HitId::KeywordRow(_)));
            let mut count = 0;
            for (at, _) in rows {
                let cells = (at.x..at.right()).map(|x| buffer[(x, at.y)].symbol());
                let text: String = cells.collect();
                // (The first one is selected, and has its button.)
                let text = text.replace('›', "").replace(REMOVE, "");
                assert_eq!(text.trim(), "", "{width}x{height}, row {}", at.y);
                count += 1;
            }
            assert!(count >= 2, "{width}x{height}");
            assert!(terminal.backend().to_string().contains("The server said"));
        }
    }

    /// With three keywords the list had every row above the last line, and the reason was cut: on
    /// the phone after "the serve…".
    #[test]
    fn why_a_keyword_was_not_added_stands_there_whole_below_any_list() {
        let nobody = "Could not add the keyword: the server could not be reached";
        let either = "Could not remove the keyword: the server did not answer or did not take \
                      it; try again in a moment";
        let added = [
            "the server could not be reached",
            "the server asks to slow down; try again in a moment",
        ]
        .map(|why| format!("Added, but not as a mention (remove and add it again): {why}"));
        let maybe = "Added. It is not known whether as a mention: if it only notifies, remove it \
                     and add it again.";
        let told = added.iter().map(String::as_str);
        let told: Vec<_> = told.chain([nobody, either, maybe]).collect();
        let keyword = |n: usize| format!("word{n}");
        for (width, height, phone) in [(41, 23, true), (80, 24, false)] {
            let counts = [0, 1, 3, 12, 40];
            let all = counts
                .iter()
                .flat_map(|n| told.iter().map(|error| (*n, *error)));
            for (count, error) in all {
                let at = format!("{width}x{height}, {count} keywords");
                let mut app = App::demo();
                if phone {
                    app.set_platform(crate::platform::Platform::Browser);
                    app.set_key_bar(true);
                }
                let list: Vec<_> = (0..count).map(keyword).collect();
                let popup = KeywordsPopup::new(Some((list, count)));
                app.modal = Some(Modal::Keywords(popup));
                let _ = render_keywords(&mut app, width, height);
                let first = app.hits.rect_of(HitId::KeywordRow(0));
                let Some(Modal::Keywords(popup)) = &mut app.modal else {
                    unreachable!()
                };
                popup.error = Some(error.to_owned());
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let shown = crate::app::inventory::words_in_the_window(&app, &terminal);
                assert!(shown.contains(error), "{at}: {shown}");
                assert_eq!(app.hits.rect_of(HitId::KeywordRow(0)), first, "{at}");
                assert_eq!(first.is_some(), count > 0, "{at}");
            }
        }
    }

    /// A reason of four lines was cut after the third, while five lines above it explained what
    /// keywords are. The server's own words can be longer still.
    #[test]
    fn the_explanation_makes_way_for_a_reason_that_would_be_cut() {
        let added =
            |why: &str| format!("Added, but not as a mention (remove and add it again): {why}");
        let slow_down = added("the server asks to slow down; try again in a moment");
        let long = added(&format!(
            "not allowed ({}end)",
            "no such words here ".repeat(8)
        ));
        let short = "Could not add the keyword: the server could not be reached";
        for (width, height, phone, error, explained) in [
            (36, 20, false, slow_down.as_str(), false),
            (41, 23, true, &long, false),
            (41, 23, true, short, true),
            (80, 24, false, &slow_down, true),
            (80, 24, false, &long, false),
        ] {
            for count in [0, 1, 3, 40] {
                let at = format!("{width}x{height}, {count} keywords");
                let mut app = App::demo();
                if phone {
                    app.set_platform(crate::platform::Platform::Browser);
                    app.set_key_bar(true);
                }
                let list = (0..count).map(|n| format!("word{n}")).collect();
                let mut popup = KeywordsPopup::new(Some((list, count)));
                popup.error = Some(error.to_owned());
                app.modal = Some(Modal::Keywords(popup));
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let draw = |frame: &mut Frame| crate::ui::draw(frame, &mut app);
                terminal.draw(draw).unwrap();
                let shown = crate::app::inventory::words_in_the_window(&app, &terminal);
                assert!(shown.contains(error), "{at}: {shown}");
                // (With more keywords the window is higher, and there can be room for both.)
                if count <= 3 {
                    let explains = shown.contains("notify you like a mention");
                    assert_eq!(explains, explained, "{at}");
                }
                let first = app.hits.rect_of(HitId::KeywordRow(0));
                assert_eq!(first.is_some(), count > 0, "{at}");
            }
        }
    }

    /// "Tap remove" in the last line read as if a tap on the keyword removed it. The button that
    /// does it stands with the keyword.
    #[test]
    fn the_last_line_names_the_key_that_removes_a_keyword_and_no_tap() {
        for (columns, phone, words) in [
            (41, true, " Enter add · ↑↓ select · Esc close "),
            (80, true, " Enter add · ↑↓ select · Esc close "),
            (
                80,
                false,
                " Enter add · Del remove · ↑↓ select · Esc close ",
            ),
        ] {
            let mut app = App::demo();
            if phone {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            let list = Some((vec!["alpha".to_owned()], 1));
            app.modal = Some(Modal::Keywords(KeywordsPopup::new(list)));
            let mut terminal = Terminal::new(TestBackend::new(columns, 24)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let shown = format!("{}", terminal.backend());
            assert!(shown.contains(words), "{columns} columns: {shown}");
            assert!(shown.contains(REMOVE), "{columns} columns: {shown}");
        }
    }
}
