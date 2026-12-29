//! What the status line has to say, one [`Item`] for each [`Thing`], in long words and in
//! short ones. Each stands here once, for the terminal, the browser and the phone; which of
//! them they say, in which order, is in `terminal` and `browser`, and what fits in `fit`.

use crate::action::Action;
use crate::app::{App, AudioView, UploadBar};
use crate::audio::clock;
use crate::matrix::SyncStatus;
use crate::theme::Role;
use crate::ui::hit::HitId;
use crate::ui::verify::StatusNotice;

const CRASH_NOTICE: &str = "Last run crashed";
const CRASH_NOTICE_THIS_RUN: &str = "Connection crashed";
pub(super) const CRASH_NOTICE_SHORT: &str = "Crashed";
const VIEW_PILL: &str = " View ";

/// Words, each with what they look like.
pub(super) type Segs = Vec<(String, Role)>;

#[derive(Clone)]
pub(super) struct Item {
    pub(super) long: Segs,
    /// What is said where there is no room for `long`; often the same.
    pub(super) short: Segs,
    /// What a click on it does.
    pub(super) hit: Option<HitId>,
}

impl Item {
    /// Said the same at every width.
    pub(super) fn same(segs: Segs, hit: Option<HitId>) -> Self {
        Self {
            long: segs.clone(),
            short: segs,
            hit,
        }
    }

    fn words(long: String, short: String, role: Role, hit: Option<HitId>) -> Self {
        Self {
            long: vec![(long, role)],
            short: vec![(short, role)],
            hit,
        }
    }
}

/// What there may be to say, but for the connection: the terminal and the browser each put
/// that in their own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Thing {
    /// The microphone is open: said here too, whatever covers the composer.
    Recording,
    /// A sound that plays.
    Playback,
    /// How fast it plays.
    Speed,
    Upload,
    /// Picked files that the browser is still reading.
    Reading,
    /// Mentions in other rooms than the open one.
    Mentions,
    /// Reminders that came due stay until their message was gone to.
    Reminder,
    DoNotDisturb,
    /// What holds for a while, as a session that is not saved.
    Note,
    /// Something that waits for an answer: [`waiting`].
    Waits,
    /// The note of a crash.
    Crash,
}

/// `thing`, if there is anything to say of it now.
pub(super) fn item(app: &App, thing: Thing) -> Option<Item> {
    Some(match thing {
        Thing::Recording => {
            let time = format!("● {}", clock(app.recording()?.elapsed));
            Item::same(vec![(time, Role::Error)], Some(HitId::StatusRecording))
        }
        Thing::Playback => {
            let bar = app.playback_bar()?;
            let kind = if bar.voice { "voice" } else { "audio" };
            let (long, short) = match bar.view {
                AudioView::Loading => (format!("▶ {kind} loading…"), "▶ …".to_owned()),
                AudioView::Playing {
                    position,
                    length,
                    paused,
                } => {
                    let icon = if paused { "‖" } else { "▶" };
                    let at = clock(position);
                    let of = length.map_or_else(String::new, |all| format!(" / {}", clock(all)));
                    (format!("{icon} {kind} {at}{of}"), format!("{icon} {at}"))
                }
            };
            Item::words(long, short, Role::StatusKey, Some(HitId::StatusPlayback))
        }
        Thing::Speed => {
            let speed = app.playback_bar()?.speed?.label().to_owned();
            Item::same(vec![(speed, Role::StatusKey)], Some(HitId::AudioSpeed))
        }
        Thing::Upload => {
            let how_far = match app.upload_progress()?.0 {
                UploadBar::Percent(percent) => format!("⬆ {percent}%"),
                UploadBar::Indeterminate => "⬆ …".to_owned(),
            };
            Item::same(vec![(how_far, Role::Banner)], Some(HitId::StatusUpload))
        }
        Thing::Reading => {
            let long = match app.reading_files() {
                0 => return None,
                1 => "Reading file…".to_owned(),
                files => format!("Reading {files} files…"),
            };
            Item::words(long, "Reading…".to_owned(), Role::Banner, None)
        }
        Thing::Mentions => {
            let (mentions, rooms) = app.mentions_elsewhere();
            if mentions == 0 {
                return None;
            }
            let s = if rooms == 1 { "" } else { "s" };
            Item::words(
                format!("@{mentions} in {rooms} room{s}"),
                format!("@{mentions}"),
                Role::Banner,
                Some(HitId::StatusMentions),
            )
        }
        Thing::Reminder => {
            let due = app.reminders_due();
            let long = match due {
                0 => return None,
                1 => "1 reminder due".to_owned(),
                _ => format!("{due} reminders due"),
            };
            Item::words(
                long,
                format!("{due} due"),
                Role::Banner,
                Some(HitId::ReminderDue),
            )
        }
        Thing::DoNotDisturb => {
            if !app.do_not_disturb {
                return None;
            }
            Item::words(
                "do not disturb".to_owned(),
                "DND".to_owned(),
                Role::Banner,
                None,
            )
        }
        Thing::Note => {
            let note = app.status_note()?.to_owned();
            Item::same(vec![(note, Role::Banner)], None)
        }
        Thing::Waits => {
            let notice = waiting(app)?;
            let mark = (format!("{} ", notice.mark), notice.mark_role);
            Item {
                long: vec![
                    mark.clone(),
                    (format!("{} — ", notice.text), Role::Status),
                    (notice.verb.to_owned(), Role::StatusKey),
                ],
                short: vec![mark, (notice.short.to_owned(), Role::StatusKey)],
                hit: Some(HitId::Do(notice.action)),
            }
        }
        Thing::Crash => {
            if !app.show_crash_pill() {
                return None;
            }
            let what = if app.crash_note_this_run {
                CRASH_NOTICE_THIS_RUN
            } else {
                CRASH_NOTICE
            };
            let said = |words: &str| {
                vec![
                    (format!("{words} "), Role::Banner),
                    (VIEW_PILL.to_owned(), Role::Pill),
                ]
            };
            Item {
                long: said(what),
                short: said(CRASH_NOTICE_SHORT),
                hit: Some(HitId::CrashNoteView),
            }
        }
    })
}

/// The mark, its colour and the words for the state of the connection.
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

/// What the status line offers to open: a verification that runs, then something that has to be
/// read and waits until nothing is typed any more, then what this device lacks.
pub(super) fn waiting(app: &App) -> Option<StatusNotice> {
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

pub(super) const WORKER_STOPPED: &str = "connection stopped";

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

pub(super) fn sync_label(app: &App) -> (&'static str, Role, &'static str) {
    if app.worker_restarting() {
        return ("◌", Role::Banner, "restarting…");
    }
    if app.worker_stopped() {
        return ("✕", Role::Error, WORKER_STOPPED);
    }
    sync_status_label(app.sync.as_ref())
}

#[cfg(test)]
mod tests;
