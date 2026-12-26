//! The "Saved messages" popup: the list of what was saved for later, of all rooms, in
//! the manner of the pinned messages; and the form that sets a reminder.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::modal::{centered, field, popup, row};
use crate::app::App;
use crate::rowguard::CHOOSE_ANOTHER;
use crate::saved::{
    Preset, RemindForm, Reminder, RoomLabel, SavedItem, SavedPopup, SavedText, Stage, WHEN_FORMS,
    when_label,
};
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};

const REMIND: &str = " remind ";
const REMOVE: &str = " remove ";
/// Rows an entry takes: who and where, then the reminder and the text.
const ENTRY_ROWS: usize = 2;
const FORM_WIDTH: u16 = 60;

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, state: &mut SavedPopup) {
    if matches!(state.stage, Stage::Remind(_)) {
        state.guard.hidden();
        draw_form(frame, app, area, state);
    } else {
        draw_list(frame, app, area, state);
    }
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect, state: &mut SavedPopup) {
    let w = area.width.saturating_sub(4).clamp(24, 72);
    let h = area.height.saturating_sub(2).clamp(8, 22);
    let Some(rect) = centered(area, w, h) else {
        state.guard.hidden();
        return;
    };
    state.guard.drawn();
    let len = app.bookmarks.store.len();
    let footer = if state.guard.nobody() && len > 0 {
        format!("{CHOOSE_ANOTHER} · Esc close")
    } else {
        "Enter go to · r reminder · Del remove · Esc close".to_owned()
    };
    let inner = popup(frame, app, area, rect, "Saved messages", &footer);
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height < 2 {
        return;
    }
    if len == 0 {
        state.place.page = 0;
        let key = app
            .keymap
            .label_for(crate::action::Action::SaveForLater)
            .map(|key| format!("Select a message and press {key} to save it for later."))
            .unwrap_or_else(|| "A message's menu saves it for later.".to_owned());
        for (n, text) in ["No saved messages".to_owned(), key].iter().enumerate() {
            frame.render_widget(
                Line::from(Span::styled(
                    truncate(text, inner.width as usize),
                    theme.style(Role::Muted),
                )),
                row(inner, n as u16),
            );
        }
        return;
    }
    let visible = (inner.height as usize / ENTRY_ROWS).max(1);
    state.place.show(visible, ENTRY_ROWS, len);
    let end = (state.place.scroll + visible).min(len);
    // Only what is on screen is copied out of the app.
    let shown: Vec<SavedItem> = app.bookmarks.store.items()[state.place.scroll..end].to_vec();
    for (offset, item) in shown.iter().enumerate() {
        let index = state.place.scroll + offset;
        let y = inner.y + (offset * ENTRY_ROWS) as u16;
        let at = Rect::new(
            inner.x,
            y,
            inner.width,
            (ENTRY_ROWS as u16).min(inner.bottom().saturating_sub(y)),
        );
        state.guard.row_at(at, index);
        draw_entry(frame, app, &theme, at, state, (index, item));
    }
}

