//! The windows for finding and making: a new chat, a new room or space, the rooms of a server,
//! and what a room looks like before joining it.

use super::{MORE_PEOPLE, SHARE_INDENT, USER_SEARCH_MAX_ROWS, fit, hit};
use crate::app::App;
use crate::app::question::About;
use crate::manage::{BrowseTarget, Click, NewPopup, Stage};
use crate::matrix::PreviewMembership;
use crate::scroll;
use crate::text::{sanitize_line, truncate, width, wrap};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::image::{Avatar, avatar_tile, draw_avatar};
use crate::ui::modal::{button, centered, field, popup, register_popup_escape, row};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

pub fn draw_new(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    match form.stage {
        Stage::Choose => chooser(frame, app, area, form),
        Stage::Create | Stage::CreateSpace => create(frame, app, area, form),
        Stage::Browse => browse(frame, app, area, form),
        Stage::Preview => preview(frame, app, area, form),
        Stage::Direct | Stage::Invite => one_field(frame, app, area, form),
    }
}

pub(super) fn chooser(frame: &mut Frame, app: &mut App, area: Rect, form: &NewPopup) {
    let count = Stage::CHOICES.len();
    let est_room = 58u16
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(10) as usize;
    let content_rows: usize = Stage::CHOICES
        .iter()
        .enumerate()
        .map(|(n, stage)| {
            let num_prefix = format!("  {} ", n + 1);
            crate::ui::wrap_choice(&num_prefix, stage.title(), est_room).len()
                + crate::ui::wrap_choice("    ", stage.summary(), est_room).len()
        })
        .sum();
    // Leave a blank row between choices when there is room (matching the wide 3-row pitch),
    // otherwise pack tightly without cutting any choice text.
    let spaced = content_rows + count.saturating_sub(1);
    let desired_h = (spaced + 4) as u16;
    let Some(rect) = centered(area, 58, desired_h) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        Stage::Choose.title(),
        "↑↓ select · Enter · Esc close",
    );
    let theme = app.theme.clone();
    let room = inner.width as usize;
    struct ChoiceItem {
        stage: Stage,
        idx: usize,
        title: Vec<(String, String)>,
        summary: Vec<(String, String)>,
    }
    let mut items: Vec<ChoiceItem> = Stage::CHOICES
        .into_iter()
        .enumerate()
        .map(|(n, stage)| {
            let marker = if form.choice == n { "› " } else { "  " };
            let title = crate::ui::wrap_choice(&format!("{marker}{} ", n + 1), stage.title(), room);
            let summary = crate::ui::wrap_choice("    ", stage.summary(), room);
            ChoiceItem {
                stage,
                idx: n,
                title,
                summary,
            }
        })
        .collect();
    let total_lines: usize = items
        .iter()
        .map(|item| item.title.len() + item.summary.len())
        .sum();
    let avail = inner.height as usize;
    let one_line_choice = |prefix: &str, text: &str| -> Vec<(String, String)> {
        let max = room.saturating_sub(width(prefix)).max(1);
        vec![(prefix.to_owned(), fit(text, max))]
    };
    // When all wrapped rows do not fit vertically (e.g. 36x12), fall back to one line
    // each with `…` so every choice — especially the selected one — stays visible; if
    // extra rows remain, let the selected choice wrap its summary.
    if total_lines > avail {
        let selected_idx = form.choice.min(count.saturating_sub(1));
        if count * 2 <= avail {
            let mut extra = avail - count * 2;
            for item in &mut items {
                let marker = if item.idx == selected_idx {
                    "› "
                } else {
                    "  "
                };
                let title_prefix = format!("{marker}{} ", item.idx + 1);
                if item.title.len() > 1 {
                    item.title = one_line_choice(&title_prefix, item.stage.title());
                }
                if item.idx == selected_idx {
                    let allowed = 1 + extra;
                    if item.summary.len() <= allowed {
                        extra = extra.saturating_sub(item.summary.len().saturating_sub(1));
                    } else if allowed == 1 {
                        item.summary = one_line_choice("    ", item.stage.summary());
                    } else {
                        item.summary.truncate(allowed);
                        if let Some((prefix, last)) = item.summary.last_mut() {
                            let max = room.saturating_sub(width(prefix)).max(1);
                            *last = fit(&format!("{last}…"), max);
                        }
                        extra = 0;
                    }
                } else if item.summary.len() > 1 {
                    item.summary = one_line_choice("    ", item.stage.summary());
                }
            }
        } else {
            // Fewer than 2 rows per choice (e.g. 36x12 -> 9 inner rows for 5 choices):
            // keep every choice's title visible on 1 row and show the selected choice's
            // summary (wrapped if room, else truncated) in the remaining rows.
            let selected_summary_budget = avail.saturating_sub(count);
            for item in &mut items {
                let marker = if item.idx == selected_idx {
                    "› "
                } else {
                    "  "
                };
                let title_prefix = format!("{marker}{} ", item.idx + 1);
                item.title = one_line_choice(&title_prefix, item.stage.title());
                if item.idx == selected_idx && selected_summary_budget > 0 {
                    if item.summary.len() > selected_summary_budget {
                        if selected_summary_budget == 1 {
                            item.summary = one_line_choice("    ", item.stage.summary());
                        } else {
                            item.summary.truncate(selected_summary_budget);
                            if let Some((prefix, last)) = item.summary.last_mut() {
                                let max = room.saturating_sub(width(prefix)).max(1);
                                *last = fit(&format!("{last}…"), max);
                            }
                        }
                    }
                } else {
                    item.summary.clear();
                }
            }
        }
    }
    let total_lines: usize = items
        .iter()
        .map(|item| item.title.len() + item.summary.len())
        .sum();
    let gap = u16::from(total_lines + count <= avail);
    let mut y = u16::from(total_lines + count.saturating_sub(1) < avail);
    // If even 1 row per choice exceeds `avail` (e.g. phone 36x12 with key bar + composer),
    // scroll the window so the selected choice stays visible.
    let start = if total_lines > avail && avail > 0 {
        let selected_idx = form.choice.min(count.saturating_sub(1));
        (selected_idx + 1).saturating_sub(avail)
    } else {
        0
    };
    for ChoiceItem {
        stage,
        idx: n,
        title: title_lines,
        summary: summary_lines,
    } in items.into_iter().skip(start)
    {
        let selected = form.choice == n;
        let style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        let marker = if selected { "› " } else { "  " };
        let num = format!("{} ", n + 1);
        for (line_i, (prefix, part)) in title_lines.into_iter().enumerate() {
            if y >= inner.height {
                break;
            }
            let r = row(inner, y);
            let line = if line_i == 0 {
                Line::from(vec![
                    Span::styled(marker, theme.style(Role::TitleFocused)),
                    Span::styled(num.clone(), theme.style(Role::StatusKey)),
                    Span::styled(part, style),
                ])
            } else {
                Line::from(vec![Span::raw(prefix), Span::styled(part, style)])
            };
            crate::ui::draw_line(frame.buffer_mut(), r, &line);
            app.hits.add(r, hit(Click::Stage(stage)));
            y += 1;
        }
        for (prefix, part) in summary_lines {
            if y >= inner.height {
                break;
            }
            let r = row(inner, y);
            frame.render_widget(
                Line::from(Span::styled(
                    format!("{prefix}{part}"),
                    theme.style(Role::Muted),
                )),
                r,
            );
            app.hits.add(r, hit(Click::Stage(stage)));
            y += 1;
        }
        y = y.saturating_add(gap);
    }
}

