mod browser;
mod buttons;
mod hints;
mod items;
mod notice;
mod terminal;
mod toast;
mod update;

use super::hit::{Button, HitId};
use crate::action::{Action, Dir, Pane};
use crate::app::{App, UpdateBanner};
use crate::keymap::Context;
use crate::model::FailedChange;
use crate::notes::NoteKind;
use crate::text::width;
use crate::theme::Role;
use browser::{browser_height, draw_browser};
use buttons::{button_width, draw_button, right_buttons};
pub(crate) use hints::timeline_open_hint;
pub(crate) use items::sync_status_label;
use items::{CRASH_NOTICE_SHORT, crash_notice_long, show_crash_pill, sync_label, what_waits};
use notice::{FullWidthNotice, full_width_notice, render_wrapped_notice};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use terminal::{
    RESTART_PILL, WorkerStoppedLayout, render_full_row_worker_stopped, worker_stopped_layout,
};
use toast::{full_width_toast, render_full_width_toast};
use update::{
    RELOAD_PILL, UPDATE_AFTER_SEND, UPDATE_UPDATING, UpdateBannerLayout, offer_words,
    render_full_row_update, update_banner_layout,
};

const VIEW_PILL: &str = " View ";

/// How many rows the status bar needs at `(area_width, area_height)`: normally `1`, or `2`
/// on desktop/terminal when a toast or status-line notice does not fit on one full row and
/// wraps to a second row. On the phone layout (`app.key_bar`) the status line never grows,
/// keeping the composer and Send thumb target stationary (overflowing toasts truncate with
/// `…` and show the full text in a small popup when tapped).
pub fn height(app: &App, area_width: u16, area_height: u16) -> u16 {
    if app.platform.is_browser() {
        return browser_height(app, area_width, area_height);
    }
    if app.key_bar || area_height < 5 {
        return 1;
    }
    if let Some(layout) = full_width_toast(app, area_width, 2) {
        return u16::try_from(layout.lines.len()).unwrap_or(1).clamp(1, 2);
    }
    if let Some(UpdateBannerLayout::FullRow { lines, .. }) =
        update_banner_layout(app, area_width, 2)
    {
        return u16::try_from(lines.len()).unwrap_or(1).clamp(1, 2);
    }
    match full_width_notice(app, area_width, 2) {
        Some(FullWidthNotice::Wrapped { lines, .. }) => {
            let rows = lines.len() + usize::from(app.worker_stopped());
            u16::try_from(rows).unwrap_or(1).clamp(1, 2)
        }
        Some(FullWidthNotice::WithPrefix) | None => 1,
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if app.platform.is_browser() {
        draw_browser(frame, app, area);
        return;
    }

    if let Some(layout) = full_width_toast(app, area.width, area.height) {
        render_full_width_toast(frame, app, area, layout);
        return;
    }
    if app.toast.is_some() {
        app.toast_truncated = false;
    }
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let key = theme.style(Role::StatusKey);

    let banner_layout = update_banner_layout(app, area.width, area.height);
    if let Some(UpdateBannerLayout::FullRow { lines, pill }) = banner_layout {
        render_full_row_update(frame, app, area, lines, pill);
        return;
    }

    let notice_layout = full_width_notice(app, area.width, area.height);
    if let Some(FullWidthNotice::Wrapped {
        mark,
        text_role,
        lines,
        hit,
        item_hits,
    }) = notice_layout
    {
        let mut rows = area;
        if app.worker_stopped() {
            render_full_row_worker_stopped(frame, app, area);
            rows.y += 1;
            rows.height -= 1;
        }
        render_wrapped_notice(frame, app, rows, mark, text_role, &lines, hit, &item_hits);
        return;
    }

    let worker_layout = worker_stopped_layout(app, area.width);
    if matches!(worker_layout, Some(WorkerStoppedLayout::FullRow)) {
        render_full_row_worker_stopped(frame, app, area);
        return;
    }
    let notice_full_row = matches!(notice_layout, Some(FullWidthNotice::WithPrefix))
        || matches!(banner_layout, Some(UpdateBannerLayout::WithPrefix))
        || matches!(worker_layout, Some(WorkerStoppedLayout::WithPrefix));

    // Right side: essential clickable buttons. Palette is placed only into leftover slack
    // below so it never crowds toasts, security alerts, or context hints.
    let mut right = area.right();
    if !notice_full_row {
        let buttons = right_buttons(app);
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
    }

    // Left side: connection state, then a toast, or hints for the focused pane.
    let (dot, dot_role, text) = sync_label(app);
    let text_style = if app.worker_stopped() {
        theme.style(Role::Error)
    } else {
        status
    };
    let mut spans = vec![
        Span::styled(format!(" {dot} "), theme.style(dot_role)),
        Span::styled(format!("{text}  "), text_style),
    ];
    if app.worker_stopped() {
        let pill_x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        let pill_w = width(RESTART_PILL) as u16;
        if pill_x + pill_w <= right {
            let pill_style = theme
                .style(Role::Pill)
                .add_modifier(ratatui::style::Modifier::BOLD);
            spans.push(Span::styled(RESTART_PILL, pill_style));
            app.hits
                .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::WorkerRestart);
            if pill_x + pill_w + 2 <= right {
                spans.push(Span::styled("  ", status));
            }
        }
    }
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
    if app.banner() == UpdateBanner::None
        && let Some(note) = app.status_note()
    {
        spans.push(Span::styled(format!("{note}  "), theme.style(Role::Banner)));
    }
    super::verify::status_hint(
        what_waits(app),
        theme,
        &mut app.hits,
        Rect::new(area.x, area.y, right - area.x, 1),
        &mut spans,
    );
    if app.toast.is_none() && app.banner() == UpdateBanner::None && show_crash_pill(app) {
        let start = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
        let avail = usize::from(right.saturating_sub(start));
        let pill_w = width(VIEW_PILL);
        let palette_key = app.keymap.label_for(Action::OpenPalette).unwrap_or("");
        let hint_and_palette = usize::from(button_width(palette_key, "palette")) + 14;
        let crash_long = crash_notice_long(app);
        // Lowest priority on terminal: never displaces sync/recording/DND/reminders/buttons,
        // uses the compact label whenever the long label would crowd out pane hints/palette,
        // and disappears altogether when even the compact pill cannot fit (palette stays in).
        let label = if width(crash_long) + 1 + pill_w + 2 + hint_and_palette <= avail {
            Some(format!("{crash_long} "))
        } else if width(CRASH_NOTICE_SHORT) + 1 + pill_w <= avail {
            Some(format!("{CRASH_NOTICE_SHORT} "))
        } else {
            None
        };
        if let Some(label) = label {
            let pill_x = start + width(&label) as u16;
            spans.push(Span::styled(label, theme.style(Role::Banner)));
            spans.push(Span::styled(
                VIEW_PILL,
                theme
                    .style(Role::Pill)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            ));
            app.hits.add(
                Rect::new(pill_x, area.y, pill_w as u16, 1),
                HitId::CrashNoteView,
            );
            if usize::from(pill_x) + pill_w + 2 <= usize::from(right) {
                spans.push(Span::styled("  ", status));
            }
        }
    }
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
    } else if app.banner() != UpdateBanner::None {
        match app.banner() {
            UpdateBanner::None => {}
            UpdateBanner::Offer | UpdateBanner::SyncReload => {
                let (offer, _) = offer_words(app.banner());
                let label = format!("{offer}  ");
                let pill_x = area.x
                    + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>()
                    + width(&label) as u16;
                let pill_w = width(RELOAD_PILL) as u16;
                spans.push(Span::styled(label, theme.style(Role::Banner)));
                if pill_x + pill_w <= right {
                    let pill_style = theme
                        .style(Role::Pill)
                        .add_modifier(ratatui::style::Modifier::BOLD);
                    spans.push(Span::styled(RELOAD_PILL, pill_style));
                    app.hits
                        .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::UpdateReload);
                }
            }
            UpdateBanner::AfterSending => {
                spans.push(Span::styled(UPDATE_AFTER_SEND, theme.style(Role::Banner)));
            }
            UpdateBanner::Updating => {
                spans.push(Span::styled(UPDATE_UPDATING, theme.style(Role::Banner)));
            }
        }
    } else if let Some(hint) = app.fs_busy_hint() {
        spans.push(Span::styled(format!(" {hint} "), theme.style(Role::Banner)));
    } else if !notice_full_row {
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
            if !action.available_with_voice(app.platform, app.browser_voice_enabled()) {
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
            // A big file of ours on its way: Del stops it, nothing is sent.
            Pane::Timeline if app.selected_big_upload_running() => {
                push_action(&mut hints, Context::Timeline, A::Delete, "cancel upload");
                push_action(&mut hints, Context::Timeline, A::Back, "back");
            }
            Pane::Timeline if app.selected_failed() => {
                // A send whose file was lost is not tried again: it can only be discarded.
                if !app.selected_lost() {
                    push_action(&mut hints, Context::Timeline, A::Reply, "try again");
                }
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
                // arrows on the message that plays (the terminal's hints: the browser's
                // bar has none, `draw_browser`).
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
                    if audio.speed_refused.is_none() {
                        push_action(&mut hints, Context::Timeline, A::PlaybackSpeed, "speed");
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
                    .and_then(|message| timeline_open_hint(app, message, in_app));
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
    crate::ui::draw_line(frame.buffer_mut(), left, &Line::from(spans));
}
