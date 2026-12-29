//! What the status line has to say, one item for each thing: the connection, a recording, what
//! plays or is sent, reminders, notes, and what waits for an answer. How the items are fitted
//! into a width is in `terminal` and `browser`.

use super::VIEW_PILL;
use crate::action::Action;
use crate::app::{App, AudioView, UploadBar};
use crate::matrix::SyncStatus;
use crate::text::width;
use crate::theme::Role;
use crate::ui::hit::HitId;
use crate::ui::verify::StatusNotice;

pub(super) const WORKER_STOPPED: &str = "connection stopped";

const CRASH_NOTICE: &str = "Last run crashed";

const CRASH_NOTICE_THIS_RUN: &str = "Connection crashed";

pub(super) const CRASH_NOTICE_SHORT: &str = "Crashed";

pub(super) fn show_crash_pill(app: &App) -> bool {
    app.show_crash_pill()
}

pub(super) fn crash_notice_long(app: &App) -> &'static str {
    if app.crash_note_this_run {
        CRASH_NOTICE_THIS_RUN
    } else {
        CRASH_NOTICE
    }
}

pub(crate) fn sync_status_label(sync: Option<&SyncStatus>) -> (&'static str, Role, &'static str) {
    match sync {
        None => ("●", Role::StatusOk, "demo data"),
        Some(SyncStatus::Synced) => ("●", Role::StatusOk, "synced"),
        Some(SyncStatus::Connecting) => ("◌", Role::Muted, "connecting…"),
        Some(SyncStatus::NoAnswer) => ("○", Role::Error, "no answer"),
        Some(SyncStatus::Offline) => ("○", Role::Error, "offline"),
        Some(SyncStatus::Stopped) => ("○", Role::Muted, "stopped"),
        Some(SyncStatus::Error(_)) => ("✕", Role::Error, "sync error"),
    }
}

pub(super) fn sync_label(app: &App) -> (&'static str, Role, &'static str) {
    if app.worker_restarting() {
        return ("◌", Role::Banner, "restarting…");
    }
    if app.worker_stopped() {
        return ("✕", Role::Error, WORKER_STOPPED);
    }
    sync_status_label(app.sync.as_ref())
}

/// What the status line offers to open: a verification that runs, then something that has to be
/// read and waits until nothing is typed any more, then what this device lacks.
pub(super) fn what_waits(app: &App) -> Option<StatusNotice> {
    let verify = crate::ui::verify::status_notice(&app.verify, &app.modal);
    let runs =
        verify.is_some_and(|notice| notice.action == Action::Verify(crate::verify::Button::Show));
    if runs || !app.notice_waits() {
        return verify;
    }
    Some(StatusNotice {
        mark: "◆",
        mark_role: Role::StatusKey,
        text: "notice waiting",
        verb: "read",
        short: "read notice",
        action: Action::ReadNotice,
    })
}

pub(super) type ActivitySegs = Vec<(String, Role)>;

#[derive(Clone)]
pub(super) struct ActivityItem {
    pub(super) long: ActivitySegs,
    pub(super) short: ActivitySegs,
    pub(super) hit: Option<HitId>,
}

pub(super) fn segs_width(segs: &[(String, Role)]) -> usize {
    segs.iter().map(|(text, _)| width(text)).sum()
}