/// Error, or what is being waited for.
fn message_text(form: &NewPopup) -> Option<(String, Role)> {
    match (&form.busy, &form.error) {
        (Some(busy), _) => Some(((*busy).to_owned(), Role::Muted)),
        (None, Some(error)) => Some((crate::text::sanitize(error), Role::Error)),
        (None, None) => None,
    }
}

/// [`message_text`] under a form.
fn message(frame: &mut Frame, theme: &Theme, form: &NewPopup, inner: Rect, top: u16) {
    let Some((text, role)) = message_text(form) else {
        return;
    };
    let top = top.min(inner.height);
    // Wrapped as it is counted, so that what counts as shown is what is shown.
    let lines = wrap(&text, usize::from(inner.width));
    frame.render_widget(
        Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>())
            .style(theme.style(role)),
        Rect::new(inner.x, inner.y + top, inner.width, inner.height - top),
    );
}

pub(super) fn footer(form: &NewPopup) -> &'static str {
    if form.takes_message() {
        "Enter new line · Esc close"
    } else if form.busy.is_some() {
        "Esc close"
    } else if form.stage == Stage::Browse {
        if form.single {
            "↑↓ pick · Tab server · Enter preview · Esc close"
        } else {
            "↑↓ pick · Tab server · Enter preview · Esc back"
        }
    } else if form.stage == Stage::Preview {
        if form.single && !form.preview_from_browse {
            "Tab move · Enter confirm · Esc close"
        } else {
            "Tab move · Enter confirm · Esc back"
        }
    } else if form.share_offered() && form.focus == NewPopup::SHARE {
        if form.accepts() {
            "Space on/off · Enter accept · Esc close"
        } else {
            "Space on/off · Enter invite · Esc close"
        }
    } else if matches!(form.stage, Stage::Direct | Stage::Invite) && !form.user_results.is_empty() {
        if form.share_offered() {
            "↑↓ pick · Tab sharing · Enter · Esc close"
        } else if form.single {
            "↑↓ pick · Enter · Esc close"
        } else {
            "↑↓ pick · Enter · Esc back"
        }
    } else if form.share_offered() {
        if form.accepts() {
            "Tab to sharing · Enter accept · Esc close"
        } else {
            "Tab to sharing · Enter invite · Esc close"
        }
    } else if form.stage == Stage::Invite {
        if form.accepts() {
            "Enter accept · Esc close"
        } else {
            "Enter invite · Esc close"
        }
    } else if form.single {
        "Enter continue · Esc close"
    } else {
        "Enter continue · Esc back"
    }
}

/// What the last line of the window says once Esc was pressed with a message written, in
/// `room` columns: that the next one drops it. `touch`: the user taps, there or on Esc. (The
/// narrowest window there is has room for the short words.)
pub(in crate::ui) fn drop_words(touch: bool, room: usize) -> &'static str {
    let (whole, short) = if touch {
        ("Tap again to drop your message", "Tap again drops")
    } else {
        ("Esc again drops your message", "Esc again drops")
    };
    if width(whole) <= room { whole } else { short }
}

/// [`popup`] for the window that takes a message. The question whether the message goes
/// stands where the way out stood, in the colour of the other questions, and is it still.
fn message_popup(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    (title, keys): (&str, &str),
) -> Rect {
    if app.question() != Some(&About::Message) {
        return popup(frame, app, area, rect, title, keys);
    }
    app.question_is_shown();
    let words = drop_words(app.key_bar, usize::from(rect.width.saturating_sub(4)));
    let inner = popup(frame, app, area, rect, title, words);
    if app.hits.rect_of(HitId::PopupEscape).is_none() {
        // (Without the key's name in it, it is no way out to `popup`.)
        let line = format!(" {words} ");
        register_popup_escape(app, rect, &line, Some((0, width(&line))));
    }
    if let Some(at) = app.hits.rect_of(HitId::PopupEscape) {
        let style = app.theme.style(Role::Error).add_modifier(Modifier::BOLD);
        frame.buffer_mut().set_style(at, style);
    }
    inner
}

const DIRECT_HINT: &str =
    "Search by name or enter a user ID like @name:server. Any existing chat is opened.";

const MESSAGE_HINT: &str =
    "What you write goes into the chat's message box as it opens. Nothing is sent yet.";

