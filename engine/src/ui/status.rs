use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{Button, HitId};
use super::verify::StatusNotice;
use crate::action::{Action, Dir, Pane};
use crate::app::{App, AudioView, UpdateBanner, UploadBar};
use crate::keymap::Context;
use crate::matrix::SyncStatus;
use crate::model::FailedChange;
use crate::notes::NoteKind;
use crate::text::{truncate, width, wrap};
use crate::theme::Role;

const OPEN_PILL: &str = " Open → ";
const RELOAD_PILL: &str = " Reload ";
const VIEW_PILL: &str = " View ";
const RESTART_PILL: &str = " Restart ";
const WORKER_STOPPED: &str = "connection stopped";
const WORKER_STOPPED_SHORT: &str = "stopped";
const CRASH_NOTICE: &str = "Last run crashed";
const CRASH_NOTICE_THIS_RUN: &str = "Connection crashed";
const CRASH_NOTICE_SHORT: &str = "Crashed";
const UPDATE_OFFER: &str = "Update available";
const UPDATE_OFFER_SHORT: &str = "New build";
/// The browser's offer to load the page anew when the sync keeps failing there.
const SYNC_RELOAD: &str = "Sync keeps failing";
const SYNC_RELOAD_SHORT: &str = "Sync stuck";
/// The update waits for what a reload would lose: a send on its way, but also a recovery
/// key being given, a voice message recorded here, a room archive being made.
const UPDATE_AFTER_SEND: &str = "Updating when it is safe…";
const UPDATE_AFTER_SEND_SHORT: &str = "Updating soon…";
const UPDATE_UPDATING: &str = "Updating…";

enum UpdateBannerLayout {
    Inline,
    WithPrefix,
    FullRow { lines: Vec<String>, pill: bool },
}

enum WorkerStoppedLayout {
    WithPrefix,
    FullRow,
}

/// Layout for a toast that does not fit alongside the status line's right-side buttons:
/// the buttons (and left status prefix) give way so the toast gets the full width,
/// wrapping to a second row if it still does not fit on one.
struct FullWidthToast {
    lines: Vec<String>,
    /// Row index (`0` or `1`) where the `" Open → "` pill is placed, if any.
    pill_row: Option<usize>,
    /// Whether the toast text was truncated with `…` and should open a detail popup when tapped.
    truncated: bool,
}

/// Exact column span of one clickable item inside a wrapped status-bar notice.
struct WrappedHit {
    line: usize,
    col: u16,
    width: u16,
    id: HitId,
}

/// Layout for a status-line notice (verification/encryption alert, recording, DND, due
/// reminder) that would be cut off by the right-side buttons.
enum FullWidthNotice {
    /// Right-side buttons give way so the left status prefix and notice fit uncut on one row.
    WithPrefix,
    /// Prefix also gives way so the notice gets the full status width and wraps up to two rows;
    /// below the row of a stopped connection, it gets one.
    Wrapped {
        mark: Option<(&'static str, Role)>,
        text_role: Role,
        lines: Vec<String>,
        hit: Option<HitId>,
        item_hits: Vec<WrappedHit>,
    },
}

fn show_crash_pill(app: &App) -> bool {
    app.show_crash_pill()
}

fn crash_notice_long(app: &App) -> &'static str {
    if app.crash_note_this_run {
        CRASH_NOTICE_THIS_RUN
    } else {
        CRASH_NOTICE
    }
}

fn right_buttons(app: &App) -> [(Button, String, String); 3] {
    let key_or_empty = |action| app.keymap.label_for(action).unwrap_or("").to_owned();
    [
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
    ]
}

fn right_edge_after_buttons(area_width: u16, buttons: &[(Button, String, String); 3]) -> u16 {
    let mut right = area_width;
    for (_, label, text) in buttons.iter().rev() {
        let w = button_width(label, text);
        if right < w + 20 {
            break;
        }
        right -= w;
    }
    right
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

fn sync_label(app: &App) -> (&'static str, Role, &'static str) {
    if app.worker_restarting() {
        return ("◌", Role::Banner, "restarting…");
    }
    if app.worker_stopped() {
        return ("✕", Role::Error, WORKER_STOPPED);
    }
    sync_status_label(app.sync.as_ref())
}

/// Estimates how many columns the left status prefix (connection dot/text, recording,
/// DND, due reminders, verification notice) uses before a toast.
fn prefix_width(app: &App, right: u16) -> usize {
    let cols = prefix_before_verify(app, right);
    let mut verify_spans = vec![Span::raw(" ".repeat(cols))];
    let mut scratch_hits = super::hit::HitMap::default();
    super::verify::status_hint(
        what_waits(app),
        &app.theme,
        &mut scratch_hits,
        Rect::new(0, 0, right, 1),
        &mut verify_spans,
    );
    verify_spans.iter().map(|s| width(&s.content)).sum()
}

fn has_toast_room(app: &App) -> bool {
    app.toast_room
        .as_ref()
        .is_some_and(|(room_id, _)| !room_id.is_empty())
}

/// Returns `Some(FullWidthToast)` when `app.toast` would be crowded or cut off alongside
/// the right-side theme/settings/help buttons, giving the toast the whole status width
/// (and up to two rows when needed).
fn full_width_toast(app: &App, area_width: u16, max_rows: u16) -> Option<FullWidthToast> {
    let (text, _) = app.toast.as_ref()?;
    if area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let prefix = prefix_width(app, right);
    let toast_w = width(text) + 2;
    let open_room = has_toast_room(app);
    let pill_w = if open_room { width(OPEN_PILL) + 1 } else { 0 };
    if prefix + toast_w + pill_w <= usize::from(right) {
        return None;
    }

    let full = usize::from(area_width);
    wrap_full_width_toast(text, has_toast_room(app), full, max_rows)
}

fn wrap_full_width_toast(
    text: &str,
    open_room: bool,
    full: usize,
    max_rows: u16,
) -> Option<FullWidthToast> {
    if full == 0 {
        return None;
    }
    let pill_w = if open_room { width(OPEN_PILL) + 1 } else { 0 };
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    let wrapped = wrap(text, inner_w);
    let max_lines = usize::from(max_rows.clamp(1, 2));

    if max_lines == 1 {
        let pill_space = if open_room && full > pill_w + 4 {
            pill_w
        } else {
            0
        };
        let line_budget = full.saturating_sub(pad + pill_space).max(1);
        let line0 = truncate(text, line_budget);
        let truncated = width(text) > line_budget;
        let pill_row = (open_room && width(&line0) + pad + pill_w <= full).then_some(0);
        return Some(FullWidthToast {
            lines: vec![line0],
            pill_row,
            truncated,
        });
    }

    if wrapped.len() <= 1 {
        let line0 = wrapped.into_iter().next().unwrap_or_default();
        if !open_room {
            return Some(FullWidthToast {
                lines: vec![line0],
                pill_row: None,
                truncated: false,
            });
        }
        if width(&line0) + pad + pill_w <= full {
            return Some(FullWidthToast {
                lines: vec![line0],
                pill_row: Some(0),
                truncated: false,
            });
        }
        return Some(FullWidthToast {
            lines: vec![line0, String::new()],
            pill_row: Some(1),
            truncated: false,
        });
    }

    let line0 = wrapped[0].clone();
    let rest = wrapped[1..].join(" ");
    let row1_pill_space = if open_room && full > pill_w + 4 {
        pill_w
    } else {
        0
    };
    let line1_budget = full.saturating_sub(pad + row1_pill_space).max(1);
    let line1 = truncate(&rest, line1_budget);
    let truncated = width(&rest) > line1_budget;
    let pill_row = (open_room && width(&line1) + pad + pill_w <= full).then_some(1);
    Some(FullWidthToast {
        lines: vec![line0, line1],
        pill_row,
        truncated,
    })
}

/// Wraps `text` into at most `max_rows` (1 or 2) lines fitting inside `inner_w`.
fn wrap_two_lines(text: &str, inner_w: usize, max_rows: u16) -> Vec<String> {
    let max_lines = usize::from(max_rows.clamp(1, 2));
    if max_lines == 1 {
        return vec![truncate(text, inner_w)];
    }
    let wrapped = wrap(text, inner_w);
    if wrapped.len() <= 1 {
        return vec![wrapped.into_iter().next().unwrap_or_default()];
    }
    let line0 = wrapped[0].clone();
    let rest = wrapped[1..].join(" ");
    let line1 = truncate(&rest, inner_w);
    vec![line0, line1]
}

/// Width of what the status line begins with and never leaves out, each with the gap after
/// it: `sync` (with Restart, where the connection has stopped), `recording` and `DND`.
fn prefix_always_said(app: &App) -> usize {
    let (_, _, text) = sync_label(app);
    let mut cols = 3 + width(text) + 2;
    if app.worker_stopped() {
        cols += width(RESTART_PILL) + 2;
    }
    if let Some(recording) = app.recording() {
        cols += width(&format!("● {}  ", crate::audio::clock(recording.elapsed)));
    }
    if app.do_not_disturb {
        cols += width("do not disturb  ");
    }
    cols
}

/// Width of the left prefix before the verification notice ([`prefix_always_said`], then
/// `reminders due`) when constrained to `limit` columns.
fn prefix_before_verify(app: &App, limit: u16) -> usize {
    let mut cols = prefix_always_said(app);
    let due = app.reminders_due();
    if due > 0 {
        let long = if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        };
        let short = format!("{due} due");
        if let Some(label) = [long, short]
            .into_iter()
            .find(|l| cols + width(l) + 2 <= usize::from(limit))
        {
            cols += width(&label) + 2;
        }
    }
    if app.banner() == UpdateBanner::None
        && let Some(note) = app.status_note()
    {
        cols += width(note) + 2;
    }
    cols
}