pub(super) fn browser_phone_items(app: &App) -> Vec<ActivityItem> {
    let mut items = Vec::new();
    match &app.sync {
        None | Some(SyncStatus::Synced) => {}
        Some(SyncStatus::NoAnswer) => items.push(ActivityItem {
            long: vec![("no answer".to_owned(), Role::Error)],
            short: vec![("no answer".to_owned(), Role::Error)],
            hit: None,
        }),
        Some(SyncStatus::Offline) => items.push(ActivityItem {
            long: vec![("offline".to_owned(), Role::Error)],
            short: vec![("offline".to_owned(), Role::Error)],
            hit: None,
        }),
        Some(SyncStatus::Error(_)) => items.push(ActivityItem {
            long: vec![("sync error".to_owned(), Role::Error)],
            short: vec![("sync error".to_owned(), Role::Error)],
            hit: None,
        }),
        Some(SyncStatus::Connecting) => items.push(ActivityItem {
            long: vec![("connecting…".to_owned(), Role::Muted)],
            short: vec![("connecting…".to_owned(), Role::Muted)],
            hit: None,
        }),
        Some(SyncStatus::Stopped) => items.push(ActivityItem {
            long: vec![("stopped".to_owned(), Role::Muted)],
            short: vec![("stopped".to_owned(), Role::Muted)],
            hit: None,
        }),
    }
    if let Some(rec) = app.recording() {
        let label = format!("● {}", crate::audio::clock(rec.elapsed));
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::Error)],
            short: vec![(label, Role::Error)],
            hit: Some(HitId::StatusRecording),
        });
    }
    if let Some(bar) = app.playback_bar() {
        let label = match bar.view {
            AudioView::Loading => "▶ …".to_owned(),
            AudioView::Playing {
                position, paused, ..
            } => {
                let icon = if paused { "‖" } else { "▶" };
                format!("{icon} {}", crate::audio::clock(position))
            }
        };
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::StatusKey)],
            short: vec![(label, Role::StatusKey)],
            hit: Some(HitId::StatusPlayback),
        });
        if let Some(speed) = bar.speed {
            let text = speed.label().to_owned();
            items.push(ActivityItem {
                long: vec![(text.clone(), Role::StatusKey)],
                short: vec![(text, Role::StatusKey)],
                hit: Some(HitId::AudioSpeed),
            });
        }
    }
    if let Some((bar, _)) = app.upload_progress() {
        let label = match bar {
            UploadBar::Percent(pct) => format!("⬆ {pct}%"),
            UploadBar::Indeterminate => "⬆ …".to_owned(),
        };
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::Banner)],
            short: vec![(label, Role::Banner)],
            hit: Some(HitId::StatusUpload),
        });
    }
    let reading_files = app.reading_files();
    if reading_files > 0 {
        let long = if reading_files == 1 {
            "Reading file…".to_owned()
        } else {
            format!("Reading {reading_files} files…")
        };
        items.push(ActivityItem {
            long: vec![(long, Role::Banner)],
            short: vec![("Reading…".to_owned(), Role::Banner)],
            hit: None,
        });
    }
    let (mentions, _) = app.mentions_elsewhere();
    if mentions > 0 {
        let label = format!("@{mentions}");
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::Banner)],
            short: vec![(label, Role::Banner)],
            hit: Some(HitId::StatusMentions),
        });
    }
    let due = app.reminders_due();
    if due > 0 {
        let label = format!("{due} due");
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::Banner)],
            short: vec![(label, Role::Banner)],
            hit: Some(HitId::ReminderDue),
        });
    }
    if app.do_not_disturb {
        items.push(ActivityItem {
            long: vec![("DND".to_owned(), Role::Banner)],
            short: vec![("DND".to_owned(), Role::Banner)],
            hit: None,
        });
    }
    if let Some(note) = app.status_note() {
        items.push(ActivityItem {
            long: vec![(note.to_owned(), Role::Banner)],
            short: vec![(note.to_owned(), Role::Banner)],
            hit: None,
        });
    }
    if let Some(notice) = what_waits(app) {
        let segs = vec![
            (format!("{} ", notice.mark), notice.mark_role),
            (notice.short.to_owned(), Role::StatusKey),
        ];
        items.push(ActivityItem {
            long: segs.clone(),
            short: segs,
            hit: Some(HitId::Do(notice.action)),
        });
    }
    if show_crash_pill(app) {
        let segs = vec![
            (format!("{CRASH_NOTICE_SHORT} "), Role::Banner),
            (VIEW_PILL.to_owned(), Role::Pill),
        ];
        items.push(ActivityItem {
            long: segs.clone(),
            short: segs,
            hit: Some(HitId::CrashNoteView),
        });
    }
    items
}