/// The chat is being made: what is waited for, and under it the first message to them, which
/// can be written meanwhile. In the place of the form with the address, and as high.
fn starting_chat(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    let inner_w = usize::from(
        66u16
            .min(area.width.saturating_sub(2))
            .saturating_sub(4)
            .max(1),
    );
    let lines = |text: &str| crate::text::wrap_at_spaces(text, inner_w);
    let hint = lines(MESSAGE_HINT);
    let slot = hint.len().max(lines(DIRECT_HINT).len()).max(2) + 1;
    let slot = u16::try_from(slot).unwrap_or(u16::MAX);
    let Some(rect) = centered(area, 66, slot.saturating_add(8)) else {
        return;
    };
    let words = (form.stage.title(), footer(form));
    let inner = message_popup(frame, app, area, rect, words);
    let theme = app.theme.clone();
    // On a low screen the explanation gives way first, then the empty row, whom the chat is
    // with, and what is waited for: the field is there as long as the window is.
    let hint_h = hint.len() as u16;
    let (hint_h, person) = if inner.height >= slot.saturating_add(4) {
        (hint_h, slot)
    } else if inner.height > hint_h.saturating_add(4) {
        (hint_h, hint_h + 1)
    } else {
        (0, 0)
    };
    let below = inner.height.saturating_sub(person);
    let message = person + below.saturating_sub(1).min(3);
    for (i, line) in hint.into_iter().take(usize::from(hint_h)).enumerate() {
        let line = Line::from(Span::styled(line, theme.style(Role::Muted)));
        frame.render_widget(line, row(inner, i as u16));
    }
    if below >= 3 {
        let at = row(inner, person);
        field(frame, &theme, at, "User ID", &mut form.user, false, false);
    }
    if below >= 2
        && let Some((text, role)) = message_text(form)
    {
        let line = Line::from(Span::styled(text, theme.style(role)));
        crate::ui::draw_line(frame.buffer_mut(), row(inner, message - 1), &line);
    }
    let target = InputTarget::NewField(NewPopup::MESSAGE);
    let at = row(inner, message);
    let (cursor, value_rect) = field(frame, &theme, at, "Message", &mut form.message, false, true);
    app.hits.add(at, HitId::InputLabel(target));
    app.hits.add(value_rect, HitId::Input(target));
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

fn one_field(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    if form.takes_message() {
        form.no_people_shown();
        return starting_chat(frame, app, area, form);
    }
    let show_search = matches!(form.stage, Stage::Direct | Stage::Invite)
        && form.busy.is_none()
        && (!form.user_results.is_empty() || form.user_searching || form.user_more);
    if !show_search {
        form.no_people_shown();
    }
    let list_rows = if show_search {
        let people = form.user_results.len().min(USER_SEARCH_MAX_ROWS);
        (people + usize::from(form.user_more)).max(1) as u16
    } else {
        0
    };
    let accepts = form.accepts();
    let (hint, label, action) = match form.stage {
        Stage::Invite if accepts => (
            format!(
                "Let this person into {}?",
                form.room.as_ref().map_or("this room", |(_, name)| name)
            ),
            "User ID",
            " Accept ",
        ),
        Stage::Invite => (
            format!(
                "Who to invite to {}? Search by name or enter @name:server.",
                form.room.as_ref().map_or("this room", |(_, name)| name)
            ),
            "User ID",
            " Invite ",
        ),
        Stage::Direct
        | Stage::Choose
        | Stage::Create
        | Stage::CreateSpace
        | Stage::Browse
        | Stage::Preview => (DIRECT_HINT.to_owned(), "User ID", " Start chat "),
    };
    let box_w = 66u16.min(area.width.saturating_sub(2));
    let inner_w = box_w.saturating_sub(4).max(1) as usize;
    let mut hint_lines = crate::text::wrap_at_spaces(&hint, inner_w);
    let full_hint = u16::try_from(hint_lines.len()).unwrap_or(u16::MAX);
    // Keep desktop identical when the hint fits in 1–2 rows (`hint_slot = 3`,
    // `height = 11 + list_rows + show_search`), and grow when narrow widths wrap further.
    let hint_slot = full_hint.max(2).saturating_add(1);
    // An invitation says what the person can read of the past, under the switch for it
    // where the user has one.
    let offered = form.share_offered();
    let switch_row = u16::from(offered);
    let note_indent = if offered { SHARE_INDENT } else { 0 };
    let note_lines = form.past_note().map_or_else(Vec::new, |note| {
        crate::text::wrap_at_spaces(note, inner_w.saturating_sub(note_indent).max(1))
    });
    let note_rows = u16::try_from(note_lines.len()).unwrap_or(u16::MAX);
    // What was written while the chat was being made, and it was not: it goes along with the
    // next try. (Never in an invitation: the row is that of its switch.)
    let kept = form.stage == Stage::Direct && form.message_written();
    let switch_row = switch_row + u16::from(kept);
    // Two rows from the start: the popup does not jump when the switch comes.
    let past_rows = if kept {
        2
    } else if note_rows == 0 {
        0
    } else {
        switch_row
            .saturating_add(note_rows)
            .max(2)
            .saturating_add(1)
    };
    let msg_lines = message_text(form).map_or(0, |(text, _)| {
        u16::try_from(wrap(&text, inner_w).len()).unwrap_or(u16::MAX)
    });
    let controls_full = 4u16
        .saturating_add(msg_lines.max(2))
        .saturating_add(past_rows)
        .saturating_add(list_rows)
        .saturating_add(u16::from(show_search));
    let height = hint_slot.saturating_add(controls_full).saturating_add(2);
    form.message_drawn(&[]);
    let Some(rect) = centered(area, 66, height) else {
        return;
    };
    let busy = form.busy.is_some();
    let has_msg = busy || form.error.is_some();
    // Why the switch went off has to be on screen, or it stays off: where the window is that
    // low, the people found give way to it, and then the field.
    let doubted = form.says_doubt();
    let field_row = u16::from(!doubted || rect.height.saturating_sub(2) > switch_row + 2);
    let mut title = if accepts {
        "Accept a join request".to_owned()
    } else {
        form.stage.title().to_owned()
    };
    let title_w = usize::from(rect.width.saturating_sub(4));
    if field_row == 0 {
        // Nothing is typed into a field that is not there, and whom this is about is said
        // all the same.
        form.focus = NewPopup::SHARE;
        let person = sanitize_line(form.user.as_str());
        let what = if accepts { "Accept" } else { "Invite" };
        title = truncate(&format!("{what} {person}"), title_w);
    }
    let mut keys = footer(form);
    // Too long for a phone, where the switch is tapped: its key gives way, not Enter.
    if offered && !busy && width(keys) > title_w {
        keys = if accepts {
            "Enter accept · Esc close"
        } else {
            "Enter invite · Esc close"
        };
    }
    let inner = message_popup(frame, app, area, rect, (&title, keys));
    let theme = app.theme.clone();
    // It gives way to the button and the error.
    let kept = kept && inner.height > 3;
    let switch_row = u16::from(offered || kept);

    let (hint_h, input_y, shown_list_rows, past_y, note_h, btn_row, msg_row) = if inner.height
        >= hint_slot.saturating_add(controls_full)
    {
        let iy = hint_slot;
        let py = iy + if show_search { 2 + list_rows } else { 2 };
        let by = py + past_rows;
        (full_hint, iy, list_rows, py, note_rows, by, by + 2)
    } else {
        // Short screen: explanation gives way first, and search result rows are capped
        // so the input, the switch, the action button, and any error/status always stay
        // visible. What is left goes to the rest of the error, to what the switch
        // means, and then to the explanation. While something is waited for there is no
        // button, and its row is the waiting text's.
        let btn_h = u16::from(!busy);
        let msg_min = if doubted {
            msg_lines.min(inner.height.saturating_sub(field_row + switch_row + 1))
        } else {
            u16::from(has_msg)
        };
        let shown_list_rows = list_rows.min(inner.height.saturating_sub(2 + switch_row + msg_min));
        let min_controls = field_row + shown_list_rows + switch_row + btn_h + msg_min;
        let ib_gap = u16::from(!busy && inner.height > min_controls);
        let bm_gap = u16::from(if busy {
            inner.height > min_controls - msg_min + msg_lines
        } else {
            has_msg && inner.height >= min_controls + 2
        });
        let controls = min_controls + ib_gap + bm_gap;
        let spare = inner.height.saturating_sub(controls);
        let spare = spare - msg_lines.saturating_sub(msg_min).min(spare);
        let note_h = if note_rows <= spare { note_rows } else { 0 };
        let spare = spare - note_h;
        // All of the explanation, or what it says about the field alone, or none of it:
        // cut in the middle it would leave out what an address looks like.
        if full_hint >= spare && !accepts {
            hint_lines =
                crate::text::wrap_at_spaces("Search by name or enter @name:server.", inner_w);
        }
        let (hh, hgap) = match u16::try_from(hint_lines.len()) {
            Ok(lines) if lines < spare => (lines, 1),
            _ => (0, 0),
        };
        let iy = hh + hgap;
        let py = iy + field_row + shown_list_rows;
        let by = py + switch_row + note_h + ib_gap;
        let my = by + btn_h + bm_gap;
        (hh, iy, shown_list_rows, py, note_h, by, my)
    };

    for (i, line) in hint_lines.into_iter().take(usize::from(hint_h)).enumerate() {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(Role::Muted))),
            row(inner, i as u16),
        );
    }
    let input = row(inner, if field_row > 0 { input_y } else { u16::MAX });
    app.hits.add(input, hit(Click::Slot(0)));
    let value = match form.stage {
        Stage::Direct
        | Stage::Invite
        | Stage::Choose
        | Stage::Create
        | Stage::CreateSpace
        | Stage::Browse
        | Stage::Preview => &mut form.user,
    };
    let typing = !busy && form.focus == 0;
    let (cursor, value_rect) = field(frame, &theme, input, label, value, false, typing);
    if !busy {
        app.hits
            .add(input, HitId::InputLabel(InputTarget::NewField(0)));
        app.hits
            .add(value_rect, HitId::Input(InputTarget::NewField(0)));
    }
    // On no rows too: they are back where they were with the next one.
    if show_search {
        let rows = Rect::new(inner.x, inner.y + input_y + 1, inner.width, shown_list_rows)
            .intersection(inner);
        user_search_rows(frame, app, &theme, rows, form);
    }
    if kept {
        let at = row(inner, past_y);
        field(
            frame,
            &theme,
            at,
            "Message",
            &mut form.message,
            false,
            false,
        );
    }
    if offered {
        let rect = row(inner, past_y);
        share_switch(frame, &theme, rect, form, !busy);
        app.hits.add(rect, hit(Click::Flip(NewPopup::SHARE)));
    }
    for (i, line) in note_lines.into_iter().take(usize::from(note_h)).enumerate() {
        let rect = row(inner, past_y + switch_row + i as u16);
        frame.render_widget(
            Line::from(Span::styled(
                format!("{:note_indent$}{line}", ""),
                theme.style(Role::Muted),
            )),
            rect,
        );
        if offered {
            app.hits.add(rect, hit(Click::Flip(NewPopup::SHARE)));
        }
    }
    let buttons = row(inner, btn_row);
    if !busy && buttons.width > 0 {
        let w = (width(action) as u16).min(buttons.width);
        let rect = Rect::new(buttons.x, buttons.y, w, 1);
        button(frame, &theme, rect, action, true);
        app.hits.add(rect, hit(Click::Submit));
    }
    message(frame, &theme, form, inner, msg_row);
    let said = message_text(form).map_or_else(Vec::new, |(text, _)| wrap(&text, inner_w));
    let rows = usize::from(inner.height.saturating_sub(msg_row)).min(said.len());
    form.message_drawn(&said[..rows]);
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// `[x] Share past messages`: whether the person invited is sent the keys to them.
fn share_switch(frame: &mut Frame, theme: &Theme, rect: Rect, form: &NewPopup, live: bool) {
    if rect.width == 0 {
        return;
    }
    let (mark, mark_role) = if form.share_past {
        ("[x] ", Role::StatusOk)
    } else {
        ("[ ] ", Role::Muted)
    };
    let label_role = if live && form.focus == NewPopup::SHARE {
        Role::TitleFocused
    } else {
        Role::Text
    };
    crate::ui::draw_line(
        frame.buffer_mut(),
        rect,
        &Line::from(vec![
            Span::styled(mark, theme.style(mark_role)),
            Span::styled("Share past messages", theme.style(label_role)),
        ]),
    );
}