/// What an offer with the Reload pill says: an update's, or the sync's (long, short).
fn offer_words(banner: UpdateBanner) -> (&'static str, &'static str) {
    if banner == UpdateBanner::SyncReload {
        (SYNC_RELOAD, SYNC_RELOAD_SHORT)
    } else {
        (UPDATE_OFFER, UPDATE_OFFER_SHORT)
    }
}

fn update_banner_layout(app: &App, area_width: u16, max_rows: u16) -> Option<UpdateBannerLayout> {
    if app.toast.is_some() || app.banner() == UpdateBanner::None || area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let full = usize::from(area_width);
    match app.banner() {
        UpdateBanner::None => None,
        UpdateBanner::Offer | UpdateBanner::SyncReload => {
            let (offer, offer_short) = offer_words(app.banner());
            let pill_w = width(RELOAD_PILL);
            let needed = width(offer) + 2 + pill_w;
            if prefix_width(app, right) + needed <= usize::from(right) {
                return Some(UpdateBannerLayout::Inline);
            }
            if prefix_width(app, area_width) + needed <= full {
                return Some(UpdateBannerLayout::WithPrefix);
            }
            Some(full_row_update_offer(full, (offer, offer_short)))
        }
        UpdateBanner::AfterSending => {
            let needed = width(UPDATE_AFTER_SEND);
            if prefix_width(app, right) + needed <= usize::from(right) {
                return Some(UpdateBannerLayout::Inline);
            }
            if prefix_width(app, area_width) + needed <= full {
                return Some(UpdateBannerLayout::WithPrefix);
            }
            Some(full_row_update_after_send(full, max_rows))
        }
        UpdateBanner::Updating => {
            let needed = width(UPDATE_UPDATING);
            if prefix_width(app, right) + needed <= usize::from(right) {
                return Some(UpdateBannerLayout::Inline);
            }
            if prefix_width(app, area_width) + needed <= full {
                return Some(UpdateBannerLayout::WithPrefix);
            }
            Some(full_row_update_updating(full, max_rows))
        }
    }
}

fn full_row_update_offer(full: usize, (offer, offer_short): (&str, &str)) -> UpdateBannerLayout {
    let pill_w = width(RELOAD_PILL);
    let line = if 1 + width(offer) + 2 + pill_w <= full {
        format!(" {offer}  ")
    } else if 1 + width(offer_short) + 2 + pill_w <= full {
        format!(" {offer_short}  ")
    } else if 1 + width(offer_short) + 1 + pill_w <= full {
        format!(" {offer_short} ")
    } else if full > pill_w + 2 {
        format!(" {} ", truncate(offer_short, full - pill_w - 2))
    } else {
        String::new()
    };
    UpdateBannerLayout::FullRow {
        lines: vec![line],
        pill: full >= pill_w,
    }
}

fn full_row_update_after_send(full: usize, max_rows: u16) -> UpdateBannerLayout {
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    let lines = if width(UPDATE_AFTER_SEND) <= inner_w {
        vec![UPDATE_AFTER_SEND.to_owned()]
    } else if max_rows <= 1 {
        vec![truncate(UPDATE_AFTER_SEND_SHORT, inner_w)]
    } else {
        wrap_two_lines(UPDATE_AFTER_SEND, inner_w, max_rows)
    };
    UpdateBannerLayout::FullRow { lines, pill: false }
}

fn full_row_update_updating(full: usize, max_rows: u16) -> UpdateBannerLayout {
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    UpdateBannerLayout::FullRow {
        lines: wrap_two_lines(UPDATE_UPDATING, inner_w, max_rows),
        pill: false,
    }
}

