//! Poll creation/editing form and voting chooser popups.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::hit::{HitId, InputTarget};
use super::modal::{FIELD_LABEL, button, centered, field, popup, row};
use crate::app::App;
use crate::modal::{
    MAX_POLL_ANSWERS, MIN_POLL_ANSWERS, PollFormPopup, PollFormSlot, PollVotePopup,
};
use crate::text::{truncate, width, wrap};
use crate::theme::Role;

/// Draws the create/edit poll modal (`PollFormPopup`).
pub(super) fn draw_form(frame: &mut Frame, app: &mut App, area: Rect, form: &mut PollFormPopup) {
    let slots = form.slots();
    // Question + Answers + AddAnswer? + Kind + MaxSelections form the scrollable body;
    // Submit/Cancel buttons and the error/hint line stay pinned below.
    let body_slots_len = slots.len().saturating_sub(2);
    let w = area.width.saturating_sub(4).clamp(32, 66);
    let desired_h = (body_slots_len as u16 + 5).max(11);
    let h = desired_h.min(area.height.saturating_sub(2)).max(9);
    let Some(rect) = centered(area, w, h) else {
        return;
    };
    let title = if form.editing.is_some() {
        " Edit poll "
    } else {
        " Start a poll "
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        title,
        "Tab move · Enter activate/submit · Esc cancel",
    );
    if inner.width < 16 || inner.height < 3 {
        return;
    }

    let compact = inner.height < 5;
    let compact_error = compact && form.error.is_some();
    let body_top = u16::from(compact_error);
    let body_h = if compact {
        inner.height.saturating_sub(1 + body_top) as usize
    } else {
        inner.height.saturating_sub(3) as usize
    };
    let focused_body = form.focus.min(body_slots_len);
    if focused_body < body_slots_len {
        if focused_body < form.scroll {
            form.scroll = focused_body;
        } else if body_h > 0 && focused_body >= form.scroll + body_h {
            form.scroll = focused_body + 1 - body_h;
        }
    }
    let max_scroll = body_slots_len.saturating_sub(body_h);
    form.scroll = form.scroll.min(max_scroll);

    let theme = &app.theme;
    if compact_error && let Some(err) = &form.error {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(err, inner.width as usize),
                theme.style(Role::Error),
            )),
            row(inner, 0),
        );
    }
    let mut cursor: Option<Position> = None;
    let can_remove = form.answers.len() > MIN_POLL_ANSWERS;

    for row_idx in 0..body_h {
        let slot_idx = form.scroll + row_idx;
        let Some(&slot) = slots.get(slot_idx) else {
            break;
        };
        if matches!(slot, PollFormSlot::Submit | PollFormSlot::Cancel) {
            break;
        }
        let r = row(inner, body_top + row_idx as u16);
        let focused = form.focus == slot_idx;

        match slot {
            PollFormSlot::Question => {
                app.hits.add(r, HitId::PollFormSlot(slot_idx));
                let (pos, input_rect) = field(
                    frame,
                    theme,
                    r,
                    "Question",
                    &mut form.question,
                    false,
                    focused,
                );
                app.hits
                    .add(r, HitId::InputLabel(InputTarget::PollQuestion));
                app.hits
                    .add(input_rect, HitId::Input(InputTarget::PollQuestion));
                if pos.is_some() {
                    cursor = pos;
                }
            }
            PollFormSlot::Answer(i) => {
                let label = format!("Answer {}", i + 1);
                let field_w = if can_remove {
                    r.width.saturating_sub(4)
                } else {
                    r.width
                };
                let field_rect = Rect::new(r.x, r.y, field_w, 1);
                app.hits.add(field_rect, HitId::PollFormSlot(slot_idx));
                if let Some(edit) = form.answers.get_mut(i) {
                    let (pos, input_rect) =
                        field(frame, theme, field_rect, &label, edit, false, focused);
                    app.hits
                        .add(field_rect, HitId::InputLabel(InputTarget::PollAnswer(i)));
                    app.hits
                        .add(input_rect, HitId::Input(InputTarget::PollAnswer(i)));
                    if pos.is_some() {
                        cursor = pos;
                    }
                }
                if can_remove && r.width > field_w + 3 {
                    let rm_rect = Rect::new(r.x + field_w + 1, r.y, 3, 1);
                    frame.render_widget(
                        Line::from(Span::styled(" × ", theme.style(Role::Muted))),
                        rm_rect,
                    );
                    app.hits.add(rm_rect, HitId::PollFormRemove(i));
                }
            }
            PollFormSlot::AddAnswer => {
                app.hits.add(r, HitId::PollFormSlot(slot_idx));
                let label = format!("+ Add answer ({}/{})", form.answers.len(), MAX_POLL_ANSWERS);
                let style = if focused {
                    theme.style(Role::Pill)
                } else {
                    theme.style(Role::StatusKey)
                };
                crate::ui::draw_line(
                    frame.buffer_mut(),
                    r,
                    &Line::from(vec![
                        Span::raw(" ".repeat(FIELD_LABEL.min(r.width as usize))),
                        Span::styled(
                            truncate(&label, r.width.saturating_sub(FIELD_LABEL as u16) as usize),
                            style,
                        ),
                    ]),
                );
            }
            PollFormSlot::Kind => {
                app.hits.add(r, HitId::PollFormSlot(slot_idx));
                let label_style = if focused {
                    theme.style(Role::TitleFocused)
                } else {
                    theme.style(Role::Muted)
                };
                let avail = r.width.saturating_sub(FIELD_LABEL as u16) as usize;
                let choices: &[&str] = if form.disclosed {
                    &["Disclosed (live counts)", "Disclosed (live)", "Disclosed"]
                } else {
                    &[
                        "Undisclosed (hidden until ended)",
                        "Undisclosed (hidden)",
                        "Undisclosed",
                    ]
                };
                let value = choices
                    .iter()
                    .copied()
                    .find(|candidate| width(candidate) <= avail)
                    .unwrap_or(choices[choices.len() - 1]);
                let val_style = if focused {
                    theme.style(Role::Pill)
                } else {
                    theme.style(Role::Text)
                };
                crate::ui::draw_line(
                    frame.buffer_mut(),
                    r,
                    &Line::from(vec![
                        Span::styled(format!("{:<FIELD_LABEL$}", "Kind"), label_style),
                        Span::styled(truncate(value, avail), val_style),
                    ]),
                );
            }
            PollFormSlot::MaxSelections => {
                app.hits.add(r, HitId::PollFormSlot(slot_idx));
                let label_style = if focused {
                    theme.style(Role::TitleFocused)
                } else {
                    theme.style(Role::Muted)
                };
                let n = form.max_selections;
                let choices = if n <= 1 {
                    vec![
                        "1 (single choice)".to_owned(),
                        "1 (single)".to_owned(),
                        "1 choice".to_owned(),
                        "1".to_owned(),
                    ]
                } else {
                    vec![
                        format!("{n} (up to {n} choices)"),
                        format!("{n} (up to {n})"),
                        format!("up to {n}"),
                        format!("{n} max"),
                        format!("{n}"),
                    ]
                };
                let mut x = r.x;
                frame.render_widget(
                    Line::from(Span::styled(
                        format!("{:<FIELD_LABEL$}", "Choices"),
                        label_style,
                    )),
                    Rect::new(x, r.y, (FIELD_LABEL as u16).min(r.width), 1),
                );
                x = x.saturating_add(FIELD_LABEL as u16);
                let rem = r.right().saturating_sub(x);
                if rem >= 9 {
                    let minus_rect = Rect::new(x, r.y, 3, 1);
                    frame.render_widget(
                        Line::from(Span::styled(" - ", theme.style(Role::Muted))),
                        minus_rect,
                    );
                    app.hits.add(minus_rect, HitId::PollFormMaxStep(-1));
                    x += 3;

                    // Reserve 3 cols for ` - `, 3 for ` + `, and 2 for spaces around the label.
                    let desc_w = rem.saturating_sub(8) as usize;
                    let desc = choices
                        .iter()
                        .find(|candidate| width(candidate) <= desc_w)
                        .or_else(|| choices.last())
                        .map_or("", String::as_str);
                    let text = truncate(desc, desc_w);
                    let text_w = width(&text) as u16;
                    let val_style = if focused {
                        theme.style(Role::Pill)
                    } else {
                        theme.style(Role::Text)
                    };
                    frame.render_widget(
                        Line::from(Span::styled(format!(" {text} "), val_style)),
                        Rect::new(x, r.y, (text_w + 2).min(rem.saturating_sub(6)), 1),
                    );
                    let plus_x = (x + text_w + 2).min(r.right().saturating_sub(3));
                    if plus_x + 3 <= r.right() {
                        let plus_rect = Rect::new(plus_x, r.y, 3, 1);
                        frame.render_widget(
                            Line::from(Span::styled(" + ", theme.style(Role::Muted))),
                            plus_rect,
                        );
                        app.hits.add(plus_rect, HitId::PollFormMaxStep(1));
                    }
                }
            }
            PollFormSlot::Submit | PollFormSlot::Cancel => {}
        }
    }

    // Bottom pinned actions & error/hint line.
    let btn_y = if compact {
        inner.height - 1
    } else {
        inner.height - 2
    };
    let submit_slot = slots.len().saturating_sub(2);
    let cancel_slot = slots.len().saturating_sub(1);
    let submit_label = if form.editing.is_some() {
        "Save poll"
    } else {
        "Create poll"
    };
    let cancel_label = "Cancel";
    let submit_w = (submit_label.len() + 2) as u16;
    let cancel_w = (cancel_label.len() + 2) as u16;
    let submit_rect = Rect::new(inner.x, inner.y + btn_y, submit_w.min(inner.width), 1);
    let submit_focused = form.focus == submit_slot;
    button(frame, theme, submit_rect, submit_label, submit_focused);
    app.hits.add(submit_rect, HitId::PollFormSlot(submit_slot));

    let cancel_x = submit_rect.right().saturating_add(2);
    if cancel_x < inner.right() {
        let cancel_rect = Rect::new(
            cancel_x,
            inner.y + btn_y,
            cancel_w.min(inner.right() - cancel_x),
            1,
        );
        let cancel_focused = form.focus == cancel_slot;
        button(frame, theme, cancel_rect, cancel_label, cancel_focused);
        app.hits.add(cancel_rect, HitId::PollFormSlot(cancel_slot));
    }

    if !compact {
        let note_rect = row(inner, inner.height - 1);
        let (msg, role) = match &form.error {
            Some(err) => (err.as_str(), Role::Error),
            None => (
                "2–20 answers · undisclosed hides counts until ended",
                Role::Muted,
            ),
        };
        frame.render_widget(
            Line::from(Span::styled(
                truncate(msg, note_rect.width as usize),
                theme.style(role),
            )),
            note_rect,
        );
    }

    if let Some(pos) = cursor {
        frame.set_cursor_position(pos);
    }
}