fn browse(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    let Some(rect) = centered(area, 76, 24) else {
        return;
    };
    let inner = popup(frame, app, area, rect, form.stage.title(), footer(form));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();

    let search_rect = row(inner, NewPopup::DIR_SEARCH as u16);
    app.hits
        .add(search_rect, hit(Click::Slot(NewPopup::DIR_SEARCH)));
    let (search_cursor, search_val) = field(
        frame,
        &theme,
        search_rect,
        "Search",
        &mut form.dir_query,
        false,
        !busy && form.focus == NewPopup::DIR_SEARCH,
    );
    if !busy {
        app.hits.add(
            search_rect,
            HitId::InputLabel(InputTarget::NewField(NewPopup::DIR_SEARCH)),
        );
        app.hits.add(
            search_val,
            HitId::Input(InputTarget::NewField(NewPopup::DIR_SEARCH)),
        );
    }

    let server_rect = row(inner, NewPopup::DIR_SERVER as u16);
    app.hits
        .add(server_rect, hit(Click::Slot(NewPopup::DIR_SERVER)));
    let (server_cursor, server_val) = field(
        frame,
        &theme,
        server_rect,
        "Server",
        &mut form.dir_server,
        false,
        !busy && form.focus == NewPopup::DIR_SERVER,
    );
    if !busy {
        app.hits.add(
            server_rect,
            HitId::InputLabel(InputTarget::NewField(NewPopup::DIR_SERVER)),
        );
        app.hits.add(
            server_val,
            HitId::Input(InputTarget::NewField(NewPopup::DIR_SERVER)),
        );
    }
    if form.dir_server.as_str().is_empty()
        && (busy || form.focus != NewPopup::DIR_SERVER)
        && let Some(hs) = &form.dir_default_server
        && server_val.width > 0
    {
        let hint = truncate(
            &format!("this server ({})", sanitize_line(hs)),
            server_val.width as usize,
        );
        frame.render_widget(
            Line::from(Span::styled(hint, theme.style(Role::Muted))),
            server_val,
        );
    }

    let status_rect = row(inner, 2);
    let address = form.dir_address();
    let own_server = form.dir_server.as_str().trim().is_empty();
    let no_words = form.dir_query.as_str().trim().is_empty();
    // The server whose list is shown when ours had nothing (matrix.org).
    let fallback = form.dir_fallback.as_deref().map(sanitize_line);
    let (status, status_role) =
        if let Some(err) = form.dir_error.as_deref().filter(|_| address.is_some()) {
            (sanitize_line(err), Role::Error)
        } else if let Some(address) = &address {
            let status = match address {
                BrowseTarget::Room { .. } => "A room's address: Enter shows the room.",
                BrowseTarget::Person(_) => "A person's address: Enter shows their profile.",
            };
            (status.to_owned(), Role::Text)
        } else if let (true, Some(fallback)) = (form.dir_searching, &fallback) {
            (
                format!("Nothing on this server; searching {fallback}…"),
                Role::Muted,
            )
        } else if form.dir_searching {
            ("Searching public rooms…".to_owned(), Role::Muted)
        } else if let Some(err) = &form.dir_error {
            (sanitize_line(err), Role::Error)
        } else if let (true, Some(fallback)) = (form.dir_results.is_empty(), &fallback) {
            let matching = if no_words { "" } else { "matching " };
            (
                format!("No {matching}public rooms here or on {fallback}."),
                Role::Muted,
            )
        } else if form.dir_results.is_empty() && no_words {
            let which = if own_server { "This" } else { "That" };
            (
                format!("{which} server lists no public rooms."),
                Role::Muted,
            )
        } else if form.dir_results.is_empty() {
            ("No matching public rooms found.".to_owned(), Role::Muted)
        } else {
            let plus = if form.dir_has_more { "+" } else { "" };
            let more = if form.dir_loading_more {
                " · loading more…"
            } else {
                ""
            };
            let found = format!("{}{plus} public rooms", form.dir_results.len());
            let found = match &fallback {
                Some(fallback) => format!("{found} on {fallback} (none on this server)"),
                None => found,
            };
            let status = format!("{found}{more}");
            // What else Search takes, while there is room for it on the line.
            let tip = " · Search also takes an address or a link";
            let status = if no_words && width(&status) + width(tip) <= status_rect.width as usize {
                format!("{status}{tip}")
            } else {
                status
            };
            (status, Role::Muted)
        };
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&status, status_rect.width as usize),
            theme.style(status_role),
        )),
        status_rect,
    );

    let list_top = 3u16;
    if let Some(address) = &address {
        // Only the room (or person) named; the list is not drawn under it.
        let (target, hint) = match address {
            BrowseTarget::Room { target, .. } => (target, "Enter or a click shows this room"),
            BrowseTarget::Person(user_id) => (user_id, "Enter or a click shows their profile"),
        };
        address_row(frame, app, inner, list_top, target, hint, busy);
        if let Some(cursor) = search_cursor.or(server_cursor) {
            frame.set_cursor_position(cursor);
        }
        return;
    }
    if form.dir_results.is_empty()
        && !form.dir_searching
        && form.dir_error.is_none()
        && inner.height > list_top + 1
    {
        // Where else to look: the user may not know that each server has its own list.
        let elsewhere = match (own_server, &fallback) {
            (true, None) => {
                "Each server lists its own public rooms. To look at another one, type its \
                 name under Server (Tab), for example matrix.org. "
            }
            (true, Some(_)) => {
                "Each server lists its own public rooms. To look at another one, type its \
                 name under Server (Tab). "
            }
            (false, _) => "",
        };
        let text = format!(
            "{elsewhere}To open a room that is not listed, paste its address, like \
             #room:server, or a matrix.to link into Search."
        );
        let area = Rect::new(
            inner.x + 2,
            inner.y + list_top + 1,
            inner.width.saturating_sub(4),
            inner.height - list_top - 1,
        );
        frame.render_widget(
            Paragraph::new(text)
                .style(theme.style(Role::Muted))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
    let avail = inner.height.saturating_sub(list_top) as usize;
    let per_page = (avail / 2).max(1);
    let len = form.dir_results.len();
    form.dir_place.show(per_page, 2, len);

    for (offset, idx) in (form.dir_place.scroll..len).take(per_page).enumerate() {
        let top = list_top + offset as u16 * 2;
        if top >= inner.height {
            break;
        }
        let r1 = row(inner, top);
        let r2 = row(inner, top + 1);
        let entry = &form.dir_results[idx];
        let selected = idx == form.dir_place.selected;
        let marker = if selected { "› " } else { "  " };
        let clean_name = entry.name.as_deref().map(sanitize_line);
        let clean_alias = entry.alias.as_deref().map(sanitize_line);
        let clean_id = sanitize_line(&entry.room_id);
        let title_str = clean_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(clean_alias.as_deref())
            .unwrap_or(&clean_id);

        let mut badges: Vec<(&str, Role)> = Vec::new();
        if entry.joined {
            badges.push((" [joined]", Role::StatusOk));
        } else if entry.knock {
            badges.push((" [ask to join]", Role::Muted));
        }
        if entry.world_readable {
            badges.push((" [world readable]", Role::Muted));
        }
        let members_str = format!(" {}m", entry.joined_members);
        let reserved =
            width(&members_str) + badges.iter().map(|(b, _)| width(b)).sum::<usize>() + 6; // marker(2) + tile(2) + space(1) + safety(1)

        let title_budget = (r1.width as usize).saturating_sub(reserved).max(4);
        let title_shown = truncate(title_str, title_budget);
        let mut used = width(marker) + 3 + width(&title_shown);
        let alias_extra = clean_alias
            .as_deref()
            .filter(|a| *a != title_str && !a.is_empty());

        let name_style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        let mut spans = vec![
            Span::styled(marker, theme.style(Role::TitleFocused)),
            avatar_tile(&theme, &entry.room_id, title_str),
            Span::raw(" "),
            Span::styled(title_shown, name_style),
        ];
        if let Some(alias) = alias_extra {
            let room_for_alias =
                (r1.width as usize).saturating_sub(used + reserved.saturating_sub(6) + 2);
            if room_for_alias >= 6 {
                let a = truncate(alias, room_for_alias);
                used += 1 + width(&a);
                spans.push(Span::raw(" "));
                spans.push(Span::styled(a, theme.style(Role::Muted)));
            }
        }
        for (badge, role) in badges {
            if used + width(badge) + width(&members_str) <= r1.width as usize {
                used += width(badge);
                spans.push(Span::styled(badge, theme.style(role)));
            }
        }
        let gap = (r1.width as usize).saturating_sub(used + width(&members_str));
        if gap > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
        }
        spans.push(Span::styled(members_str, theme.style(Role::Muted)));
        crate::ui::draw_line(frame.buffer_mut(), r1, &Line::from(spans));

        if r2.height > 0 {
            let clean_topic = entry
                .topic
                .as_deref()
                .map(sanitize_line)
                .filter(|t| !t.is_empty());
            let sub = if let Some(topic) = clean_topic {
                topic
            } else if alias_extra.is_none() && clean_name.as_deref().is_some_and(|n| !n.is_empty())
            {
                clean_id.clone()
            } else {
                String::new()
            };
            if !sub.is_empty() {
                let text = format!(
                    "     {}",
                    truncate(&sub, r2.width.saturating_sub(5) as usize)
                );
                frame.render_widget(Line::from(Span::styled(text, theme.style(Role::Muted))), r2);
            }
        }
        if !busy {
            app.hits.add(r1, hit(Click::BrowseRow(idx)));
            if r2.height > 0 {
                app.hits.add(r2, hit(Click::BrowseRow(idx)));
            }
        }
    }

    if let Some(cursor) = search_cursor.or(server_cursor) {
        frame.set_cursor_position(cursor);
    }
}