fn worker_stopped_layout(app: &App, area_width: u16) -> Option<WorkerStoppedLayout> {
    if !app.worker_stopped()
        || app.toast.is_some()
        || app.banner() != UpdateBanner::None
        || area_width == 0
    {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let needed = 3 + width(WORKER_STOPPED) + 2 + width(RESTART_PILL);
    if needed <= usize::from(right) {
        return None;
    }
    if needed <= usize::from(area_width) {
        return Some(WorkerStoppedLayout::WithPrefix);
    }
    Some(WorkerStoppedLayout::FullRow)
}

fn render_full_row_worker_stopped(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = &app.theme;
    let error = theme.style(Role::Error);
    let full = usize::from(area.width);
    let pill_w = width(RESTART_PILL);
    let row_rect = Rect::new(area.x, area.y, area.width, 1);
    let label = if 3 + width(WORKER_STOPPED) + 2 + pill_w <= full {
        format!(" ✕ {WORKER_STOPPED}  ")
    } else if 3 + width(WORKER_STOPPED_SHORT) + 2 + pill_w <= full {
        format!(" ✕ {WORKER_STOPPED_SHORT}  ")
    } else if 3 + width(WORKER_STOPPED_SHORT) + 1 + pill_w <= full {
        format!(" ✕ {WORKER_STOPPED_SHORT} ")
    } else if full > pill_w + 4 {
        format!(" ✕ {} ", truncate(WORKER_STOPPED_SHORT, full - pill_w - 4))
    } else {
        String::new()
    };
    let mut spans = Vec::new();
    let used = width(&label) as u16;
    if !label.is_empty() {
        spans.push(Span::styled(label, error));
    }
    let pill_x = area.x + used;
    let pill_w_u16 = pill_w as u16;
    if pill_x + pill_w_u16 <= area.right() {
        let pill_style = theme
            .style(Role::Pill)
            .add_modifier(ratatui::style::Modifier::BOLD);
        spans.push(Span::styled(RESTART_PILL, pill_style));
        app.hits.add(
            Rect::new(pill_x, area.y, pill_w_u16, 1),
            HitId::WorkerRestart,
        );
    } else if spans.is_empty() {
        spans.push(Span::styled(truncate("✕", full), error));
    }
    crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
}

/// What the status line offers to open: a verification that runs, then something that has to be
/// read and waits until nothing is typed any more, then what this device lacks.
fn what_waits(app: &App) -> Option<StatusNotice> {
    let verify = super::verify::status_notice(&app.verify, &app.modal);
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

/// Returns `Some(FullWidthNotice)` when a status-line notice (verification/encryption
/// hint, recording, DND, due reminder, or browser page note) would be cut off by the
/// right-side buttons, following the same rule as [`full_width_toast`]: buttons give way
/// first, then the sync prefix too with wrapping up to two rows if it still does not fit
/// on one. A stopped connection and its Restart do not give way: they keep the first row,
/// and what does not fit beside them gets the one below it, if there is one.
fn full_width_notice(app: &App, area_width: u16, max_rows: u16) -> Option<FullWidthNotice> {
    if app.toast.is_some() || app.banner() != UpdateBanner::None || area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let full = usize::from(area_width);
    let inner_w = full.saturating_sub(usize::from(full >= 3) * 2).max(1);
    let rows = max_rows.saturating_sub(u16::from(app.worker_stopped()));

    if let Some(notice) = what_waits(app) {
        let needed_with_buttons = prefix_before_verify(app, right) + notice.short_width();
        if needed_with_buttons <= usize::from(right) {
            return None;
        }
        let needed_full = prefix_before_verify(app, area_width) + notice.short_width();
        if needed_full <= full || rows == 0 {
            return Some(FullWidthNotice::WithPrefix);
        }
        let full_text = format!("{} {}", notice.mark, notice.short);
        let lines = wrap_two_lines(&full_text, inner_w, rows);
        return Some(FullWidthNotice::Wrapped {
            mark: Some((notice.mark, notice.mark_role)),
            text_role: Role::StatusKey,
            lines,
            hit: Some(HitId::Do(notice.action)),
            item_hits: Vec::new(),
        });
    }

    let due = app.reminders_due();
    let has_other =
        app.recording().is_some() || app.do_not_disturb || due > 0 || app.status_note().is_some();
    if !has_other {
        return None;
    }
    let mut min_cols = prefix_always_said(app);
    if due > 0 {
        min_cols += width(&format!("{due} due")) + 2;
    }
    if let Some(note) = app.status_note() {
        min_cols += width(note) + 2;
    }
    // The gap after the last of them may go, but a reminder is only drawn with its own.
    let gap = if due > 0 && app.status_note().is_none() {
        0
    } else {
        2
    };
    let min_end = min_cols.saturating_sub(gap);
    if min_end <= usize::from(right) {
        return None;
    }
    if min_end <= full || rows == 0 {
        return Some(FullWidthNotice::WithPrefix);
    }
    let mut parts = Vec::new();
    if let Some(recording) = app.recording() {
        parts.push(format!("● {}", crate::audio::clock(recording.elapsed)));
    }
    if app.do_not_disturb {
        parts.push("do not disturb".to_owned());
    }
    if due > 0 {
        parts.push(if due == 1 {
            "1 reminder due".to_owned()
        } else {
            format!("{due} reminders due")
        });
    }
    if let Some(note) = app.status_note() {
        parts.push(note.to_owned());
    }
    let lines = wrap_two_lines(&parts.join("  "), inner_w, rows);
    Some(FullWidthNotice::Wrapped {
        mark: None,
        text_role: Role::Banner,
        lines,
        hit: (due > 0).then_some(HitId::ReminderDue),
        item_hits: Vec::new(),
    })
}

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
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
    hits.add(rect, HitId::Button(button));
}

fn render_full_width_toast(frame: &mut Frame, app: &mut App, area: Rect, layout: FullWidthToast) {
    app.toast_truncated = layout.truncated;
    let toast_style = app.theme.style(Role::Toast);
    let pad = area.width >= 3;
    for (idx, line) in layout.lines.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let mut spans = Vec::new();
        let mut used = 0u16;
        if !line.is_empty() {
            let text = if pad {
                format!(" {line} ")
            } else {
                line.clone()
            };
            used = width(&text) as u16;
            spans.push(Span::styled(text, toast_style));
            if layout.truncated && used > 0 {
                let hit_w = used.min(area.width);
                app.hits
                    .add(Rect::new(area.x, y, hit_w, 1), HitId::ToastDetails);
            }
        }
        if layout.pill_row == Some(idx) {
            let gap = u16::from(used > 0);
            let pill_x = area.x + used + gap;
            let pill_w = width(OPEN_PILL) as u16;
            if pill_x + pill_w <= area.right() {
                if gap > 0 {
                    spans.push(Span::raw(" "));
                }
                let pill_style = app
                    .theme
                    .style(Role::Pill)
                    .add_modifier(ratatui::style::Modifier::BOLD);
                spans.push(Span::styled(OPEN_PILL, pill_style));
                app.hits.add(Rect::new(pill_x, y, pill_w, 1), HitId::Toast);
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
    }
}

fn render_full_row_update(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    lines: Vec<String>,
    pill: bool,
) {
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let banner_style = theme.style(Role::Banner);
    if pill {
        let line = lines.into_iter().next().unwrap_or_default();
        let row_rect = Rect::new(area.x, area.y, area.width, 1);
        let mut spans = Vec::new();
        let used = width(&line) as u16;
        if !line.is_empty() {
            spans.push(Span::styled(line, banner_style));
        }
        let pill_x = area.x + used;
        let pill_w = width(RELOAD_PILL) as u16;
        if pill_x + pill_w <= area.right() {
            let pill_style = theme
                .style(Role::Pill)
                .add_modifier(ratatui::style::Modifier::BOLD);
            spans.push(Span::styled(RELOAD_PILL, pill_style));
            app.hits
                .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::UpdateReload);
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
        return;
    }
    let pad = area.width >= 3;
    for (idx, line) in lines.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let mut spans = Vec::new();
        if pad {
            spans.push(Span::styled(" ", status));
        }
        if !line.is_empty() {
            spans.push(Span::styled(line.clone(), banner_style));
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
    }
}

#[allow(clippy::too_many_arguments)]
fn render_wrapped_notice(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    mark: Option<(&'static str, Role)>,
    text_role: Role,
    lines: &[String],
    hit: Option<HitId>,
    item_hits: &[WrappedHit],
) {
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let pad = area.width >= 3;
    let text_style = theme.style(text_role);
    for (idx, line) in lines.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let mut spans = Vec::new();
        let start_x = if pad {
            spans.push(Span::styled(" ", status));
            area.x + 1
        } else {
            area.x
        };
        let line_w = width(line) as u16;
        if idx == 0
            && let Some((mark_str, mark_role)) = mark
            && let Some(rest) = line.strip_prefix(mark_str)
        {
            spans.push(Span::styled(mark_str.to_owned(), theme.style(mark_role)));
            if !rest.is_empty() {
                spans.push(Span::styled(rest.to_owned(), text_style));
            }
        } else if !line.is_empty() {
            spans.push(Span::styled(line.clone(), text_style));
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
        if let Some(hit_id) = hit
            && line_w > 0
        {
            let hit_w = line_w.min(area.right().saturating_sub(start_x));
            if hit_w > 0 {
                app.hits.add(Rect::new(start_x, y, hit_w, 1), hit_id);
            }
        }
        for item in item_hits.iter().filter(|h| h.line == idx) {
            let item_x = start_x.saturating_add(item.col);
            let item_w = item.width.min(area.right().saturating_sub(item_x));
            if item_w > 0 {
                app.hits.add(Rect::new(item_x, y, item_w, 1), item.id);
            }
        }
    }
}

/// Wraps browser activity items onto up to `max_rows` (at most 2) lines while recording
/// the exact column span of each clickable item (N5), so non-clickable items like
/// `"offline"` or `"DND"` never inherit a sibling item's click hit.
fn wrap_items_two_lines(
    items: &[ActivityItem],
    inner_w: usize,
    max_rows: u16,
) -> (Vec<String>, Vec<WrappedHit>) {
    let max_lines = usize::from(max_rows.clamp(1, 2));
    let mut lines: Vec<String> = vec![String::new()];
    let mut hits: Vec<WrappedHit> = Vec::new();

    for item in items {
        let text: String = item.short.iter().map(|(s, _)| s.as_str()).collect();
        let text_w = width(&text);
        if text_w == 0 {
            continue;
        }
        let mut line_idx = lines.len() - 1;
        let cur_w = width(&lines[line_idx]);
        let gap = if cur_w == 0 { 0 } else { 2 };

        if cur_w + gap + text_w <= inner_w {
            if gap > 0 {
                lines[line_idx].push_str("  ");
            }
            let col = (cur_w + gap) as u16;
            lines[line_idx].push_str(&text);
            if let Some(id) = item.hit {
                hits.push(WrappedHit {
                    line: line_idx,
                    col,
                    width: text_w as u16,
                    id,
                });
            }
            continue;
        }

        if cur_w > 0 && lines.len() < max_lines {
            lines.push(String::new());
            line_idx = lines.len() - 1;
            let fitted = if text_w <= inner_w {
                text
            } else {
                truncate(&text, inner_w)
            };
            let fitted_w = width(&fitted);
            lines[line_idx].push_str(&fitted);
            if let Some(id) = item.hit
                && fitted_w > 0
            {
                hits.push(WrappedHit {
                    line: line_idx,
                    col: 0,
                    width: fitted_w as u16,
                    id,
                });
            }
            continue;
        }

        // Last available line: place truncated if it starts the line or enough room remains.
        if cur_w == 0 {
            let fitted = truncate(&text, inner_w);
            let fitted_w = width(&fitted);
            lines[line_idx].push_str(&fitted);
            if let Some(id) = item.hit
                && fitted_w > 0
            {
                hits.push(WrappedHit {
                    line: line_idx,
                    col: 0,
                    width: fitted_w as u16,
                    id,
                });
            }
        } else if cur_w + 2 < inner_w {
            let avail = inner_w - (cur_w + 2);
            if avail >= 3 {
                lines[line_idx].push_str("  ");
                let col = (cur_w + 2) as u16;
                let fitted = truncate(&text, avail);
                let fitted_w = width(&fitted);
                lines[line_idx].push_str(&fitted);
                if let Some(id) = item.hit
                    && fitted_w > 0
                {
                    hits.push(WrappedHit {
                        line: line_idx,
                        col,
                        width: fitted_w as u16,
                        id,
                    });
                }
            }
        }
    }

    (lines, hits)
}

// ----- Browser bottom bar (phone + monitor) -----------------------------------------

type ActivitySegs = Vec<(String, Role)>;

#[derive(Clone)]
struct ActivityItem {
    long: ActivitySegs,
    short: ActivitySegs,
    hit: Option<HitId>,
}

struct ChosenItem {
    segs: ActivitySegs,
    hit: Option<HitId>,
}

fn pack_activity_items(
    items: impl IntoIterator<Item = (ActivitySegs, Option<HitId>)>,
    avail: usize,
) -> (Vec<ChosenItem>, usize) {
    let mut chosen = Vec::new();
    let mut used = 0usize;
    for (idx, (segs, hit)) in items.into_iter().enumerate() {
        let w = segs_width(&segs);
        if idx == 0 {
            if w <= avail {
                used = w;
                chosen.push(ChosenItem { segs, hit });
            } else {
                let truncated = truncate_segs(&segs, avail);
                used = segs_width(&truncated);
                chosen.push(ChosenItem {
                    segs: truncated,
                    hit,
                });
                break;
            }
        } else if used + 2 + w <= avail {
            used += 2 + w;
            chosen.push(ChosenItem { segs, hit });
        } else {
            break;
        }
    }
    (chosen, used)
}

const MIN_ACTIVITY_HIT_W: u16 = 5;

/// Computes non-overlapping, row-clamped horizontal hit spans `(x, width)` for packed
/// activity items laid out left-to-right with gaps between them.
///
/// Every item takes at least 1 cell into adjacent gaps or free space on each side and
/// grows symmetrically to at least [`MIN_ACTIVITY_HIT_W`] cells where space allows,
/// clamped to `row_left..row_right` and never crossing the midpoint of a neighbour's gap.
fn packed_item_hit_rects(
    spans: &[(u16, u16)],
    row_left: u16,
    row_right: u16,
) -> Vec<Option<(u16, u16)>> {
    let mut out = Vec::with_capacity(spans.len());
    for (idx, &(x, w)) in spans.iter().enumerate() {
        if w == 0 || x >= row_right || row_left >= row_right {
            out.push(None);
            continue;
        }
        let end = x.saturating_add(w).min(row_right);
        let vis_w = end.saturating_sub(x);
        if vis_w == 0 {
            out.push(None);
            continue;
        }
        let min_l = if idx == 0 {
            row_left
        } else {
            let (prev_x, prev_w) = spans[idx - 1];
            let prev_end = prev_x.saturating_add(prev_w).min(row_right);
            prev_end
                .saturating_add(x.saturating_sub(prev_end) / 2)
                .max(row_left)
        };
        let max_r = if idx + 1 == spans.len() {
            row_right
        } else {
            let (next_x, _) = spans[idx + 1];
            end.saturating_add(next_x.saturating_sub(end) / 2)
                .min(row_right)
        };
        let pad = MIN_ACTIVITY_HIT_W.saturating_sub(vis_w).div_ceil(2).max(1);
        let mut l = x.saturating_sub(pad).max(min_l);
        let mut r = end.saturating_add(pad).min(max_r);
        let cur_w = r.saturating_sub(l);
        if cur_w < MIN_ACTIVITY_HIT_W {
            let need = MIN_ACTIVITY_HIT_W - cur_w;
            let grow_r = need.min(max_r.saturating_sub(r));
            r += grow_r;
            let still = need - grow_r;
            let grow_l = still.min(l.saturating_sub(min_l));
            l -= grow_l;
        }
        let hit_w = r.saturating_sub(l);
        out.push((hit_w > 0).then_some((l, hit_w)));
    }
    out
}

fn render_packed_items(
    frame: &mut Frame,
    app: &mut App,
    chosen: Vec<ChosenItem>,
    start_x: u16,
    y: u16,
    hit_bounds: (u16, u16),
    rect: Rect,
) {
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let mut spans = Vec::new();
    let mut item_spans = Vec::with_capacity(chosen.len());
    let mut item_hits = Vec::with_capacity(chosen.len());
    let mut x = start_x;
    if start_x > rect.x {
        spans.push(Span::styled(
            " ".repeat((start_x - rect.x) as usize),
            status,
        ));
    }
    for (idx, item) in chosen.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  ", status));
            x = x.saturating_add(2);
        }
        let item_w = segs_width(&item.segs) as u16;
        for (text, role) in item.segs {
            let mut style = theme.style(role);
            if role == Role::Pill {
                style = style.add_modifier(ratatui::style::Modifier::BOLD);
            }
            spans.push(Span::styled(text, style));
        }
        item_spans.push((x, item_w));
        item_hits.push(item.hit);
        x = x.saturating_add(item_w);
    }
    let (row_left, row_right) = hit_bounds;
    for (hit_rect, hit_id) in packed_item_hit_rects(&item_spans, row_left, row_right)
        .into_iter()
        .zip(item_hits)
    {
        if let (Some((hx, hw)), Some(hit_id)) = (hit_rect, hit_id) {
            app.hits.add(Rect::new(hx, y, hw, 1), hit_id);
        }
    }
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
}

fn segs_width(segs: &[(String, Role)]) -> usize {
    segs.iter().map(|(text, _)| width(text)).sum()
}

fn truncate_segs(segs: &[(String, Role)], max_w: usize) -> Vec<(String, Role)> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for (text, role) in segs {
        if used >= max_w {
            break;
        }
        let rem = max_w - used;
        let w = width(text);
        if w <= rem {
            out.push((text.clone(), *role));
            used += w;
        } else {
            let cut = truncate(text, rem);
            if !cut.is_empty() {
                out.push((cut, *role));
            }
            break;
        }
    }
    out
}

