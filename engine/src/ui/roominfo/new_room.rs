//! The windows for finding and making: a new chat, a new room or space, the rooms of a server,
//! and what a room looks like before joining it.
//!
//! A new room and the look at one are laid out by [`crate::ui::form`]. The others have lists in
//! them, and more to weigh up on a low screen than that does, so each lays itself out.

use super::hit;
use crate::app::App;
use crate::app::question::About;
use crate::manage::{BrowseTarget, Click, NewPopup, Stage};
use crate::matrix::{PreviewMembership, RoomPreview};
use crate::scroll;
use crate::text::{sanitize_line, truncate, width, wrap};
use crate::theme::{Role, Theme};
use crate::ui::field::{Field, form_field};
use crate::ui::form::{Choice, Form, News, Part, draw_form, fit_lines, most_rows};
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::image::{Avatar, avatar_tile, draw_avatar};
use crate::ui::modal::{button, centered, fit, popup, register_popup_escape, row};
use crate::ui::pills::{Pill, rows_of};
use crate::ui::text_popup::room_for_text;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const USER_SEARCH_MAX_ROWS: usize = 5;
/// Under the people found, where the server has more of them. With its indent it fits
/// the window on a phone of 36 columns.
const MORE_PEOPLE: &str = "More people match: type more";
/// The width of `[x] `, under whose label the line about the switch starts.
const SHARE_INDENT: usize = 4;

/// How wide a window for making something is, and that of a room before joining it.
const WIDTH: u16 = 66;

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
fn message_text(app: &App, form: &NewPopup) -> Option<(String, Role)> {
    match (&form.busy, &form.error) {
        (Some(busy), _) => Some(((*busy).to_owned(), Role::Muted)),
        (None, Some(error)) => {
            let error = app.or_unreached(crate::text::sanitize(error));
            Some((error, Role::Error))
        }
        (None, None) => None,
    }
}

