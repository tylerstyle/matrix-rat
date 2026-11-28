use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{Button, HitId};
use crate::action::{Action, Dir, Pane};
use crate::app::App;
use crate::keymap::Context;
use crate::matrix::SyncStatus;
use crate::model::FailedChange;
use crate::notes::NoteKind;
use crate::text::width;
use crate::theme::Role;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let key = theme.style(Role::StatusKey);

    let key_or_empty = |action| app.keymap.label_for(action).unwrap_or("").to_owned();

    // Right side: essential clickable buttons. Palette is placed only into leftover slack
    // below so it never crowds toasts, security alerts, or context hints.
    let buttons = [
        (
            Button::Help,
            key_or_empty(Action::ToggleHelp),
            "help".to_owned(),
        ),
        (
            Button::Settings,
            key_or_empty(Action::OpenSettings),
            "settings".to_owned(),
        ),
        (
            Button::Theme,
            key_or_empty(Action::CycleTheme),
            app.theme.name.clone(),
        ),
    ];
    let mut right = area.right();
    for (button, label, text) in buttons.iter().rev() {
        let w = button_width(label, text);
        if right < area.x + w + 20 {
            break;
        }
        right -= w;
        draw_button(
            frame,
            &app.theme,
            &mut app.hits,
            Rect::new(right, area.y, w, 1),
            (*button, label, text),
        );
    }

    // Left side: connection state, then a toast, or hints for the focused pane.
    let (dot, dot_role, text) = match &app.sync {
        None => ("●", Role::StatusOk, "demo data".to_owned()),
        Some(SyncStatus::Synced) => ("●", Role::StatusOk, "synced".to_owned()),
        Some(SyncStatus::Connecting) => ("◌", Role::Muted, "connecting…".to_owned()),
        Some(SyncStatus::Offline) => ("○", Role::Error, "offline".to_owned()),
        Some(SyncStatus::Stopped) => ("○", Role::Muted, "stopped".to_owned()),
        Some(SyncStatus::Error(_)) => ("✕", Role::Error, "sync error".to_owned()),
    };
    let mut spans = vec![
        Span::styled(format!(" {dot} "), theme.style(dot_role)),
        Span::styled(format!("{text}  "), status),
    ];
    // The microphone is open: said here too, whatever covers the composer.
    if let Some(recording) = app.recording() {
        spans.push(Span::styled(
            format!("● {}  ", crate::audio::clock(recording.elapsed)),
            theme.style(Role::Error),
        ));
    }
    if app.do_not_disturb {
        spans.push(Span::styled("do not disturb  ", theme.style(Role::Banner)));
    }
    // A reminder that came due stays here until its message was gone to.
    let due = app.reminders_due();
    if due > 0 {
        let long = if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        };
        let x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        // On a narrow screen the short form still says it.
        let fits = |label: &String| x + width(label) as u16 + 2 <= right;
        let label = [long, format!("{due} due")].into_iter().find(fits);
        if let Some(label) = label {
            let w = width(&label) as u16;
            spans.push(Span::styled(label, theme.style(Role::Banner)));
            spans.push(Span::styled("  ", status));
            app.hits.add(Rect::new(x, area.y, w, 1), HitId::ReminderDue);
        }
    }
    super::verify::status_hint(
        &app.verify,
        &app.modal,
        theme,
        &mut app.hits,
        Rect::new(area.x, area.y, right - area.x, 1),
        &mut spans,
    );
    if let Some((text, _)) = &app.toast {
        spans.push(Span::styled(format!(" {text} "), theme.style(Role::Toast)));
        if let Some((room_id, _)) = &app.toast_room
            && !room_id.is_empty()
        {
            let pill_x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>() + 1;
            let pill = " Open → ";
            let pill_w = width(pill) as u16;
            if pill_x + pill_w <= right {
                spans.push(Span::raw(" "));
                let pill_style = theme
                    .style(Role::Pill)
                    .add_modifier(ratatui::style::Modifier::BOLD);
                spans.push(Span::styled(pill, pill_style));
                app.hits
                    .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::Toast);
            }
        }
    } else {
        use Action as A;
        let mut hints: Vec<(String, &str, Option<Action>)> = Vec::new();
        if super::one_pane(app, app.screen.width) && app.focus != Pane::Sidebar {
            // The room list is hidden at this width; this is the mouse's way to it.
            hints.push(("☰".to_owned(), "rooms", Some(A::Focus(Pane::Sidebar))));
        }
        let hint_key = |ctx: Context, action: A| -> Option<String> {
            app.keymap
                .label_in(ctx, action)
                .or_else(|| app.keymap.label_in(Context::Global, action))
                .map(str::to_owned)
        };
        let push_action = |list: &mut Vec<(String, &'static str, Option<Action>)>,
                           ctx: Context,
                           action: A,
                           text: &'static str| {
            if !action.available_on(app.platform) {
                return;
            }
            if let Some(k) = hint_key(ctx, action) {
                list.push((k, text, Some(action)));
            }
        };
        match app.focus {
            Pane::Composer => {
                if app.playing_voice_note_here() {
                    push_action(
                        &mut hints,
                        Context::Composer,
                        A::PlayVoiceNote,
                        "stop voice",
                    );
                } else if app.can_play_voice_note() && app.recording().is_none() {
                    push_action(&mut hints, Context::Composer, A::PlayVoiceNote, "listen");
                }
                push_action(&mut hints, Context::Composer, A::Send, "send");
                push_action(&mut hints, Context::Composer, A::Newline, "line break");
                push_action(
                    &mut hints,
                    Context::Composer,
                    A::SelectOlder,
                    "select message",
                );
                // Has no key unless the user gave it one.
                push_action(
                    &mut hints,
                    Context::Composer,
                    A::EditLast,
                    "edit last message",
                );
                push_action(&mut hints, Context::Composer, A::Attach, "attach file");
                // Only where the machine has something to record with — or while one
                // runs, when the key stops it.
                if app.recording().is_some() {
                    push_action(
                        &mut hints,
                        Context::Composer,
                        A::RecordVoice,
                        "stop recording",
                    );
                } else if app.recording_refused().is_none() {
                    push_action(
                        &mut hints,
                        Context::Composer,
                        A::RecordVoice,
                        "record voice",
                    );
                }
            }
            Pane::Timeline if app.selected_failed() => {
                push_action(&mut hints, Context::Timeline, A::Reply, "try again");
                // What Del throws away of a message on the server: the change that did
                // not go out.
                let discard = match app.selected_failed_change() {
                    Some(FailedChange::Edit) => "discard edit",
                    Some(FailedChange::Deletion) => "keep message",
                    Some(FailedChange::Reaction) => "remove reaction",
                    Some(FailedChange::Several) | None => "discard",
                };
                push_action(&mut hints, Context::Timeline, A::Delete, discard);
                push_action(&mut hints, Context::Timeline, A::Back, "back");
            }
            Pane::Timeline => {
                // Voice and audio played in here: `x`, and with mpv `Space` and the
                // arrows on the message that plays.
                let audio = app.audio_caps();
                if audio.selected {
                    push_action(&mut hints, Context::Timeline, A::PlayAudio, "stop");
                    if audio.can_pause {
                        let pause = if audio.paused { "resume" } else { "pause" };
                        push_action(&mut hints, Context::Timeline, A::PauseAudio, pause);
                        let back = hint_key(Context::Timeline, A::SeekAudio(Dir::Left));
                        let forward = hint_key(Context::Timeline, A::SeekAudio(Dir::Right));
                        if let Some(keys) = match (back, forward) {
                            (Some(back), Some(forward)) => Some(format!("{back}{forward}")),
                            (one, other) => one.or(other),
                        } {
                            hints.push((keys, "seek", None));
                        }
                    }
                } else if audio.can_play {
                    push_action(&mut hints, Context::Timeline, A::PlayAudio, "play");
                }
                // Text under the message, where a program for it is set up.
                let notes = app.note_caps();
                for (offer, kind, action) in [
                    (notes.transcribe, NoteKind::Transcript, A::Transcribe),
                    (notes.translate, NoteKind::Translation, A::Translate),
                ] {
                    if offer.possible() {
                        push_action(&mut hints, Context::Timeline, action, offer.word(kind));
                    }
                }
                let in_app = audio.selected || audio.can_play;
                // What opening the selected message does, if anything.
                let open = app
                    .timeline
                    .selected
                    .and_then(|i| app.room()?.messages.get(i))
                    .and_then(|message| {
                        if message.poll.as_ref().is_some_and(|poll| !poll.ended) {
                            Some("vote")
                        } else if message.is_playable() && !(in_app && message.is_sound()) {
                            // Voice and audio: `x` above, where it plays them. In the
                            // browser playing is not available yet, and a video with a
                            // thumbnail must not fall through to "view".
                            (!app.platform.is_browser()).then_some("play")
                        } else if message.image.is_some() {
                            Some("view")
                        } else {
                            None
                        }
                    });
                if let Some(open) = open {
                    push_action(&mut hints, Context::Timeline, A::Open, open);
                }
                push_action(&mut hints, Context::Timeline, A::Reply, "reply");
                push_action(&mut hints, Context::Timeline, A::OpenThread, "thread");
                push_action(&mut hints, Context::Timeline, A::Edit, "edit");
                push_action(&mut hints, Context::Timeline, A::React, "react");
                push_action(&mut hints, Context::Timeline, A::Delete, "delete");
                push_action(&mut hints, Context::Timeline, A::Copy, "copy");
                push_action(&mut hints, Context::Timeline, A::Save, "save");
                push_action(&mut hints, Context::Timeline, A::Back, "back");
            }
            Pane::Sidebar => {
                let move_key = match (
                    hint_key(Context::Sidebar, A::SidebarUp),
                    hint_key(Context::Sidebar, A::SidebarDown),
                ) {
                    (Some(u), Some(d)) => format!("{u}{d}"),
                    (Some(u), None) => u,
                    (None, Some(d)) => d,
                    (None, None) => String::new(),
                };
                if !move_key.is_empty() {
                    hints.push((move_key, "move", None));
                }
                push_action(&mut hints, Context::Sidebar, A::SidebarOpen, "open");
                hints.push(("type".to_owned(), "to filter", None));
            }
        }
        if app.thread_open() {
            // Inside a thread: no thread of a thread, and closing returns to the room.
            hints.retain(|(_, text, _)| *text != "thread");
            if app.focus == Pane::Composer
                && let Some(k) = hint_key(Context::Composer, A::CloseThread)
                    .or_else(|| hint_key(Context::Composer, A::Back))
                    .or_else(|| app.keymap.label_for(A::CloseThread).map(str::to_owned))
            {
                hints.insert(0, (k, "back to room", Some(A::CloseThread)));
            }
        }
        // Saving is only offered where there is something to save.
        let can_save = app.can_save();
        hints.retain(|(_, text, _)| *text != "save" || can_save);
        let mut col = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        let mut drew_hint = false;
        for (k, text, action) in hints {
            let label = format!(" {text}  ");
            let hint_width = (width(&k) + width(&label)) as u16;
            // A hint that does not fit whole is left out rather than cut off.
            if col + hint_width.saturating_sub(2) > right {
                break;
            }
            if let Some(action) = action {
                // Clickable area: the key and its label, without the trailing gap.
                let end = (col + hint_width.saturating_sub(2)).min(right);
                if end > col {
                    app.hits
                        .add(Rect::new(col, area.y, end - col, 1), HitId::Do(action));
                }
            }
            col += hint_width;
            drew_hint = true;
            spans.push(Span::styled(k, key));
            spans.push(Span::styled(label, status));
        }

        // Fit the command palette button into unused space; the button starts with a space,
        // so subtracting the trailing 2-col hint gap still leaves at least one blank column.
        let used = col.saturating_sub(if drew_hint { 2 } else { 0 });
        let palette_key = app.keymap.label_for(Action::OpenPalette).unwrap_or("");
        let palette_w = button_width(palette_key, "palette");
        if used + palette_w <= right {
            right -= palette_w;
            draw_button(
                frame,
                theme,
                &mut app.hits,
                Rect::new(right, area.y, palette_w, 1),
                (Button::Palette, palette_key, "palette"),
            );
        }
    }
    let left = Rect::new(area.x, area.y, right - area.x, 1);
    frame.render_widget(Line::from(spans), left);
}

fn button_width(label: &str, text: &str) -> u16 {
    let key_cols = if label.is_empty() {
        0
    } else {
        width(label) + 1
    };
    (key_cols + width(text) + 2) as u16
}

fn draw_button(
    frame: &mut Frame,
    theme: &crate::theme::Theme,
    hits: &mut super::hit::HitMap,
    rect: Rect,
    (button, label, text): (Button, &str, &str),
) {
    let mut spans = Vec::new();
    if !label.is_empty() {
        spans.push(Span::styled(
            format!(" {label}"),
            theme.style(Role::StatusKey),
        ));
    }
    spans.push(Span::styled(format!(" {text} "), theme.style(Role::Status)));
    let line = Line::from(spans);
    frame.render_widget(&line, rect);
    hits.add(rect, HitId::Button(button));
}