/// Browse's one row when its search field holds an address: the room or person, to be
/// shown with Enter or a click. On a short screen the second line (the `hint`) goes first.
fn address_row(
    frame: &mut Frame,
    app: &mut App,
    inner: Rect,
    top: u16,
    target: &str,
    hint: &str,
    busy: bool,
) {
    if top >= inner.height {
        return;
    }
    let theme = &app.theme;
    let (r1, r2) = (row(inner, top), row(inner, top + 1));
    let shown = sanitize_line(target);
    let title = truncate(&shown, (r1.width as usize).saturating_sub(6).max(4));
    let line = Line::from(vec![
        Span::styled("› ", theme.style(Role::TitleFocused)),
        avatar_tile(theme, target, &shown),
        Span::raw(" "),
        Span::styled(title, theme.style(Role::TitleFocused)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), r1, &line);
    if !busy {
        app.hits.add(r1, hit(Click::BrowseAddress));
    }
    if top + 1 >= inner.height {
        return;
    }
    let hint = truncate(hint, (r2.width as usize).saturating_sub(5));
    frame.render_widget(
        Line::from(Span::styled(
            format!("     {hint}"),
            app.theme.style(Role::Muted),
        )),
        r2,
    );
    if !busy {
        app.hits.add(r2, hit(Click::BrowseAddress));
    }
}

/// Said of a room that the server shows nothing of, in `room` columns: that it can be joined all
/// the same. (The window never has more than 62 for it.)
fn no_preview_words(room: usize) -> &'static str {
    let (whole, short) = (
        "Preview unavailable; you can still try to join or ask to join.",
        "No preview; try joining anyway",
    );
    if width(whole) <= room { whole } else { short }
}