/// [`message_text`] under a form, and those of its lines that are shown.
fn message(frame: &mut Frame, app: &App, form: &NewPopup, inner: Rect, top: u16) -> Vec<String> {
    let Some((text, role)) = message_text(app, form) else {
        return Vec::new();
    };
    let top = top.min(inner.height);
    let (rows, room) = (inner.height - top, usize::from(inner.width));
    // Wrapped as it is counted.
    let mut lines: Vec<(String, ())> = wrap(&text, room).into_iter().map(|it| (it, ())).collect();
    if form.says_doubt() {
        // (Why the switch went off has to be there whole: "…" would take letters of it.)
        lines.truncate(rows.into());
    } else {
        lines = fit_lines(lines, rows.into(), room);
    }
    let lines: Vec<String> = lines.into_iter().map(|(line, ())| line).collect();
    frame.render_widget(
        Paragraph::new(
            lines
                .iter()
                .map(|it| Line::from(it.as_str()))
                .collect::<Vec<_>>(),
        )
        .style(app.theme.style(role)),
        Rect::new(inner.x, inner.y + top, inner.width, rows),
    );
    lines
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
        // It says whom the message goes to, and takes nothing itself.
        let person = Field::new("User ID", &mut form.user, InputTarget::NewField(0));
        form_field(frame, &mut app.hits, &theme, at, person.waiting(true));
    }
    if below >= 2
        && let Some((text, role)) = message_text(app, form)
    {
        let line = Line::from(Span::styled(text, theme.style(role)));
        crate::ui::draw_line(frame.buffer_mut(), row(inner, message - 1), &line);
    }
    let target = InputTarget::NewField(NewPopup::MESSAGE);
    let words = Field::new("Message", &mut form.message, target).focused(true);
    form_field(frame, &mut app.hits, &theme, row(inner, message), words);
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
    let msg_lines = message_text(app, form).map_or(0, |(text, _)| {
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
    let person = Field::new(label, value, InputTarget::NewField(0))
        .focused(form.focus == 0)
        .waiting(busy);
    form_field(frame, &mut app.hits, &theme, input, person);
    // On no rows too: they are back where they were with the next one.
    if show_search {
        let rows = Rect::new(inner.x, inner.y + input_y + 1, inner.width, shown_list_rows)
            .intersection(inner);
        user_search_rows(frame, app, &theme, rows, form);
    }
    if kept {
        let at = row(inner, past_y);
        let target = InputTarget::NewField(NewPopup::MESSAGE);
        let message = Field::new("Message", &mut form.message, target).waiting(true);
        form_field(frame, &mut app.hits, &theme, at, message);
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
    let said = message(frame, app, form, inner, msg_row);
    form.message_drawn(&said);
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
    let target = InputTarget::NewField(NewPopup::DIR_SEARCH);
    let search = Field::new("Search", &mut form.dir_query, target)
        .focused(form.focus == NewPopup::DIR_SEARCH)
        .waiting(busy);
    form_field(frame, &mut app.hits, &theme, search_rect, search);

    let server_rect = row(inner, NewPopup::DIR_SERVER as u16);
    app.hits
        .add(server_rect, hit(Click::Slot(NewPopup::DIR_SERVER)));
    let own = form.dir_default_server.as_deref();
    let own = own.map_or_else(String::new, |own| {
        format!("this server ({})", sanitize_line(own))
    });
    let target = InputTarget::NewField(NewPopup::DIR_SERVER);
    let server = Field::new("Server", &mut form.dir_server, target)
        .focused(form.focus == NewPopup::DIR_SERVER)
        .waiting(busy)
        .hint(&own);
    form_field(frame, &mut app.hits, &theme, server_rect, server);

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
    let list_top = 3u16;
    let is_free = status_role == Role::Error && address.is_none() && form.dir_results.is_empty();
    if is_free {
        // What went wrong has all the rows that the list would have.
        let below = status_rect.y - inner.y;
        let place = Rect::new(inner.x, status_rect.y, inner.width, inner.height - below);
        let lines = wrap(&status, usize::from(inner.width)).into_iter();
        let lines = lines.map(|line| (line, ())).collect();
        let lines = fit_lines(lines, place.height.into(), place.width.into());
        for ((line, ()), at) in lines.into_iter().zip(place.rows()) {
            let line = Line::from(Span::styled(line, theme.style(status_role)));
            crate::ui::draw_line(frame.buffer_mut(), at, &line);
        }
    } else {
        let status = truncate(&status, status_rect.width.into());
        let line = Line::from(Span::styled(status, theme.style(status_role)));
        frame.render_widget(line, status_rect);
    }
    if let Some(address) = &address {
        // Only the room (or person) named; the list is not drawn under it.
        let (target, hint) = match address {
            BrowseTarget::Room { target, .. } => (target, "Enter or a click shows this room"),
            BrowseTarget::Person(user_id) => (user_id, "Enter or a click shows their profile"),
        };
        address_row(frame, app, inner, list_top, target, hint, busy);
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
    let room = room_for_text(area, WIDTH);
    let columns = usize::from(room).max(1);
    let theme = app.theme.clone();
    let busy = form.busy.is_some();
    let (title, footer, message) = (form.stage.title(), footer(form), message_text(app, form));
    let one = |text: &str, role: Role| {
        let text = Span::styled(truncate(text, columns), theme.style(role));
        Part::Line(Line::from(text))
    };
    let mut parts = if let Some(found) = form.preview.as_ref().filter(|_| !form.preview_loading) {
        room_found(&theme, found, columns)
    } else {
        // Nobody is there who could let the user in: then it is no advice to try.
        let in_vain = form.preview_unreached
            || !app.is_demo() && (!app.worker_live() || app.connection_lost());
        let words = if form.preview_loading {
            "Loading room preview…"
        } else if in_vain {
            "Preview unavailable."
        } else {
            no_preview_words(columns)
        };
        vec![
            one(&sanitize_line(&form.preview_target), Role::TitleFocused),
            Part::Gap,
            one(words, Role::Muted),
        ]
    };
    parts.push(Part::Gap);
    let has_reason = form.preview_has_reason();
    let labels: Vec<&str> = form.preview_buttons().iter().map(|it| it.label()).collect();
    let (focus, first) = (form.focus, usize::from(has_reason));
    if has_reason {
        let reason = Field::new("Reason", &mut form.preview_reason, InputTarget::NewField(0));
        let reason = reason.focused(focus == 0).waiting(busy);
        parts.extend([Part::Field(reason), Part::Gap]);
    }
    if busy {
        // Their rows stay: nothing moves while the server is asked.
        parts.extend((0..rows_of(&labels, room)).map(|_| Part::Gap));
    } else {
        let pill = |(at, label): (usize, &'static str)| {
            Pill::with_focus(label, hit(Click::PreviewBtn(at)), focus == first + at)
        };
        parts.push(Part::Buttons(
            labels.into_iter().enumerate().map(pill).collect(),
        ));
    }
    if let Some((text, role)) = message {
        let kept = 0;
        parts.extend([Part::Gap, Part::News(News { text, role, kept })]);
    }
    let window = Form {
        width: WIDTH,
        title,
        footer,
        parts,
    };
    draw_form(frame, app, area, window);
}

/// What a server tells of a room: its name, what it is about, and what one has to know before
/// joining it.
fn room_found(theme: &Theme, found: &RoomPreview, room: usize) -> Vec<Part<'static>> {
    const LABEL: usize = 13;
    /// The columns of the room's tile, with the one after it.
    const TILE: usize = 3;
    let clean = |text: &Option<String>| {
        let text = text.as_deref().map(sanitize_line);
        text.filter(|text| !text.is_empty())
    };
    let id = sanitize_line(&found.room_id);
    let address = clean(&found.canonical_alias).unwrap_or_else(|| id.clone());
    let name = clean(&found.name).unwrap_or_else(|| address.clone());
    let (badge, badge_role) = match found.membership {
        PreviewMembership::Joined => (" · already joined", Role::StatusOk),
        PreviewMembership::Invited => (" · invited", Role::TitleFocused),
        PreviewMembership::Knocked => (" · request pending", Role::Muted),
        PreviewMembership::Banned => (" · banned", Role::Error),
        PreviewMembership::None => ("", Role::Text),
    };
    let bold = theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD);
    let shown = truncate(&name, room.saturating_sub(TILE + width(badge)));
    let head = Line::from(vec![
        avatar_tile(theme, &found.room_id, &name),
        Span::raw(" "),
        Span::styled(shown, bold),
        Span::styled(badge, theme.style(badge_role)),
    ]);
    let mut parts = vec![Part::Line(head), Part::Gap];
    if let Some(topic) = clean(&found.topic) {
        let lines = wrap(&topic, room).into_iter().take(3);
        let topic = lines.map(|line| (line, theme.style(Role::Muted))).collect();
        parts.extend([Part::Words(topic), Part::Gap]);
    }
    let encryption = match found.encrypted {
        Some(true) => ("on", Role::StatusOk),
        Some(false) => ("off · not encrypted", Role::Text),
        None => ("unknown", Role::Muted),
    };
    let history = match found.world_readable {
        true => "world readable (anyone can read)",
        false => "members only",
    };
    let members = found.joined_members.to_string();
    let facts = [
        ("Address", (address.as_str(), Role::Text)),
        ("Members", (members.as_str(), Role::Text)),
        ("Join rule", (found.join_rule.label(), Role::Text)),
        ("Encryption", encryption),
        ("History", (history, Role::Text)),
    ];
    parts.extend(facts.map(|(label, (value, role))| {
        let value = truncate(value, room.saturating_sub(LABEL));
        Part::Line(Line::from(vec![
            Span::styled(format!("{label:<LABEL$}"), theme.style(Role::Muted)),
            Span::styled(value, theme.style(role)),
        ]))
    }));
    parts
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

/// A new room or space. Its controls stand on every other row where the screen has room for that,
/// else below each other. The rows left below them are kept for what comes of it: nothing moves
/// when that comes, unless it needs more than there are.
fn create(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    const CONTROLS: u16 = NewPopup::BUTTON as u16 + 1;
    /// With the blank rows above, between and below them.
    const APART: u16 = 2 * CONTROLS + 1;
    let rows = most_rows(area).min(APART + 3);
    let apart = rows > APART;
    let kept = rows.saturating_sub(if apart { APART } else { CONTROLS });

    let columns = usize::from(room_for_text(area, WIDTH));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();
    let focus = form.focus;
    let space = form.stage == Stage::CreateSpace;
    let (title, footer) = (form.stage.title(), footer(form));
    let (text, role) = message_text(app, form).unwrap_or((String::new(), Role::Muted));
    let field = |label, value, slot: usize| {
        let field = Field::new(label, value, InputTarget::NewField(slot));
        field.focused(focus == slot).waiting(busy)
    };
    let choice = |label, value, slot: usize| {
        Part::Choice(Choice {
            label,
            value,
            focused: !busy && focus == slot,
            hit: (!busy).then(|| hit(Click::Flip(slot))),
        })
    };

    let access = if form.public {
        "Public · anyone can join by its address"
    } else {
        "Private · by invitation only"
    };
    let arrow = theme.style(Role::StatusKey);
    let access = vec![
        Span::styled("◂ ", arrow),
        Span::styled(
            truncate(access, columns.saturating_sub(17)),
            theme.style(Role::Text),
        ),
        Span::styled(" ▸", arrow),
    ];
    let extra = if form.public {
        let mark = if form.alias.starts_with('#') { "" } else { "#" };
        Part::Field(field("Address", &mut form.alias, NewPopup::EXTRA).mark(mark))
    } else if space {
        // (A public one has its address there.)
        Part::Gap
    } else {
        let (text, role) = if form.encrypted {
            ("● on", Role::StatusOk)
        } else {
            (
                "○ off · can be turned on in room settings later",
                Role::Muted,
            )
        };
        let text = truncate(text, columns.saturating_sub(13));
        let value = vec![Span::styled(text, theme.style(role))];
        choice("Encryption", value, NewPopup::EXTRA)
    };
    let button = if busy {
        Part::Gap
    } else {
        let label = if space {
            " Create space "
        } else {
            " Create room "
        };
        let focused = focus == NewPopup::BUTTON;
        Part::Buttons(vec![Pill::with_focus(label, hit(Click::Submit), focused)])
    };
    let controls = [
        Part::Field(field("Name", &mut form.name, NewPopup::NAME)),
        Part::Field(field("Topic", &mut form.topic, NewPopup::TOPIC)),
        choice("Access", access, NewPopup::ACCESS),
        extra,
        button,
    ];
    let mut parts = Vec::new();
    for control in controls {
        parts.extend(apart.then_some(Part::Gap));
        parts.push(control);
    }
    parts.extend(apart.then_some(Part::Gap));
    parts.push(Part::News(News {
        text,
        role,
        kept: kept.into(),
    }));
    let window = Form {
        width: WIDTH,
        title,
        footer,
        parts,
    };
    draw_form(frame, app, area, window);
}

#[cfg(test)]
mod tests;