fn draw_entry(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    at: Rect,
    state: &SavedPopup,
    (index, item): (usize, &SavedItem),
) {
    let clock = app.bookmarks.clock.clone();
    let (now, now_local) = (clock.now_secs(), clock.now_local());
    let selected = state.guard.highlighted(state.place.selected) == Some(index);
    let base = if selected {
        theme.style(Role::Pill)
    } else {
        theme.style(Role::Text)
    };
    frame.buffer_mut().set_style(at, base);
    app.hits.add(at, HitId::SavedRow(index));
    let details = state.details_of(&item.room_id, &item.event_id);

    // Where and who, when it was saved, and the two marks.
    let room = match app.saved_room_label(&item.room_id) {
        RoomLabel::Name(name) => sanitize_line(&name),
        RoomLabel::Unknown => "…".to_owned(),
        RoomLabel::Gone => "a room you left".to_owned(),
    };
    let who = match details.map(|found| sanitize_line(&found.sender)) {
        Some(sender) if !sender.is_empty() => format!("{room} · {sender}"),
        _ => room,
    };
    let saved = clock
        .local_of(item.saved_at)
        .map(|when| format!(" · saved {}", when_label(when, now_local)))
        .unwrap_or_default();
    let (remind_w, remove_w) = (width(REMIND) as u16, width(REMOVE) as u16);
    let marks = at.width > remind_w + remove_w + 14;
    let head_w = if marks {
        at.width - remind_w - remove_w - 2
    } else {
        at.width
    } as usize;
    // The name gives way to the time only so far.
    let saved = if head_w >= width(&saved) + 8 {
        saved
    } else {
        String::new()
    };
    crate::ui::draw_line(
        frame.buffer_mut(),
        Rect::new(at.x, at.y, head_w as u16, 1),
        &Line::from(vec![
            Span::styled(
                crate::model::fit_name(&who, head_w - width(&saved)),
                base.patch(theme.style(Role::TitleFocused))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(saved, base.patch(theme.style(Role::Muted))),
        ]),
    );
    if marks {
        let remove = Rect::new(at.right() - remove_w, at.y, remove_w, 1);
        let remind = Rect::new(remove.x - 1 - remind_w, at.y, remind_w, 1);
        app.hits
            .add(Rect::new(remind.right(), at.y, 1, 1), HitId::SavedGap);
        for (rect, label, hit, role) in [
            (remind, REMIND, HitId::SavedRemind(index), Role::StatusKey),
            (remove, REMOVE, HitId::SavedRemove(index), Role::Error),
        ] {
            frame.render_widget(Line::from(Span::styled(label, theme.style(role))), rect);
            app.hits.add(rect, hit);
        }
    }
    if at.height < 2 {
        return;
    }

    // The reminder, and what the message says.
    let label = |when: i64| {
        clock
            .local_of(when)
            .map(|when| when_label(when, now_local))
            .unwrap_or_default()
    };
    let reminder = match item.reminder(now) {
        Reminder::None => None,
        Reminder::Waiting(when) => Some((format!("reminder {}", label(when)), Role::StatusKey)),
        Reminder::Due(when) => Some((format!("due since {}", label(when)), Role::Error)),
        Reminder::Done(when) => Some((format!("done ({})", label(when)), Role::Muted)),
    };
    let (text, plain) = match details {
        None => ("…".to_owned(), false),
        Some(found) => match found.text {
            SavedText::Text => (sanitize_line(&found.snippet), true),
            SavedText::Redacted => ("[message deleted]".to_owned(), false),
            SavedText::Undecryptable => ("[cannot be decrypted]".to_owned(), false),
            SavedText::Unavailable => ("[message could not be loaded]".to_owned(), false),
            SavedText::RoomGone => ("[not available: you left the room]".to_owned(), false),
        },
    };
    let mut spans = vec![Span::raw("  ")];
    let mut room_left = (at.width as usize).saturating_sub(2);
    if let Some((label, role)) = reminder {
        let label = truncate(&label, room_left);
        room_left = room_left.saturating_sub(width(&label) + 3);
        spans.push(Span::styled(label, base.patch(theme.style(role))));
        spans.push(Span::styled(" · ", base.patch(theme.style(Role::Muted))));
    }
    let style = if plain {
        base.patch(theme.style(Role::Text))
    } else {
        base.patch(theme.style(Role::Muted))
            .add_modifier(Modifier::ITALIC)
    };
    spans.push(Span::styled(truncate(&text, room_left), style));
    crate::ui::draw_line(
        frame.buffer_mut(),
        Rect::new(at.x, at.y + 1, at.width, 1),
        &Line::from(spans),
    );
}

fn draw_form(frame: &mut Frame, app: &mut App, area: Rect, state: &mut SavedPopup) {
    let back = if state.form_only {
        "Enter set · ↑↓ choose · Esc close"
    } else {
        "Enter set · ↑↓ choose · Esc back"
    };
    let Stage::Remind(form) = &mut state.stage else {
        return;
    };
    let clock = app.bookmarks.clock.clone();
    let now = clock.now_local();
    let est_room = FORM_WIDTH
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(10) as usize;
    let preset_whens: Vec<String> = Preset::ALL
        .iter()
        .map(|preset| {
            preset
                .when(now)
                .and_then(|when| clock.resolve(when).ok())
                .and_then(|secs| clock.local_of(secs))
                .map(|when| format!("  {}", when_label(when, now)))
                .unwrap_or_default()
        })
        .collect();
    let preset_line_count = |label: &str, when: &str, room: usize| -> usize {
        if 2 + width(label) + width(when) <= room {
            1
        } else {
            let parts = super::wrap_choice("  ", label, room);
            let when_trimmed = when.trim_start();
            let extra = if !when_trimmed.is_empty()
                && parts
                    .last()
                    .is_none_or(|(p, t)| width(p) + width(t) + 2 + width(when_trimmed) > room)
            {
                super::wrap_choice("  ", when_trimmed, room).len()
            } else {
                0
            };
            parts.len() + extra
        }
    };
    let est_presets: usize = Preset::ALL
        .iter()
        .zip(&preset_whens)
        .map(|(preset, when)| preset_line_count(preset.label(), when, est_room))
        .sum();
    let clear_rows = if form.has_reminder {
        super::wrap_choice("  ", "no reminder", est_room).len()
    } else {
        0
    };
    // Borders (2), question (1), wrapped presets, typed input (1), hint (1), optional clear, error (1).
    let height = 2 + 1 + est_presets + 1 + 1 + clear_rows + 1;
    let Some(rect) = centered(area, FORM_WIDTH, height as u16) else {
        return;
    };
    let inner = popup(frame, app, area, rect, "Remind me", back);
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height < 3 {
        return;
    }
    let room = inner.width as usize;
    // Too low for all: what is chosen is in sight, and an error has the last row.
    let shown = inner.height - u16::from(form.error.is_some());
    let counts: Vec<usize> = Preset::ALL
        .iter()
        .zip(&preset_whens)
        .map(|(preset, when)| preset_line_count(preset.label(), when, room))
        .collect();
    let typed_line = 1 + counts.iter().sum::<usize>();
    let chosen = match form.selected {
        RemindForm::TYPED => typed_line..typed_line + 1,
        RemindForm::CLEAR => typed_line + 2..typed_line + 2 + clear_rows,
        preset => {
            let before = 1 + counts.iter().take(preset).sum::<usize>();
            before..before + counts.get(preset).copied().unwrap_or(1)
        }
    };
    let total = typed_line + 2 + clear_rows;
    let mut rows = shown as usize;
    let mut first = crate::scroll::to_show(0, chosen.clone(), rows, total);
    // What is typed goes into the field whatever is chosen: it is in sight as well, on the
    // last row where its own is not.
    let apart = !(first..first + rows).contains(&typed_line);
    if apart {
        rows -= 1;
        first = crate::scroll::to_show(0, chosen, rows, total);
    }
    // Counted from the question on; the first ones may be out of sight.
    let line_at = |line: u16| {
        let line = usize::from(line);
        let at = if apart && line == typed_line {
            Some(rows)
        } else {
            line.checked_sub(first).filter(|line| *line < rows)
        };
        at.map_or(Rect::default(), |line| row(inner, line as u16))
    };
    frame.render_widget(
        Line::from(Span::styled(
            "Remind me of this message:",
            theme.style(Role::Muted),
        )),
        line_at(0),
    );
    let mark = |selected: bool| {
        Span::styled(
            if selected { "› " } else { "  " },
            theme.style(Role::TitleFocused),
        )
    };
    let choice_style = |selected: bool| {
        if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        }
    };
    let mut y = 1u16;
    for (index, (preset, when)) in Preset::ALL.iter().zip(&preset_whens).enumerate() {
        let selected = form.selected == index;
        if 2 + width(preset.label()) + width(when) <= room {
            let at = line_at(y);
            crate::ui::draw_line(
                frame.buffer_mut(),
                at,
                &Line::from(vec![
                    mark(selected),
                    Span::styled(preset.label(), choice_style(selected)),
                    Span::styled(when.as_str(), theme.style(Role::Muted)),
                ]),
            );
            app.hits.add(at, HitId::ReminderChoice(index));
            y += 1;
        } else {
            let prefix_str = if selected { "› " } else { "  " };
            let wrapped = super::wrap_choice(prefix_str, preset.label(), room);
            let when_trimmed = when.trim_start();
            let last_idx = wrapped.len().saturating_sub(1);
            let mut when_placed = when_trimmed.is_empty();
            for (line_i, (prefix, part)) in wrapped.into_iter().enumerate() {
                let at = line_at(y);
                let mut spans = vec![
                    Span::styled(prefix.clone(), theme.style(Role::TitleFocused)),
                    Span::styled(part.clone(), choice_style(selected)),
                ];
                if line_i == last_idx
                    && !when_placed
                    && width(&prefix) + width(&part) + 2 + width(when_trimmed) <= room
                {
                    spans.push(Span::styled(
                        format!("  {when_trimmed}"),
                        theme.style(Role::Muted),
                    ));
                    when_placed = true;
                }
                crate::ui::draw_line(frame.buffer_mut(), at, &Line::from(spans));
                app.hits.add(at, HitId::ReminderChoice(index));
                y += 1;
            }
            if !when_placed {
                for (prefix, part) in super::wrap_choice("  ", when_trimmed, room) {
                    let at = line_at(y);
                    crate::ui::draw_line(
                        frame.buffer_mut(),
                        at,
                        &Line::from(vec![
                            Span::raw(prefix),
                            Span::styled(part, theme.style(Role::Muted)),
                        ]),
                    );
                    app.hits.add(at, HitId::ReminderChoice(index));
                    y += 1;
                }
            }
        }
    }

    let typed = form.selected == RemindForm::TYPED;
    let at = line_at(y);
    y += 1;
    let cursor = if at.height > 0 {
        crate::ui::draw_line(frame.buffer_mut(), at, &Line::from(mark(typed)));
        app.hits.add(at, HitId::ReminderChoice(RemindForm::TYPED));
        let (cursor, input) = field(
            frame,
            &theme,
            Rect::new(at.x + 2, at.y, at.width.saturating_sub(2), at.height),
            "At",
            &mut form.input,
            false,
            typed,
        );
        app.hits.add(at, HitId::InputLabel(InputTarget::Reminder));
        app.hits.add(input, HitId::Input(InputTarget::Reminder));
        cursor
    } else {
        None
    };
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&format!("  e.g. {WHEN_FORMS}"), room),
            theme.style(Role::Muted),
        )),
        line_at(y),
    );
    y += 1;

    if form.has_reminder {
        let selected = form.selected == RemindForm::CLEAR;
        let prefix_str = if selected { "› " } else { "  " };
        for (prefix, part) in super::wrap_choice(prefix_str, "no reminder", room) {
            let at = line_at(y);
            crate::ui::draw_line(
                frame.buffer_mut(),
                at,
                &Line::from(vec![
                    Span::styled(prefix, theme.style(Role::TitleFocused)),
                    Span::styled(part, choice_style(selected)),
                ]),
            );
            app.hits.add(at, HitId::ReminderChoice(RemindForm::CLEAR));
            y += 1;
        }
    }
    if let Some(error) = &form.error {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&sanitize_line(error), room),
                theme.style(Role::Error),
            )),
            row(inner, y.min(shown)),
        );
    }
    if let Some(cursor) = cursor.filter(|_| typed) {
        frame.set_cursor_position(cursor);
    }
}