pub(super) fn browser_monitor_items(app: &App) -> Vec<ActivityItem> {
    let mut items = Vec::new();
    if let Some(status) = &app.sync
        && !matches!(status, SyncStatus::Synced)
    {
        let (dot, dot_role, text) = sync_status_label(Some(status));
        let text_role = match status {
            SyncStatus::NoAnswer | SyncStatus::Offline | SyncStatus::Error(_) => Role::Error,
            SyncStatus::Connecting | SyncStatus::Stopped | SyncStatus::Synced => Role::Status,
        };
        let segs = vec![(format!("{dot} "), dot_role), (text.to_owned(), text_role)];
        items.push(ActivityItem {
            long: segs.clone(),
            short: segs,
            hit: None,
        });
    }
    if let Some(rec) = app.recording() {
        let label = format!("● {}", crate::audio::clock(rec.elapsed));
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::Error)],
            short: vec![(label, Role::Error)],
            hit: Some(HitId::StatusRecording),
        });
    }
    if let Some(bar) = app.playback_bar() {
        let kind = if bar.voice { "voice" } else { "audio" };
        let (long, short) = match bar.view {
            AudioView::Loading => (format!("▶ {kind} loading…"), "▶ …".to_owned()),
            AudioView::Playing {
                position,
                length,
                paused,
            } => {
                let icon = if paused { "‖" } else { "▶" };
                let pos = crate::audio::clock(position);
                let long = match length {
                    Some(len) => format!("{icon} {kind} {pos} / {}", crate::audio::clock(len)),
                    None => format!("{icon} {kind} {pos}"),
                };
                let short = format!("{icon} {pos}");
                (long, short)
            }
        };
        items.push(ActivityItem {
            long: vec![(long, Role::StatusKey)],
            short: vec![(short, Role::StatusKey)],
            hit: Some(HitId::StatusPlayback),
        });
        if let Some(speed) = bar.speed {
            let text = speed.label().to_owned();
            items.push(ActivityItem {
                long: vec![(text.clone(), Role::StatusKey)],
                short: vec![(text, Role::StatusKey)],
                hit: Some(HitId::AudioSpeed),
            });
        }
    }
    if let Some((bar, _)) = app.upload_progress() {
        let label = match bar {
            UploadBar::Percent(pct) => format!("⬆ {pct}%"),
            UploadBar::Indeterminate => "⬆ …".to_owned(),
        };
        items.push(ActivityItem {
            long: vec![(label.clone(), Role::Banner)],
            short: vec![(label, Role::Banner)],
            hit: Some(HitId::StatusUpload),
        });
    }
    let reading_files = app.reading_files();
    if reading_files > 0 {
        let long = if reading_files == 1 {
            "Reading file…".to_owned()
        } else {
            format!("Reading {reading_files} files…")
        };
        items.push(ActivityItem {
            long: vec![(long, Role::Banner)],
            short: vec![("Reading…".to_owned(), Role::Banner)],
            hit: None,
        });
    }
    let (mentions, rooms) = app.mentions_elsewhere();
    if mentions > 0 {
        let long = if rooms == 1 {
            format!("@{mentions} in 1 room")
        } else {
            format!("@{mentions} in {rooms} rooms")
        };
        items.push(ActivityItem {
            long: vec![(long, Role::Banner)],
            short: vec![(format!("@{mentions}"), Role::Banner)],
            hit: Some(HitId::StatusMentions),
        });
    }
    let due = app.reminders_due();
    if due > 0 {
        let long = if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        };
        items.push(ActivityItem {
            long: vec![(long, Role::Banner)],
            short: vec![(format!("{due} due"), Role::Banner)],
            hit: Some(HitId::ReminderDue),
        });
    }
    if app.do_not_disturb {
        items.push(ActivityItem {
            long: vec![("do not disturb".to_owned(), Role::Banner)],
            short: vec![("DND".to_owned(), Role::Banner)],
            hit: None,
        });
    }
    if let Some(note) = app.status_note() {
        items.push(ActivityItem {
            long: vec![(note.to_owned(), Role::Banner)],
            short: vec![(note.to_owned(), Role::Banner)],
            hit: None,
        });
    }
    if let Some(notice) = what_waits(app) {
        let long = vec![
            (format!("{} ", notice.mark), notice.mark_role),
            (format!("{} — ", notice.text), Role::Status),
            (notice.verb.to_owned(), Role::StatusKey),
        ];
        let short = vec![
            (format!("{} ", notice.mark), notice.mark_role),
            (notice.short.to_owned(), Role::StatusKey),
        ];
        items.push(ActivityItem {
            long,
            short,
            hit: Some(HitId::Do(notice.action)),
        });
    }
    if show_crash_pill(app) {
        let crash_long = crash_notice_long(app);
        items.push(ActivityItem {
            long: vec![
                (format!("{crash_long} "), Role::Banner),
                (VIEW_PILL.to_owned(), Role::Pill),
            ],
            short: vec![
                (format!("{CRASH_NOTICE_SHORT} "), Role::Banner),
                (VIEW_PILL.to_owned(), Role::Pill),
            ],
            hit: Some(HitId::CrashNoteView),
        });
    }
    items
}

#[cfg(test)]
mod tests;
