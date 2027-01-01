//! The threads popup: a room's threads, newest activity first, with a filter and an
//! "only mine" switch.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::field::{Field, form_field};
use super::hit::{HitId, InputTarget};
use super::modal::{centered, draw_last_row, popup, row, rows_of_error};
use crate::app::App;
use crate::modal::{ThreadsLoad, ThreadsPopup};
use crate::model::{ThreadInfo, fit_name};
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};

const WIDTH: u16 = 76;
const HEIGHT: u16 = 22;
/// Rows above the list: the filter and the status line.
const LIST_Y: u16 = 2;

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, list: &mut ThreadsPopup) {
    let Some(rect) = centered(area, WIDTH, HEIGHT) else {
        return;
    };
    let room = truncate(
        &sanitize_line(&list.room_name),
        (rect.width as usize).saturating_sub(16),
    );
    let inner = popup(
        frame,
        app,
        area,
        rect,
        &format!("Threads — {room}"),
        "Enter open · Tab only mine · Esc close",
    );
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height == 0 {
        return;
    }
    let filter_row = row(inner, 0);
    let filter = Field::new("Filter", &mut list.filter, InputTarget::ThreadsFilter);
    form_field(
        frame,
        &mut app.hits,
        &theme,
        filter_row,
        filter.focused(true),
    );
    // Why the server's list did not come stands below the threads that are known all the same, so
    // that none of them moves. In a very low window it has the status line.
    let free = inner.height.saturating_sub(LIST_Y);
    let failure = list.failure().map(str::to_owned);
    let (above, below) = match failure {
        Some(failure) if free < 2 => (Some(failure), None),
        failure => (None, failure),
    };
    status_line(frame, app, &theme, row(inner, 1), list, above.as_deref());

    let told = below
        .as_ref()
        .map_or(0, |failure| rows_of_error(failure, inner.width, free));
    // Two lines a thread where there is room for it.
    let space = (free - told) as usize;
    let card = if space >= 2 { 2 } else { 1 };
    let fit = space / card;
    let rows = list.rows();
    list.place.show(fit, card, rows);
    if fit > 0 {
        if rows == 0 {
            frame.render_widget(
                Line::from(Span::styled(
                    truncate(empty_text(list), inner.width as usize),
                    theme.style(Role::Muted),
                )),
                row(inner, LIST_Y),
            );
        }
        for offset in 0..fit.min(rows.saturating_sub(list.place.scroll)) {
            let index = list.place.scroll + offset;
            let y = inner.y + LIST_Y + (offset * card) as u16;
            let rect = Rect::new(inner.x, y, inner.width, card as u16);
            let selected = index == list.place.selected;
            let hit = match list.thread_at(index) {
                Some(thread) => {
                    thread_card(frame, &theme, rect, thread, selected);
                    HitId::ThreadRow(index)
                }
                None => {
                    let label = if list.load == ThreadsLoad::Loading {
                        "  Loading more threads…"
                    } else {
                        "  Load more threads"
                    };
                    frame.render_widget(
                        Line::from(Span::styled(
                            truncate(label, rect.width as usize),
                            theme.style(Role::Link),
                        )),
                        Rect::new(rect.x, rect.y, rect.width, 1),
                    );
                    HitId::ThreadsMore
                }
            };
            if selected {
                frame
                    .buffer_mut()
                    .set_style(rect, theme.style(Role::MessageSelected));
            }
            app.hits.add(rect, hit);
        }
    }
    if let Some(failure) = &below {
        draw_last_row(frame, app, inner, (failure, Role::Error));
    }
}

/// How far the list has come, or `failure`, on the left; the "only mine" switch on the right.
fn status_line(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    list: &ThreadsPopup,
    failure: Option<&str>,
) {
    if rect.width == 0 {
        return;
    }
    let switch = format!("{} Only mine", if list.mine { "●" } else { "○" });
    let switch_width = width(&switch) as u16;
    let shows_switch = rect.width >= switch_width + 12;
    let room = if shows_switch {
        rect.width - switch_width - 2
    } else {
        rect.width
    };
    let (text, role) = match failure {
        Some(failure) => (sanitize_line(failure), Role::Error),
        None => (status_text(list), Role::Muted),
    };
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&text, room as usize),
            theme.style(role),
        )),
        Rect::new(rect.x, rect.y, room, 1),
    );
    if shows_switch {
        let at = Rect::new(rect.right() - switch_width, rect.y, switch_width, 1);
        let style = if list.mine {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Muted)
        };
        frame.render_widget(Line::from(Span::styled(switch, style)), at);
        app.hits.add(at, HitId::ThreadsMine);
    }
}