/// Draws the keyboard/pointer voting chooser (`PollVotePopup`).
pub(super) fn draw_vote(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    popup_state: &mut PollVotePopup,
) {
    let w = area.width.saturating_sub(4).clamp(32, 64);
    // A window below 34 columns has no room for all of that.
    let est_inner_w = w
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(12) as usize;
    let q_lines = wrap(&popup_state.question, est_inner_w).len().clamp(1, 2);
    let mark_w = if popup_state.is_multi() { 4 } else { 2 };
    let est_answer_rows: usize = popup_state
        .answers
        .iter()
        .map(|ans| {
            let parts =
                crate::text::wrap_at_spaces(&ans.text, est_inner_w.saturating_sub(mark_w).max(1));
            let extra_suffix = if popup_state.shows_counts() {
                let pct = if popup_state.total_voters > 0 {
                    ((u64::from(ans.votes) * 100) / u64::from(popup_state.total_voters)).min(100)
                } else {
                    0
                };
                let suffix = format!(" · {} ({pct}%)", ans.votes);
                let last_w = parts.last().map_or(0, |p| width(p));
                usize::from(mark_w + last_w + width(&suffix) > est_inner_w)
            } else {
                0
            };
            parts.len() + extra_suffix
        })
        .sum();
    let desired_h = (q_lines + est_answer_rows + 6) as u16;
    let h = desired_h.clamp(10, area.height.saturating_sub(2).max(10));
    let Some(rect) = centered(area, w, h) else {
        return;
    };
    let footer = if popup_state.is_multi() {
        "↑↓ move · Space toggle · Enter vote · Esc cancel"
    } else {
        "↑↓ move · Space select · Enter vote · Esc cancel"
    };
    let inner = popup(frame, app, area, rect, " Vote in poll ", footer);
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    let compact = inner.height < 6;
    let theme = &app.theme;
    let wrapped_q = wrap(&popup_state.question, inner.width as usize);
    let q_show = if compact {
        1
    } else {
        wrapped_q.len().clamp(1, 2)
    };
    if compact && let Some(err) = &popup_state.error {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(err, inner.width as usize),
                theme.style(Role::Error),
            )),
            row(inner, 0),
        );
    } else {
        for (idx, text) in wrapped_q.iter().take(q_show).enumerate() {
            frame.render_widget(
                Line::from(Span::styled(
                    text.clone(),
                    theme.style(Role::Text).add_modifier(Modifier::BOLD),
                )),
                row(inner, idx as u16),
            );
        }
    }
    if !compact {
        let kind_note = if popup_state.is_multi() {
            format!("Choose up to {} answers", popup_state.effective_max())
        } else {
            "Single choice".to_owned()
        };
        let visibility_note = if popup_state.shows_counts() {
            "Disclosed"
        } else {
            "Undisclosed (counts hidden)"
        };
        frame.render_widget(
            Line::from(Span::styled(
                truncate(
                    &format!("{kind_note} · {visibility_note}"),
                    inner.width as usize,
                ),
                theme.style(Role::Muted),
            )),
            row(inner, q_show as u16),
        );
    }

    let list_top = if compact { q_show } else { q_show + 2 };
    let bottom_rows = if compact { 1 } else { 2 };
    let list_h = (inner.height as usize).saturating_sub(list_top + bottom_rows);

    let mut visual_rows: Vec<(usize, Line<'static>, Style)> = Vec::new();
    let mut cursor_span: Option<(usize, usize)> = None;
    let room = inner.width as usize;
    for (idx, ans) in popup_state.answers.iter().enumerate() {
        let picked = popup_state.is_selected(&ans.id);
        let cursor_here = popup_state.cursor == idx;
        let mark = match (popup_state.is_multi(), picked) {
            (false, true) => "● ",
            (false, false) => "○ ",
            (true, true) => "[✓] ",
            (true, false) => "[ ] ",
        };
        let suffix = if popup_state.shows_counts() {
            let pct = if popup_state.total_voters > 0 {
                ((u64::from(ans.votes) * 100) / u64::from(popup_state.total_voters)).min(100)
            } else {
                0
            };
            format!(" · {} ({pct}%)", ans.votes)
        } else {
            String::new()
        };
        let line_style = if cursor_here {
            theme.style(Role::MessageSelected)
        } else {
            theme.style(Role::Text)
        };
        let mark_style = if picked {
            theme.style(Role::StatusKey).add_modifier(Modifier::BOLD)
        } else {
            line_style
        };
        let muted = theme.style(Role::Muted);
        let wrapped = super::wrap_choice(mark, &ans.text, room);
        let start = visual_rows.len();
        let last_idx = wrapped.len().saturating_sub(1);
        for (line_i, (prefix, part)) in wrapped.into_iter().enumerate() {
            let p_style = if line_i == 0 { mark_style } else { line_style };
            if line_i == last_idx && !suffix.is_empty() {
                if width(&prefix) + width(&part) + width(&suffix) <= room {
                    visual_rows.push((
                        idx,
                        Line::from(vec![
                            Span::styled(prefix, p_style),
                            Span::styled(part, line_style),
                            Span::styled(suffix.clone(), muted),
                        ]),
                        line_style,
                    ));
                } else {
                    let indent = " ".repeat(width(mark));
                    visual_rows.push((
                        idx,
                        Line::from(vec![
                            Span::styled(prefix, p_style),
                            Span::styled(part, line_style),
                        ]),
                        line_style,
                    ));
                    visual_rows.push((
                        idx,
                        Line::from(vec![
                            Span::styled(indent, line_style),
                            Span::styled(suffix.trim_start().to_owned(), muted),
                        ]),
                        line_style,
                    ));
                }
            } else {
                visual_rows.push((
                    idx,
                    Line::from(vec![
                        Span::styled(prefix, p_style),
                        Span::styled(part, line_style),
                    ]),
                    line_style,
                ));
            }
        }
        if cursor_here {
            cursor_span = Some((start, visual_rows.len() - start));
        }
    }

    if list_h > 0
        && let Some((start, len)) = cursor_span
    {
        if start < popup_state.scroll {
            popup_state.scroll = start;
        } else if start + len > popup_state.scroll + list_h {
            popup_state.scroll = (start + len).saturating_sub(list_h).min(start);
        }
    }
    popup_state.scroll = popup_state
        .scroll
        .min(visual_rows.len().saturating_sub(list_h));

    for (row_offset, (idx, line, line_style)) in visual_rows
        .into_iter()
        .skip(popup_state.scroll)
        .take(list_h)
        .enumerate()
    {
        let r = row(inner, (list_top + row_offset) as u16);
        frame.render_widget(Paragraph::new(line).style(line_style), r);
        app.hits.add(r, HitId::PollVoteAnswer(idx));
    }

    let btn_y = if compact {
        inner.height - 1
    } else {
        inner.height - 2
    };
    let vote_rect = Rect::new(inner.x, inner.y + btn_y, 8.min(inner.width), 1);
    button(frame, theme, vote_rect, "Vote", false);
    app.hits.add(vote_rect, HitId::PollVoteBtn(true));
    let cancel_x = vote_rect.right().saturating_add(2);
    if cancel_x < inner.right() {
        let cancel_rect = Rect::new(
            cancel_x,
            inner.y + btn_y,
            8.min(inner.right() - cancel_x),
            1,
        );
        button(frame, theme, cancel_rect, "Cancel", false);
        app.hits.add(cancel_rect, HitId::PollVoteBtn(false));
    }

    if !compact {
        let status_rect = row(inner, inner.height - 1);
        let (note, role) = match &popup_state.error {
            Some(err) => (err.clone(), Role::Error),
            None if popup_state.shows_counts() => (
                format!(
                    "{} voter{}",
                    popup_state.total_voters,
                    if popup_state.total_voters == 1 {
                        ""
                    } else {
                        "s"
                    }
                ),
                Role::Muted,
            ),
            None => (
                "Results will show after the poll ends".to_owned(),
                Role::Muted,
            ),
        };
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&note, status_rect.width as usize),
                theme.style(role),
            )),
            status_rect,
        );
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::modal::Modal;
    use crate::model::PollAnswer;

    #[test]
    fn compact_poll_vote_keeps_buttons_visible_instead_of_status_row() {
        for (w, h) in [(41u16, 8u16), (100, 8)] {
            let mut app = App::demo();
            app.modal = Some(Modal::PollVote(PollVotePopup {
                room_id: "!room:example.org".into(),
                poll_event_id: "$poll:example.org".into(),
                question: "Lunch?".into(),
                answers: vec![
                    PollAnswer {
                        id: "a".into(),
                        text: "Pizza".into(),
                        votes: 1,
                        own: true,
                    },
                    PollAnswer {
                        id: "b".into(),
                        text: "Ramen".into(),
                        votes: 2,
                        own: false,
                    },
                ],
                max_selections: 1,
                disclosed: false,
                selected_ids: vec!["a".into()],
                total_voters: 3,
                ended: false,
                cursor: 0,
                scroll: 0,
                error: Some("Cannot vote right now".into()),
            }));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            let text_at =
                |r: Rect| -> String { (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect() };
            let vote_rect = app.hits.last_rect_of(HitId::PollVoteBtn(true)).unwrap();
            let cancel_rect = app.hits.last_rect_of(HitId::PollVoteBtn(false)).unwrap();
            assert_eq!(text_at(vote_rect).trim(), "Vote", "{w}x{h}");
            assert_eq!(text_at(cancel_rect).trim(), "Cancel", "{w}x{h}");
            assert!(
                format!("{}", terminal.backend()).contains("Cannot vote"),
                "{w}x{h}: the error is nowhere on screen"
            );
        }
    }

    #[test]
    fn a_vote_shows_every_answer_in_a_narrow_window_too() {
        for w in 24u16..=40 {
            // What an answer has beside its mark, as the window is drawn: one letter more than
            // that takes a second line.
            let room = usize::from((w - 2).min((w - 4).clamp(32, 64)) - 4 - 2);
            let text = format!("{} {}", "a".repeat(room / 2), "b".repeat(room - room / 2));
            let answers = ["a", "b", "c"].map(|id| PollAnswer {
                id: id.into(),
                text: text.clone(),
                votes: 0,
                own: false,
            });
            let mut app = App::demo();
            app.modal = Some(Modal::PollVote(PollVotePopup {
                room_id: "!room:example.org".into(),
                poll_event_id: "$poll:example.org".into(),
                question: "Lunch?".into(),
                answers: answers.into(),
                max_selections: 1,
                disclosed: false,
                selected_ids: Vec::new(),
                total_voters: 0,
                ended: false,
                cursor: 0,
                scroll: 0,
                error: None,
            }));
            let mut terminal = Terminal::new(TestBackend::new(w, 23)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let shown = format!("{}", terminal.backend());
            let last = "b".repeat(room - room / 2);
            assert_eq!(shown.matches(&last).count(), 3, "{w} columns:\n{shown}");
        }
    }

    #[test]
    fn compact_poll_form_keeps_error_and_buttons_visible() {
        for (w, h) in [(41u16, 8u16), (100, 8)] {
            let mut app = App::demo();
            let mut form = PollFormPopup::create("!room:example.org".into(), "");
            form.error = Some("Enter a question first".into());
            app.modal = Some(Modal::PollForm(form));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            let text_at =
                |r: Rect| -> String { (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect() };
            let slots = match &app.modal {
                Some(Modal::PollForm(f)) => f.slots().len(),
                _ => unreachable!(),
            };
            let submit_rect = app
                .hits
                .last_rect_of(HitId::PollFormSlot(slots - 2))
                .unwrap();
            let cancel_rect = app
                .hits
                .last_rect_of(HitId::PollFormSlot(slots - 1))
                .unwrap();
            assert_eq!(text_at(submit_rect).trim(), "Create poll", "{w}x{h}");
            assert_eq!(text_at(cancel_rect).trim(), "Cancel", "{w}x{h}");
            assert!(
                format!("{}", terminal.backend()).contains("Enter a question"),
                "{w}x{h}: poll form error is nowhere on screen"
            );
            assert!(
                app.hits
                    .last_rect_of(HitId::Input(InputTarget::PollQuestion))
                    .is_some(),
                "{w}x{h}: focused poll question field disappeared"
            );
        }
    }

    #[test]
    fn poll_form_kind_and_choices_do_not_truncate_at_narrow_phone_widths() {
        for (w, h) in [(41u16, 23u16), (36, 23)] {
            for disclosed in [true, false] {
                for max_selections in [1usize, 3] {
                    let mut app = App::demo();
                    let mut form = PollFormPopup::create("!room:example.org".into(), "");
                    form.disclosed = disclosed;
                    form.max_selections = max_selections;
                    app.modal = Some(Modal::PollForm(form));
                    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                    let buf = terminal.backend().buffer();
                    let lines: Vec<String> = (0..h)
                        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
                        .collect();
                    let kind_line = lines
                        .iter()
                        .find(|line| line.contains("Kind"))
                        .expect("Kind row");
                    let choices_line = lines
                        .iter()
                        .find(|line| line.contains("Choices"))
                        .expect("Choices row");
                    assert!(
                        !kind_line.contains('…'),
                        "Kind truncated at {w}x{h} disclosed={disclosed}: {kind_line:?}"
                    );
                    assert!(
                        !choices_line.contains('…'),
                        "Choices truncated at {w}x{h} max={max_selections}: {choices_line:?}"
                    );
                }
            }
        }
    }
}