fn preview(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    // As `centered` and `popup` leave it.
    let inner_w = 66
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(1) as usize;
    let has_reason = form.preview_has_reason();
    let msg_text = form
        .busy
        .map(str::to_owned)
        .or_else(|| form.error.as_deref().map(crate::text::sanitize));
    let msg_lines = msg_text
        .as_deref()
        .map_or(0u16, |t| wrap(t, inner_w).len().clamp(1, 3) as u16);
    let body_rows: u16 = if form.preview_loading {
        4
    } else if let Some(p) = &form.preview {
        let topic_rows = p
            .topic
            .as_deref()
            .map(sanitize_line)
            .filter(|t| !t.is_empty())
            .map_or(0u16, |t| wrap(&t, inner_w).len().min(3) as u16 + 1);
        2 + topic_rows + 6
    } else {
        4
    };
    let tail_rows = if msg_lines > 0 { 1 + msg_lines } else { 0 };
    let labels: Vec<&str> = form
        .preview_buttons()
        .iter()
        .map(|btn| btn.label())
        .collect();
    let placed = crate::ui::pills::button_rows(&labels, inner_w);
    let button_rows = placed.last().map_or(0, |(row, _)| row + 1);
    let desired_h = (body_rows + u16::from(has_reason) * 2 + button_rows + tail_rows + 2).max(7);
    let Some(rect) = centered(area, 66, desired_h) else {
        return;
    };
    let inner = popup(frame, app, area, rect, form.stage.title(), footer(form));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();
    let mut y = 0u16;
    // The reason and the buttons always show, right below one another in a low window: what
    // is said of the room gives way to them.
    let content = inner
        .height
        .saturating_sub(button_rows + u16::from(has_reason));
    let below_head = if content > 2 { 2 } else { 1 };

    if form.preview_loading {
        let target = truncate(&sanitize_line(&form.preview_target), inner.width as usize);
        frame.render_widget(
            Line::from(Span::styled(target, theme.style(Role::TitleFocused))),
            row(inner, y),
        );
        y = below_head;
        if y < content {
            frame.render_widget(
                Line::from(Span::styled(
                    "Loading room preview…",
                    theme.style(Role::Muted),
                )),
                row(inner, y),
            );
        }
        y += 2;
    } else if let Some(p) = &form.preview {
        let clean_name = p.name.as_deref().map(sanitize_line);
        let clean_alias = p.canonical_alias.as_deref().map(sanitize_line);
        let clean_id = sanitize_line(&p.room_id);
        let title_str = clean_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(clean_alias.as_deref())
            .unwrap_or(&clean_id);
        let membership_badge = match p.membership {
            PreviewMembership::Joined => Some((" · already joined", Role::StatusOk)),
            PreviewMembership::Invited => Some((" · invited", Role::TitleFocused)),
            PreviewMembership::Knocked => Some((" · request pending", Role::Muted)),
            PreviewMembership::Banned => Some((" · banned", Role::Error)),
            PreviewMembership::None => None,
        };
        let badge_w = membership_badge.map_or(0, |(b, _)| width(b));
        let mut head = vec![
            avatar_tile(&theme, &p.room_id, title_str),
            Span::raw(" "),
            Span::styled(
                truncate(
                    title_str,
                    (inner.width as usize).saturating_sub(3 + badge_w),
                ),
                theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some((badge, role)) = membership_badge {
            head.push(Span::styled(badge, theme.style(role)));
        }
        crate::ui::draw_line(frame.buffer_mut(), row(inner, y), &Line::from(head));
        y += 2;

        if let Some(topic) = &p.topic {
            let clean_topic = sanitize_line(topic);
            if !clean_topic.is_empty() {
                let non_topic = 10 + usize::from(has_reason) * 2;
                let max_topic = (inner.height as usize).saturating_sub(non_topic).min(3);
                let lines = wrap(&clean_topic, inner.width.max(1) as usize);
                for line in lines.into_iter().take(max_topic) {
                    if y + 5 < inner.height {
                        frame.render_widget(
                            Line::from(Span::styled(line, theme.style(Role::Muted))),
                            row(inner, y),
                        );
                        y += 1;
                    }
                }
                y += 1;
            }
        }

        let join_rule_str = p.join_rule.label();
        let (enc_str, enc_role) = match p.encrypted {
            Some(true) => ("on", Role::StatusOk),
            Some(false) => ("off · not encrypted", Role::Text),
            None => ("unknown", Role::Muted),
        };
        let history_str = if p.world_readable {
            "world readable (anyone can read)"
        } else {
            "members only"
        };
        let address = clean_alias
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| clean_id.clone());
        let facts: [(&str, String, Role); 5] = [
            ("Address", address, Role::Text),
            ("Members", p.joined_members.to_string(), Role::Text),
            ("Join rule", join_rule_str.to_owned(), Role::Text),
            ("Encryption", enc_str.to_owned(), enc_role),
            ("History", history_str.to_owned(), Role::Text),
        ];
        const LABEL_W: usize = 13;
        for (label, value, role) in facts {
            if y + u16::from(has_reason) * 2 + 1 + button_rows >= inner.height {
                break;
            }
            let r = row(inner, y);
            let shown = truncate(&value, (r.width as usize).saturating_sub(LABEL_W));
            crate::ui::draw_line(
                frame.buffer_mut(),
                r,
                &Line::from(vec![
                    Span::styled(format!("{label:<LABEL_W$}"), theme.style(Role::Muted)),
                    Span::styled(shown, theme.style(role)),
                ]),
            );
            y += 1;
        }
        y += 1;
    } else {
        let target = truncate(&sanitize_line(&form.preview_target), inner.width as usize);
        frame.render_widget(
            Line::from(Span::styled(target, theme.style(Role::TitleFocused))),
            row(inner, y),
        );
        y = below_head;
        if y < content {
            let room = inner.width as usize;
            frame.render_widget(
                Line::from(Span::styled(
                    truncate(no_preview_words(room), room),
                    theme.style(Role::Muted),
                )),
                row(inner, y),
            );
        }
        y += 2;
    }

    let mut cursor = None;
    let gap = u16::from(has_reason && y + 2 + button_rows <= inner.height);
    y = y.min(content - gap.min(content));
    if form.preview_has_reason() && y < inner.height {
        let reason_rect = row(inner, y);
        app.hits.add(reason_rect, hit(Click::Slot(0)));
        let (c, val_rect) = field(
            frame,
            &theme,
            reason_rect,
            "Reason",
            &mut form.preview_reason,
            false,
            !busy && form.focus == 0,
        );
        if !busy {
            app.hits
                .add(reason_rect, HitId::InputLabel(InputTarget::NewField(0)));
            app.hits
                .add(val_rect, HitId::Input(InputTarget::NewField(0)));
        }
        cursor = c;
        y += 1 + gap;
    }

    if !busy {
        let base = usize::from(form.preview_has_reason());
        // Where not even the buttons have their rows, the one with the focus is in sight.
        let focused = form.focus.checked_sub(base).and_then(|at| placed.get(at));
        let first = focused.map_or(0, |(line, _)| {
            let line = usize::from(*line);
            let rows = usize::from(inner.height.saturating_sub(y));
            crate::scroll::to_show(0, line..line + 1, rows, usize::from(button_rows)) as u16
        });
        for (idx, (label, (line, x))) in labels.into_iter().zip(placed).enumerate() {
            let Some(line) = line.checked_sub(first) else {
                continue;
            };
            let line = row(inner, y + line);
            let start = line.x + x;
            let w = (width(label) as u16).min(line.right().saturating_sub(start));
            let r = Rect::new(start, line.y, w, line.height);
            button(frame, &theme, r, label, form.focus == base + idx);
            app.hits.add(r, hit(Click::PreviewBtn(idx)));
        }
    }
    message(frame, &theme, form, inner, y + button_rows + 1);
    if let Some(c) = cursor {
        frame.set_cursor_position(c);
    }
}

/// The people found, below the field: as many as there is room for, with the highlighted one
/// among them, until the wheel or a swipe goes on through them.
fn user_search_rows(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rows: Rect,
    form: &mut NewPopup,
) {
    let max_rows = usize::from(rows.height);
    let found = form.user_results.len();
    if found == 0 && form.user_searching {
        let r = row(rows, 0);
        if r.width > 0 {
            frame.render_widget(
                Line::from(Span::styled("  Searching…", theme.style(Role::Muted))),
                r,
            );
        }
        return;
    }
    // On a low screen two of the people come before the hint, and it before the others: the
    // marks say that there are these, and nothing else says that the server has more.
    let hint = form.user_more && max_rows > found.min(2);
    let visible = (max_rows - usize::from(hint))
        .min(USER_SEARCH_MAX_ROWS)
        .min(found);
    if hint {
        let line = Line::from(Span::styled(
            format!("  {MORE_PEOPLE}"),
            theme.style(Role::Muted),
        ));
        let at = row(rows, visible as u16);
        crate::ui::draw_line(frame.buffer_mut(), at, &line);
    }
    let another = form.user_in_view != form.user_selected;
    form.user_in_view = form.user_selected;
    scroll::keep_in_sight(
        &mut form.user_scroll,
        &mut form.user_page,
        &mut (another && form.user_selected.is_some()),
        // Nobody is highlighted: a row that is in no list.
        form.user_selected.unwrap_or(usize::MAX),
        visible,
        found,
    );
    let start = form.user_scroll;
    for (offset, (i, person)) in form
        .user_results
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let whole = row(rows, offset as u16);
        if whole.width == 0 {
            continue;
        }
        // At the end of the first and the last row: that there are more. (On a single row both.)
        let above = offset == 0 && start > 0;
        let below = offset + 1 == visible && start + visible < found;
        let marks = match (above, below) {
            (true, true) => "▲▼",
            (true, false) => "▲",
            (false, true) => "▼",
            (false, false) => "",
        };
        let marks_w = width(marks) as u16;
        let r = Rect::new(whole.x, whole.y, whole.width.saturating_sub(marks_w), 1);
        let selected = form.user_selected == Some(i);
        let marker = if selected { "› " } else { "  " };
        let clean_name = person
            .display_name
            .as_deref()
            .map(sanitize_line)
            .filter(|s| !s.is_empty());
        let clean_id = sanitize_line(&person.user_id);
        let tile_text = clean_name.as_deref().unwrap_or(&clean_id);
        let mut used = 2usize;
        let mut spans = vec![Span::styled(marker, theme.style(Role::TitleFocused))];
        if r.width > 5 {
            spans.push(crate::ui::image::avatar_tile(
                theme,
                &person.user_id,
                tile_text,
            ));
            spans.push(Span::raw(" "));
            used += 3;
        }
        let show_info = selected && (r.width as usize) > used + 12;
        // With the blank before it; before the marks alone there is one as well, or they would
        // read as a part of the address.
        let info_w = if show_info {
            7
        } else {
            usize::from(!marks.is_empty())
        };
        let avail = (r.width as usize).saturating_sub(used + info_w);
        let text_style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        match clean_name {
            Some(name) => {
                let id_len = width(&clean_id);
                if avail > id_len + 4 {
                    let name_max = avail - id_len - 2;
                    spans.push(Span::styled(truncate(&name, name_max), text_style));
                    spans.push(Span::raw("  "));
                    spans.push(Span::styled(clean_id, theme.style(Role::Muted)));
                } else {
                    spans.push(Span::styled(truncate(&name, avail), text_style));
                }
            }
            None => {
                spans.push(Span::styled(truncate(&clean_id, avail), text_style));
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), r, &Line::from(spans));
        app.hits.add(whole, HitId::UserSearchRow(i));
        frame.render_widget(
            Line::from(Span::styled(marks, theme.style(Role::Muted))),
            Rect::new(whole.right().saturating_sub(marks_w), whole.y, marks_w, 1),
        );
        if show_info {
            let info_rect = Rect::new(r.right().saturating_sub(6), r.y, 6, 1);
            frame.render_widget(
                Line::from(Span::styled(" info ", theme.style(Role::Pill))),
                info_rect,
            );
            app.hits.add(info_rect, HitId::UserSearchInfo(i));
        }
        if r.width > 5
            && let Some(url) = &person.avatar
        {
            let cells = Rect::new(r.x + 2, r.y, 2, 1);
            let avatar = Avatar::user(cells);
            draw_avatar(frame, &mut app.images, theme, url, avatar, false);
        }
    }
}