fn status_text(list: &ThreadsPopup) -> String {
    if list.load == ThreadsLoad::Loading && list.listed.is_empty() {
        return "Loading threads…".to_owned();
    }
    let count = list.shown.len();
    if !list.filter.as_str().trim().is_empty() {
        return format!("{count} matching");
    }
    let noun = if count == 1 { "thread" } else { "threads" };
    let known = match list.load {
        ThreadsLoad::Loading | ThreadsLoad::More => " so far",
        ThreadsLoad::Failed => " loaded",
        ThreadsLoad::Done => "",
    };
    format!("{count} {noun}{known}")
}

fn empty_text(list: &ThreadsPopup) -> &'static str {
    if list.load == ThreadsLoad::Loading {
        ""
    } else if !list.filter.as_str().trim().is_empty() {
        "No matching threads."
    } else if list.load == ThreadsLoad::Failed {
        "No threads in the loaded messages."
    } else if list.mine {
        "No threads you started or answered in."
    } else {
        "No threads in this room yet."
    }
}

/// Who started the thread, how many replies, whether some are new, and who answered
/// last and when; below, the start of the first message.
fn thread_card(frame: &mut Frame, theme: &Theme, rect: Rect, thread: &ThreadInfo, selected: bool) {
    let room = rect.width as usize;
    let marker = if selected { "› " } else { "  " };
    // A name told apart by its user ID keeps the ID (see `fit_name`).
    let latest = match (&thread.latest_sender, &thread.latest_when) {
        (Some(who), Some(when)) => {
            let when = format!(" · {}", sanitize_line(when));
            let who = fit_name(&sanitize_line(who), (room / 3).saturating_sub(width(&when)));
            format!("{who}{when}")
        }
        (Some(who), None) => fit_name(&sanitize_line(who), room / 3),
        (None, Some(when)) => sanitize_line(when),
        (None, None) => String::new(),
    };
    let latest = truncate(&latest, room / 3);
    let replies = match thread.replies {
        1 => " · 1 reply".to_owned(),
        n => format!(" · {n} replies"),
    };
    let new = if thread.unread { " · new" } else { "" };
    // What is left of the line once the marker and the newest reply have their place;
    // the count keeps its place before the name does.
    let left = room.saturating_sub(width(marker) + width(&latest) + 1);
    let counts = width(&replies) + width(new);
    let sender = fit_name(
        &sanitize_line(&thread.sender),
        left.saturating_sub(counts).max(left.min(8)),
    );
    let mut used = width(&sender);
    let mut spans = vec![
        Span::styled(
            marker,
            theme.style(if selected {
                Role::TitleFocused
            } else {
                Role::Muted
            }),
        ),
        Span::styled(sender, theme.style(Role::Text).add_modifier(Modifier::BOLD)),
    ];
    let mut push = |text: &str, style: Style| {
        let text = truncate(text, left.saturating_sub(used));
        used += width(&text);
        spans.push(Span::styled(text, style));
    };
    push(&replies, theme.style(Role::Muted));
    // As the line under a message that started a thread says it.
    let link = Style {
        fg: theme.style(Role::Link).fg,
        ..Style::new()
    };
    push(new, link.add_modifier(Modifier::BOLD));
    if !latest.is_empty() {
        let gap = room.saturating_sub(width(marker) + used + width(&latest));
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(latest, theme.style(Role::Muted)));
    }
    crate::ui::draw_line(
        frame.buffer_mut(),
        Rect::new(rect.x, rect.y, rect.width, 1),
        &Line::from(spans),
    );
    if rect.height >= 2 {
        let text = truncate(&sanitize_line(&thread.text), room.saturating_sub(4));
        crate::ui::draw_line(
            frame.buffer_mut(),
            Rect::new(rect.x, rect.y + 1, rect.width, 1),
            &Line::from(vec![
                Span::raw("    "),
                Span::styled(text, theme.style(Role::Text)),
            ]),
        );
    }
}