fn browser_phone_items(app: &App) -> Vec<ActivityItem> {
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

fn browser_monitor_items(app: &App) -> Vec<ActivityItem> {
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

fn monitor_buttons(app: &App) -> [(Button, String, String); 4] {
    let key_or_empty = |action| app.keymap.label_for(action).unwrap_or("").to_owned();
    [
        (
            Button::Palette,
            key_or_empty(Action::OpenPalette),
            "commands".to_owned(),
        ),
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
    ]
}

fn monitor_right_edge(area_width: u16, buttons: &[(Button, String, String); 4]) -> u16 {
    let mut right = area_width;
    for (_, label, text) in buttons.iter().rev() {
        let w = button_width(label, text);
        if right < w + 20 {
            break;
        }
        right -= w;
    }
    right
}

fn monitor_full_width_toast(app: &App, area_width: u16, max_rows: u16) -> Option<FullWidthToast> {
    let (text, _) = app.toast.as_ref()?;
    if area_width == 0 {
        return None;
    }
    let buttons = monitor_buttons(app);
    let right = monitor_right_edge(area_width, &buttons);
    let open_room = has_toast_room(app);
    let pill_w = if open_room { width(OPEN_PILL) + 1 } else { 0 };
    if width(text) + 2 + pill_w <= usize::from(right) {
        return None;
    }
    wrap_full_width_toast(text, open_room, usize::from(area_width), max_rows)
}

fn monitor_update_layout(app: &App, area_width: u16, max_rows: u16) -> Option<UpdateBannerLayout> {
    if app.toast.is_some() || app.banner() == UpdateBanner::None || area_width == 0 {
        return None;
    }
    let buttons = monitor_buttons(app);
    let right = usize::from(monitor_right_edge(area_width, &buttons));
    let full = usize::from(area_width);
    match app.banner() {
        UpdateBanner::None => None,
        UpdateBanner::Offer | UpdateBanner::SyncReload => {
            let (offer, offer_short) = offer_words(app.banner());
            if 1 + width(offer) + 2 + width(RELOAD_PILL) <= right {
                Some(UpdateBannerLayout::Inline)
            } else {
                Some(full_row_update_offer(full, (offer, offer_short)))
            }
        }
        UpdateBanner::AfterSending => {
            if width(UPDATE_AFTER_SEND) < right {
                Some(UpdateBannerLayout::Inline)
            } else {
                Some(full_row_update_after_send(full, max_rows))
            }
        }
        UpdateBanner::Updating => {
            if width(UPDATE_UPDATING) < right {
                Some(UpdateBannerLayout::Inline)
            } else {
                Some(full_row_update_updating(full, max_rows))
            }
        }
    }
}

fn monitor_notice_layout(app: &App, area_width: u16, max_rows: u16) -> Option<FullWidthNotice> {
    if app.toast.is_some() || app.banner() != UpdateBanner::None || area_width == 0 {
        return None;
    }
    let has_notice =
        app.status_note().is_some() || show_crash_pill(app) || what_waits(app).is_some();
    if !has_notice {
        return None;
    }
    let buttons = monitor_buttons(app);
    let right = monitor_right_edge(area_width, &buttons);
    let avail_right = usize::from(right).saturating_sub(1);
    let items = browser_monitor_items(app);
    let short_total: usize = items.iter().map(|it| segs_width(&it.short)).sum::<usize>()
        + items.len().saturating_sub(1) * 2;
    if short_total <= avail_right {
        return None;
    }
    let full = usize::from(area_width);
    let avail_full = full.saturating_sub(1);
    if short_total <= avail_full {
        return Some(FullWidthNotice::WithPrefix);
    }
    let inner_w = full.saturating_sub(usize::from(full >= 3) * 2).max(1);
    if let Some(notice) = what_waits(app) {
        let full_text = format!("{} {}", notice.mark, notice.short);
        return Some(FullWidthNotice::Wrapped {
            mark: Some((notice.mark, notice.mark_role)),
            text_role: Role::StatusKey,
            lines: wrap_two_lines(&full_text, inner_w, max_rows),
            hit: Some(HitId::Do(notice.action)),
            item_hits: Vec::new(),
        });
    }
    let (lines, item_hits) = wrap_items_two_lines(&items, inner_w, max_rows);
    Some(FullWidthNotice::Wrapped {
        mark: None,
        text_role: Role::Banner,
        lines,
        hit: None,
        item_hits,
    })
}

fn browser_height(app: &App, area_width: u16, area_height: u16) -> u16 {
    if app.key_bar || area_height < 5 {
        return 1;
    }
    if let Some(layout) = monitor_full_width_toast(app, area_width, 2) {
        return u16::try_from(layout.lines.len()).unwrap_or(1).clamp(1, 2);
    }
    if let Some(UpdateBannerLayout::FullRow { lines, .. }) =
        monitor_update_layout(app, area_width, 2)
    {
        return u16::try_from(lines.len()).unwrap_or(1).clamp(1, 2);
    }
    match monitor_notice_layout(app, area_width, 2) {
        Some(FullWidthNotice::Wrapped { lines, .. }) => {
            u16::try_from(lines.len()).unwrap_or(1).clamp(1, 2)
        }
        Some(FullWidthNotice::WithPrefix) | None => 1,
    }
}

/// Short verb for `Action::Open` on a selected timeline message (`"vote"`, `"play"`, or
/// `"view"`). Used directly by the terminal status bar; the browser status bar
/// (`draw_browser`) omits per-message hints, while keeping the same non-fallthrough rule
/// so a video with a thumbnail never turns into `"view"`.
pub(crate) fn timeline_open_hint(
    app: &App,
    message: &crate::model::Message,
    in_app_audio: bool,
) -> Option<&'static str> {
    if message.poll.as_ref().is_some_and(|poll| !poll.ended) {
        Some("vote")
    } else if message.is_playable() && !(in_app_audio && message.is_sound()) {
        (!app.platform.is_browser() || (message.is_video() && app.video_offered()))
            .then_some("play")
    } else if let Some(image) = &message.image {
        Some(if app.images.plays_on_click(image) {
            "play"
        } else {
            "view"
        })
    } else {
        None
    }
}

fn draw_browser(frame: &mut Frame, app: &mut App, area: Rect) {
    app.toast_truncated = false;
    frame
        .buffer_mut()
        .set_style(area, app.theme.style(Role::Status));
    if app.key_bar {
        draw_browser_phone(frame, app, area);
    } else {
        draw_browser_monitor(frame, app, area);
    }
}

fn draw_browser_phone(frame: &mut Frame, app: &mut App, area: Rect) {
    let area = Rect::new(area.x, area.y, area.width, 1);
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let full = usize::from(area.width);
    let side_pad = if full >= 20 {
        2
    } else if full >= 3 {
        1
    } else {
        0
    };
    let inner_w = full.saturating_sub(side_pad * 2).max(1);

    if let Some((text, _)) = &app.toast {
        let open_room = has_toast_room(app);
        let pill_w = if open_room { width(OPEN_PILL) } else { 0 };
        let show_pill = open_room && inner_w > pill_w + 4;
        let pill_space = if show_pill { pill_w + 1 } else { 0 };
        let inner_pad = usize::from(inner_w >= 4) * 2;
        let text_budget = inner_w.saturating_sub(pill_space + inner_pad).max(1);
        let shown = truncate(text, text_budget);
        let truncated = width(text) > text_budget;
        app.toast_truncated = truncated;
        let toast_str = if inner_w >= 4 {
            format!(" {shown} ")
        } else {
            shown
        };
        let toast_w = width(&toast_str);
        let total_w = toast_w + pill_space;
        let start_x = area.x + (full.saturating_sub(total_w) / 2) as u16;
        let mut spans = vec![Span::styled(toast_str, theme.style(Role::Toast))];
        if truncated && toast_w > 0 {
            let hit_w = (toast_w as u16).min(area.right().saturating_sub(start_x));
            if hit_w > 0 {
                app.hits
                    .add(Rect::new(start_x, area.y, hit_w, 1), HitId::ToastDetails);
            }
        }
        if show_pill {
            let pill_x = start_x + toast_w as u16 + 1;
            if pill_x + pill_w as u16 <= area.right() {
                spans.push(Span::styled(" ", status));
                spans.push(Span::styled(
                    OPEN_PILL,
                    theme
                        .style(Role::Pill)
                        .add_modifier(ratatui::style::Modifier::BOLD),
                ));
                app.hits
                    .add(Rect::new(pill_x, area.y, pill_w as u16, 1), HitId::Toast);
            }
        }
        let rect = Rect::new(
            start_x,
            area.y,
            (total_w as u16).min(area.right().saturating_sub(start_x)),
            1,
        );
        crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
        return;
    }

    if app.banner() != UpdateBanner::None {
        match app.banner() {
            UpdateBanner::None => {}
            UpdateBanner::Offer | UpdateBanner::SyncReload => {
                let (offer, offer_short) = offer_words(app.banner());
                let pill_w = width(RELOAD_PILL);
                let pick = |budget: usize| -> Option<String> {
                    if width(offer) + 2 + pill_w <= budget {
                        Some(format!("{offer}  "))
                    } else if width(offer_short) + 2 + pill_w <= budget {
                        Some(format!("{offer_short}  "))
                    } else if width(offer_short) + 1 + pill_w <= budget {
                        Some(format!("{offer_short} "))
                    } else if budget > pill_w + 1 {
                        Some(format!("{} ", truncate(offer_short, budget - pill_w - 1)))
                    } else if budget >= pill_w {
                        Some(String::new())
                    } else {
                        None
                    }
                };
                if let Some(prefix) = pick(inner_w).or_else(|| pick(full)) {
                    let prefix_w = width(&prefix);
                    let total_w = prefix_w + pill_w;
                    let start_x = area.x + (full.saturating_sub(total_w) / 2) as u16;
                    let mut spans = Vec::new();
                    if !prefix.is_empty() {
                        spans.push(Span::styled(prefix, theme.style(Role::Banner)));
                    }
                    let pill_x = start_x + prefix_w as u16;
                    if pill_x + pill_w as u16 <= area.right() {
                        spans.push(Span::styled(
                            RELOAD_PILL,
                            theme
                                .style(Role::Pill)
                                .add_modifier(ratatui::style::Modifier::BOLD),
                        ));
                        app.hits.add(
                            Rect::new(pill_x, area.y, pill_w as u16, 1),
                            HitId::UpdateReload,
                        );
                    }
                    let rect = Rect::new(
                        start_x,
                        area.y,
                        (total_w as u16).min(area.right().saturating_sub(start_x)),
                        1,
                    );
                    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                }
            }
            UpdateBanner::AfterSending => {
                let text = if width(UPDATE_AFTER_SEND) <= inner_w {
                    UPDATE_AFTER_SEND.to_owned()
                } else {
                    truncate(UPDATE_AFTER_SEND_SHORT, inner_w)
                };
                draw_centered_banner(frame, theme, area, &text);
            }
            UpdateBanner::Updating => {
                let text = truncate(UPDATE_UPDATING, inner_w);
                draw_centered_banner(frame, theme, area, &text);
            }
        }
        return;
    }

    let items = browser_phone_items(app);
    if items.is_empty() {
        return;
    }
    let (chosen, used) = pack_activity_items(
        items.into_iter().map(|item| (item.short, item.hit)),
        inner_w,
    );
    let start_x = area.x + (full.saturating_sub(used) / 2) as u16;
    let rect = Rect::new(
        start_x,
        area.y,
        (used as u16).min(area.right().saturating_sub(start_x)),
        1,
    );
    render_packed_items(
        frame,
        app,
        chosen,
        start_x,
        area.y,
        (area.x, area.right()),
        rect,
    );
}

fn draw_centered_banner(frame: &mut Frame, theme: &crate::theme::Theme, area: Rect, text: &str) {
    let text_w = width(text);
    let full = usize::from(area.width);
    let start_x = area.x + (full.saturating_sub(text_w) / 2) as u16;
    let rect = Rect::new(
        start_x,
        area.y,
        (text_w as u16).min(area.right().saturating_sub(start_x)),
        1,
    );
    frame.render_widget(
        Line::from(Span::styled(text.to_owned(), theme.style(Role::Banner))),
        rect,
    );
}

fn draw_browser_monitor(frame: &mut Frame, app: &mut App, area: Rect) {
    if let Some(layout) = monitor_full_width_toast(app, area.width, area.height) {
        render_full_width_toast(frame, app, area, layout);
        return;
    }
    let banner_layout = monitor_update_layout(app, area.width, area.height);
    if let Some(UpdateBannerLayout::FullRow { lines, pill }) = banner_layout {
        render_full_row_update(frame, app, area, lines, pill);
        return;
    }
    let notice_layout = monitor_notice_layout(app, area.width, area.height);
    if let Some(FullWidthNotice::Wrapped {
        mark,
        text_role,
        lines,
        hit,
        item_hits,
    }) = notice_layout
    {
        render_wrapped_notice(frame, app, area, mark, text_role, &lines, hit, &item_hits);
        return;
    }

    let hide_buttons = matches!(notice_layout, Some(FullWidthNotice::WithPrefix));
    let mut right = area.right();
    if !hide_buttons {
        let buttons = monitor_buttons(app);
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

    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let left_area = Rect::new(area.x, area.y, right.saturating_sub(area.x), 1);

    if let Some((text, _)) = &app.toast {
        let mut spans = vec![Span::styled(format!(" {text} "), theme.style(Role::Toast))];
        if has_toast_room(app) {
            let pill_x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>() + 1;
            let pill_w = width(OPEN_PILL) as u16;
            if pill_x + pill_w <= right {
                spans.push(Span::styled(" ", status));
                spans.push(Span::styled(
                    OPEN_PILL,
                    theme
                        .style(Role::Pill)
                        .add_modifier(ratatui::style::Modifier::BOLD),
                ));
                app.hits
                    .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::Toast);
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), left_area, &Line::from(spans));
        return;
    }

    if app.banner() != UpdateBanner::None {
        let mut spans = vec![Span::styled(" ", status)];
        match app.banner() {
            UpdateBanner::None => {}
            UpdateBanner::Offer | UpdateBanner::SyncReload => {
                let (offer, _) = offer_words(app.banner());
                let label = format!("{offer}  ");
                let pill_x = area.x + 1 + width(&label) as u16;
                let pill_w = width(RELOAD_PILL) as u16;
                spans.push(Span::styled(label, theme.style(Role::Banner)));
                if pill_x + pill_w <= right {
                    spans.push(Span::styled(
                        RELOAD_PILL,
                        theme
                            .style(Role::Pill)
                            .add_modifier(ratatui::style::Modifier::BOLD),
                    ));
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
        crate::ui::draw_line(frame.buffer_mut(), left_area, &Line::from(spans));
        return;
    }

    let items = browser_monitor_items(app);
    if items.is_empty() || left_area.width <= 1 {
        return;
    }
    let avail = usize::from(left_area.width).saturating_sub(1);
    let mut forms: Vec<ActivitySegs> = items.iter().map(|it| it.long.clone()).collect();
    let total_w = |forms: &[ActivitySegs]| -> usize {
        forms.iter().map(|s| segs_width(s)).sum::<usize>() + forms.len().saturating_sub(1) * 2
    };
    if total_w(&forms) > avail {
        for idx in (0..items.len()).rev() {
            forms[idx] = items[idx].short.clone();
            if total_w(&forms) <= avail {
                break;
            }
        }
    }

    let (chosen, _) = pack_activity_items(
        forms
            .into_iter()
            .zip(items)
            .map(|(segs, it)| (segs, it.hit)),
        avail,
    );
    render_packed_items(
        frame,
        app,
        chosen,
        area.x + 1,
        area.y,
        (area.x, right),
        left_area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Platform;
    use crate::model::{Message, Room, RoomKind, SendState};
    use std::time::Duration;

    /// The Restart pill of a stopped connection was not counted, so that the end of what
    /// stood after it was cut; and what did not fit took the place of the pill. The gap after
    /// a reminder was not counted either, without which it is not drawn.
    #[test]
    fn the_status_line_says_all_of_it_whole_and_keeps_restart_of_a_stopped_connection() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        type Case = (&'static str, fn(&mut App), &'static str, Option<HitId>);
        let cases: [Case; 4] = [
            ("nothing else", |_| {}, "", None),
            (
                "do not disturb",
                |app| app.do_not_disturb = true,
                "do not disturb",
                None,
            ),
            (
                "a reminder",
                |app| {
                    app.bookmarks
                        .store
                        .add(crate::saved::SavedItem {
                            room_id: "rust".into(),
                            event_id: "$e1".into(),
                            thread: None,
                            saved_at: 0,
                            remind_at: Some(0),
                            done: false,
                        })
                        .unwrap();
                },
                "1 ",
                Some(HitId::ReminderDue),
            ),
            (
                "encryption",
                |app| {
                    app.verify.security = Some(crate::matrix::Security {
                        identity: crate::matrix::Identity::Missing,
                        device: crate::matrix::DeviceTrust::Unverified,
                        ..Default::default()
                    });
                },
                "encryption",
                Some(HitId::Do(Action::StartVerification)),
            ),
        ];
        let mut wrong = Vec::new();
        for (name, set, words, hit) in cases {
            for width in 24..=110u16 {
                for (stopped, height) in [(true, 4), (true, 24), (false, 24)] {
                    let mut app = App::demo();
                    if stopped {
                        app.on_worker_crashed(false);
                        app.toast = None;
                    }
                    set(&mut app);
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    let rows = super::height(&app, width, height);
                    let lines: Vec<String> = (height - rows..height)
                        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                        .collect();
                    let restart = lines[0].contains("✕")
                        && lines[0].contains(RESTART_PILL)
                        && app.hits.rect_of(HitId::WorkerRestart).is_some();
                    // In a window this low there is one row, and Restart comes first.
                    let whole = height < 5
                        || lines.iter().any(|line| line.contains(words))
                            && hit.is_none_or(|hit| app.hits.rect_of(hit).is_some());
                    let blank = lines.iter().any(|line| line.trim().is_empty());
                    if restart != stopped || !whole || blank {
                        wrong.push(format!("{name}, {width}x{height}: {lines:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn packed_item_hit_rects_centres_single_short_item() {
        // "@2" alone centred at 41 wide sits at columns [19, 21).
        let rects = packed_item_hit_rects(&[(19, 2)], 0, 41);
        let (hx, hw) = rects[0].expect("hit rect");
        assert!(
            hw >= MIN_ACTIVITY_HIT_W,
            "width {hw} < {MIN_ACTIVITY_HIT_W}"
        );
        assert_eq!((hx, hw), (17, 6));
        // Centred on [19, 21): 2 cells left and 2 cells right of text.
        assert_eq!(hx + hw / 2, 20);
        assert!(hx <= 19 && hx + hw >= 21);
    }

    #[test]
    fn packed_item_hit_rects_splits_gaps_without_overlap() {
        // Two adjacent short items separated by a 2-cell gap: [16, 18) and [20, 22).
        let rects = packed_item_hit_rects(&[(16, 2), (20, 2)], 0, 41);
        let (x0, w0) = rects[0].unwrap();
        let (x1, w1) = rects[1].unwrap();
        assert_eq!((x0, w0), (14, 5));
        assert_eq!((x1, w1), (19, 5));
        assert!(x0 + w0 <= x1, "adjacent rects must not overlap");

        // Three adjacent short items: middle item cannot exceed gap midpoints.
        let three = packed_item_hit_rects(&[(10, 2), (14, 2), (18, 2)], 0, 41);
        let (a0, aw0) = three[0].unwrap();
        let (a1, aw1) = three[1].unwrap();
        let (a2, aw2) = three[2].unwrap();
        assert_eq!((a0, aw0), (8, 5));
        assert_eq!((a1, aw1), (13, 4));
        assert_eq!((a2, aw2), (17, 5));
        assert!(a0 + aw0 <= a1 && a1 + aw1 <= a2);
    }

    #[test]
    fn packed_item_hit_rects_clamps_to_row_edges() {
        // Item flush with left edge.
        let left = packed_item_hit_rects(&[(0, 2)], 0, 41);
        assert_eq!(left[0], Some((0, 5)));

        // Item flush with right edge.
        let right = packed_item_hit_rects(&[(39, 2)], 0, 41);
        assert_eq!(right[0], Some((36, 5)));

        // Row narrower than MIN_ACTIVITY_HIT_W clamps to the row.
        let tiny = packed_item_hit_rects(&[(2, 2)], 2, 5);
        assert_eq!(tiny[0], Some((2, 3)));

        // Monitor left area capped before right-side buttons (row_right = 20).
        let mon = packed_item_hit_rects(&[(1, 2), (18, 2)], 0, 20);
        let (m0x, m0w) = mon[0].unwrap();
        let (m1x, m1w) = mon[1].unwrap();
        assert!(m0x == 0 && m0x + m0w <= m1x && m1x + m1w == 20);
    }

    #[test]
    fn browser_phone_and_monitor_items_share_urgency_order() {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.sync = Some(SyncStatus::Offline);
        let _rec_rx = app.start_test_recording(Duration::from_secs(7));
        app.play_test_sound_in_browser(true, Duration::from_secs(12), Duration::from_secs(45));
        let mut ops = Room::new("ops", "ops", RoomKind::Room);
        ops.unread = 1;
        ops.mention = true;
        ops.mentions = 1;
        let up = Message {
            id: "u1".into(),
            sender: "you".into(),
            body: "pic.png".into(),
            time: "10:00".into(),
            own: true,
            state: SendState::Sending,
            upload: Some((40, 100)),
            ..Message::default()
        };
        ops.messages.push(up);
        app.rooms.push(ops);
        app.bookmarks
            .store
            .add(crate::saved::SavedItem {
                room_id: "rust".into(),
                event_id: "$e1".into(),
                thread: None,
                saved_at: 0,
                remind_at: Some(0),
                done: false,
            })
            .unwrap();
        app.do_not_disturb = true;
        app.page_note = Some("note");
        app.verify.security = Some(crate::matrix::Security {
            identity: crate::matrix::Identity::Present,
            device: crate::matrix::DeviceTrust::Unverified,
            ..Default::default()
        });

        let phone_items = browser_phone_items(&app);
        let monitor_items = browser_monitor_items(&app);
        assert_eq!(phone_items.len(), 10);
        assert_eq!(monitor_items.len(), 10);
        let phone_hits: Vec<Option<HitId>> = phone_items.iter().map(|i| i.hit).collect();
        let monitor_hits: Vec<Option<HitId>> = monitor_items.iter().map(|i| i.hit).collect();
        assert_eq!(phone_hits, monitor_hits);
        assert_eq!(
            phone_hits,
            vec![
                None,                         // connection
                Some(HitId::StatusRecording), // recording
                Some(HitId::StatusPlayback),  // playback
                Some(HitId::AudioSpeed),      // playback speed
                Some(HitId::StatusUpload),    // upload
                Some(HitId::StatusMentions),  // mentions
                Some(HitId::ReminderDue),     // due reminders
                None,                         // DND
                None,                         // page note
                Some(HitId::Do(Action::StartVerification)),
            ]
        );

        // Adding a validated crash note appends it in shared urgency order in both views.
        let note = crate::crash::format_note(
            Platform::Browser,
            crate::crash::CrashPart::WebShell,
            Some("1.7.0+717c556"),
            Some("wasm32-unknown-unknown"),
            Some("web/src/shell.rs"),
            Some(42),
            Some(1_797_430_925),
        );
        app.set_crash_note(Some(note));
        let phone_with = browser_phone_items(&app);
        let monitor_with = browser_monitor_items(&app);
        assert_eq!(phone_with.len(), 11);
        assert_eq!(monitor_with.len(), 11);
        assert_eq!(phone_with[10].hit, Some(HitId::CrashNoteView));
        assert_eq!(monitor_with[10].hit, Some(HitId::CrashNoteView));

        // A session that could not be saved takes the note's place and keeps the crash
        // item in both views.
        app.session_unsaved = true;
        for items in [browser_phone_items(&app), browser_monitor_items(&app)] {
            assert_eq!(items.len(), 11);
            assert_eq!(
                items[8].short,
                vec![("session not saved: trying again".to_owned(), Role::Banner)]
            );
            assert_eq!(items[10].hit, Some(HitId::CrashNoteView));
        }
    }
}