/// A labelled switch with the same label column as `field`.
fn switch(
    frame: &mut Frame,
    theme: &Theme,
    rect: Rect,
    label: &str,
    value: Vec<Span<'static>>,
    focused: bool,
) {
    if rect.width == 0 {
        return;
    }
    let label_style = if focused {
        theme.style(Role::TitleFocused)
    } else {
        theme.style(Role::Muted)
    };
    let mut spans = vec![Span::styled(format!("{label:<13}"), label_style)];
    spans.extend(value);
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
}

fn create(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    let Some(rect) = centered(area, 66, 16) else {
        return;
    };
    let inner = popup(frame, app, area, rect, form.stage.title(), footer(form));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();
    let focus = form.focus;
    let focused = |slot: usize| !busy && focus == slot;
    // Every other row when there is room; where there is none for all, the one with the
    // focus is in sight.
    let pitch = if inner.height >= 12 { 2 } else { 1 };
    let first = scroll::to_show(
        0,
        focus..focus + 1,
        inner.height as usize,
        NewPopup::BUTTON + 1,
    );
    let at = |slot: usize| {
        slot.checked_sub(first).map_or(Rect::default(), |line| {
            row(inner, (pitch - 1) + line as u16 * pitch)
        })
    };
    let mut cursor = None;

    for (slot, label, value) in [
        (NewPopup::NAME, "Name", &mut form.name),
        (NewPopup::TOPIC, "Topic", &mut form.topic),
    ] {
        let rect = at(slot);
        app.hits.add(rect, hit(Click::Slot(slot)));
        let (pos, value_rect) = field(frame, &theme, rect, label, value, false, focused(slot));
        cursor = cursor.or(pos);
        if !busy {
            app.hits
                .add(rect, HitId::InputLabel(InputTarget::NewField(slot)));
            app.hits
                .add(value_rect, HitId::Input(InputTarget::NewField(slot)));
        }
    }

    let arrow = theme.style(Role::StatusKey);
    let access = at(NewPopup::ACCESS);
    let text = if form.public {
        "Public · anyone can join by its address"
    } else {
        "Private · by invitation only"
    };
    switch(
        frame,
        &theme,
        access,
        "Access",
        vec![
            Span::styled("◂ ", arrow),
            Span::styled(
                truncate(text, access.width.saturating_sub(17) as usize),
                theme.style(Role::Text),
            ),
            Span::styled(" ▸", arrow),
        ],
        focused(NewPopup::ACCESS),
    );
    app.hits.add(access, hit(Click::Flip(NewPopup::ACCESS)));

    let extra = at(NewPopup::EXTRA);
    if form.public {
        app.hits.add(extra, hit(Click::Slot(NewPopup::EXTRA)));
        if form.alias.starts_with('#') {
            let (pos, value_rect) = field(
                frame,
                &theme,
                extra,
                "Address",
                &mut form.alias,
                false,
                focused(NewPopup::EXTRA),
            );
            cursor = cursor.or(pos);
            if !busy {
                app.hits.add(
                    extra,
                    HitId::InputLabel(InputTarget::NewField(NewPopup::EXTRA)),
                );
                app.hits.add(
                    value_rect,
                    HitId::Input(InputTarget::NewField(NewPopup::EXTRA)),
                );
            }
        } else if extra.width > 0 {
            const LABEL: usize = 13;
            let room = (extra.width as usize).saturating_sub(LABEL + 2);
            let view = form.alias.view(room, false);
            let is_focused = focused(NewPopup::EXTRA);
            let label_style = if is_focused {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Muted)
            };
            let underline = "_".repeat(room.saturating_sub(width(&view.text)));
            crate::ui::draw_line(
                frame.buffer_mut(),
                extra,
                &Line::from(vec![
                    Span::styled(format!("{:<LABEL$}", "Address"), label_style),
                    Span::raw("#"),
                    Span::raw(view.text),
                    Span::styled(underline, theme.style(Role::Border)),
                ]),
            );
            if is_focused {
                let x =
                    extra.x + (LABEL + 1 + view.cursor_col).min(extra.width as usize - 1) as u16;
                cursor = cursor.or(Some(Position::new(x, extra.y)));
            }
            if !busy {
                app.hits.add(
                    Rect::new(extra.x, extra.y, (LABEL as u16 + 1).min(extra.width), 1),
                    HitId::InputLabel(InputTarget::NewField(NewPopup::EXTRA)),
                );
                app.hits.add(
                    Rect::new(
                        extra.x + LABEL as u16 + 1,
                        extra.y,
                        extra.width.saturating_sub(LABEL as u16 + 1),
                        1,
                    ),
                    HitId::Input(InputTarget::NewField(NewPopup::EXTRA)),
                );
            }
        }
    } else if form.stage == Stage::Create {
        let (dot, role) = if form.encrypted {
            ("● on", Role::StatusOk)
        } else {
            (
                "○ off · can be turned on in room settings later",
                Role::Muted,
            )
        };
        switch(
            frame,
            &theme,
            extra,
            "Encryption",
            vec![Span::styled(
                truncate(dot, extra.width.saturating_sub(13) as usize),
                theme.style(role),
            )],
            focused(NewPopup::EXTRA),
        );
        app.hits.add(extra, hit(Click::Flip(NewPopup::EXTRA)));
    }

    let buttons = at(NewPopup::BUTTON);
    if !busy && buttons.width > 0 {
        let label = if form.stage == Stage::CreateSpace {
            " Create space "
        } else {
            " Create room "
        };
        let w = (width(label) as u16).min(buttons.width);
        let rect = Rect::new(buttons.x, buttons.y, w, 1);
        button(frame, &theme, rect, label, form.focus == NewPopup::BUTTON);
        app.hits.add(rect, hit(Click::Submit));
    }
    message(
        frame,
        &theme,
        form,
        inner,
        (pitch - 1) + (NewPopup::BUTTON as u16 + 1) * pitch,
    );
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

#[cfg(test)]
mod tests;
