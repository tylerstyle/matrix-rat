//! Browser notifications while the app is open (docs/WEB-PHASE-2.md §2), apart from
//! the DOM so the formatting, click-message parsing and fallback once-guard are tested
//! natively.
//!
//! Title and body come from the engine's own `title_and_text` and
//! `reminder_title_and_text`, so the browser shows the same words as the terminal and
//! honours the `notification_preview` setting. Privacy: `Debug` implementations never
//! print room names, senders, message text, room IDs, event IDs or thread IDs.

use std::fmt;

use matrix_rat_engine::engine::{
    DueReminder, Notice, NotifyMode, ReadyNotices, reminder_title_and_text, title_and_text,
};

/// App icon passed to `showNotification` (`assets/icon.svg` rendered at 192 px).
pub const ICON_PATH: &str = "icons/icon-192.png";
/// Monochrome status-bar badge passed to `showNotification` (white-on-transparent
/// `assets/icon-outline.svg` rendered at 96 px).
pub const BADGE_PATH: &str = "icons/badge-96.png";
/// Message type posted by `sw.js` (`notificationclick`) to the page.
pub const CLICK_MESSAGE_TYPE: &str = "notice-click";

/// Upper bound on Matrix IDs carried across the worker message boundary.
const MAX_ID_BYTES: usize = 1024;

/// What kind of notification was shown, carried in `NotificationOptions.data` so a click
/// can distinguish a room notice, a single reminder and a combined multi-reminder notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// A new message, mention or invitation in a room.
    Notice,
    /// One saved-message reminder that came due.
    Reminder,
    /// Several saved-message reminders folded into one notification (opens Saved list).
    Reminders,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeKind::Notice => "notice",
            NoticeKind::Reminder => "reminder",
            NoticeKind::Reminders => "reminders",
        }
    }

    fn from_wire(value: Option<&str>) -> Option<Self> {
        match value {
            None | Some("notice") => Some(NoticeKind::Notice),
            Some("reminder") => Some(NoticeKind::Reminder),
            Some("reminders") => Some(NoticeKind::Reminders),
            Some(_) => None,
        }
    }
}

/// Structured payload attached to a browser notification (`options.data`) and returned
/// by `sw.js` when the user clicks it.
#[derive(Clone, PartialEq, Eq)]
pub struct NoticeData {
    pub kind: NoticeKind,
    /// Room ID to open; empty only for [`NoticeKind::Reminders`].
    pub room_id: String,
    /// For [`NoticeKind::Reminder`]: the saved message's event ID.
    pub event_id: Option<String>,
    /// Thread root event ID, when the notice or reminder belongs to a thread.
    pub thread: Option<String>,
}

/// Hand-written: room, event and thread IDs stay out of logs.
impl fmt::Debug for NoticeData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoticeData")
            .field("kind", &self.kind)
            .field("has_room", &!self.room_id.is_empty())
            .field("has_event", &self.event_id.is_some())
            .field("has_thread", &self.thread.is_some())
            .finish()
    }
}

/// A notification ready to hand to `ServiceWorkerRegistration.showNotification` (or the
/// `new Notification` fallback).
#[derive(Clone, PartialEq, Eq)]
pub struct PreparedNotice {
    pub title: String,
    pub body: String,
    pub data: NoticeData,
}

/// Hand-written: title, body and IDs stay out of logs.
impl fmt::Debug for PreparedNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedNotice")
            .field("title_bytes", &self.title.len())
            .field("body_bytes", &self.body.len())
            .field("data", &self.data)
            .finish()
    }
}

/// Validated target of a clicked notification, ready for
/// `App::on_matrix(MatrixEvent::NoticeClicked { .. })`.
#[derive(Clone, PartialEq, Eq)]
pub struct NoticeClick {
    /// The room to open, or empty for a combined multi-reminder notification (which opens
    /// the saved messages list).
    pub room_id: String,
    /// For a single reminder: `(event_id, thread)`.
    pub event: Option<(String, Option<String>)>,
}

/// Hand-written: room, event and thread IDs stay out of logs.
impl fmt::Debug for NoticeClick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoticeClick")
            .field("has_room", &!self.room_id.is_empty())
            .field("has_event", &self.event.is_some())
            .finish()
    }
}

/// Turns the engine's [`ReadyNotices`] into browser notifications, honouring `mode` and
/// `preview`. Returns nothing when notifications are off.
pub fn prepare_ready(ready: &ReadyNotices) -> Vec<PreparedNotice> {
    match ready.mode {
        NotifyMode::Off => return Vec::new(),
        NotifyMode::Auto | NotifyMode::Desktop | NotifyMode::Terminal => {}
    }
    let mut out = Vec::with_capacity(ready.items.len() + ready.reminders.len());
    for (notice, _icon) in &ready.items {
        out.push(prepare_notice(notice, ready.preview));
    }
    for (due, _icon) in &ready.reminders {
        out.push(prepare_reminder(due, ready.preview));
    }
    out
}

/// Formats a room/DM message or invitation notice for browser notifications, matching
/// the terminal's `title_and_text` (no HTML escaping: browser notifications take plain
/// text).
pub fn prepare_notice(notice: &Notice, preview: bool) -> PreparedNotice {
    let cleaned = sanitize_notice(notice);
    let (raw_title, raw_body) = title_and_text(&cleaned, preview);
    let title = clean_title(&raw_title);
    let body = sanitize_plain(&raw_body);
    PreparedNotice {
        title,
        body,
        data: NoticeData {
            kind: NoticeKind::Notice,
            room_id: notice.room_id.clone(),
            event_id: None,
            thread: notice.thread.clone(),
        },
    }
}

/// Formats a due-reminder notice for browser notifications, matching the terminal's
/// `reminder_title_and_text`.
pub fn prepare_reminder(due: &DueReminder, preview: bool) -> PreparedNotice {
    let cleaned = DueReminder {
        notice: sanitize_notice(&due.notice),
        event: due.event.clone(),
        count: due.count,
    };
    let (raw_title, raw_body) = reminder_title_and_text(&cleaned, preview);
    let title = clean_title(&raw_title);
    let body = sanitize_plain(&raw_body);
    let data = if due.count > 1 {
        NoticeData {
            kind: NoticeKind::Reminders,
            room_id: String::new(),
            event_id: None,
            thread: None,
        }
    } else {
        NoticeData {
            kind: NoticeKind::Reminder,
            room_id: due.notice.room_id.clone(),
            event_id: due.event.as_ref().map(|(id, _)| id.clone()),
            thread: due.event.as_ref().and_then(|(_, thread)| thread.clone()),
        }
    };
    PreparedNotice { title, body, data }
}

/// Builds a [`NoticeClick`] from the [`NoticeData`] attached to a fallback `Notification`.
pub fn click_from_data(data: &NoticeData) -> Option<NoticeClick> {
    parse_click_message(
        Some(CLICK_MESSAGE_TYPE),
        Some(data.kind.as_str()),
        Some(data.room_id.as_str()),
        data.event_id.as_deref(),
        data.thread.as_deref(),
    )
}

/// Validates and parses a click message posted by `sw.js` (`notificationclick`) onto
/// `navigator.serviceWorker`. Rejects unknown message types, malformed IDs and empty
/// room IDs on room/single-reminder clicks.
pub fn parse_click_message(
    msg_type: Option<&str>,
    kind: Option<&str>,
    room_id: Option<&str>,
    event_id: Option<&str>,
    thread: Option<&str>,
) -> Option<NoticeClick> {
    if msg_type != Some(CLICK_MESSAGE_TYPE) {
        return None;
    }
    let kind = NoticeKind::from_wire(kind)?;
    match kind {
        NoticeKind::Notice => {
            let room_id = valid_nonempty_id(room_id?)?;
            if let Some(thread) = thread {
                valid_optional_id(thread)?;
            }
            Some(NoticeClick {
                room_id: room_id.to_owned(),
                event: None,
            })
        }
        NoticeKind::Reminder => {
            let room_id = valid_nonempty_id(room_id?)?;
            let event_id = match event_id {
                Some(id) if !id.is_empty() => Some(valid_nonempty_id(id)?.to_owned()),
                Some(_) | None => None,
            };
            let thread = match thread {
                Some(id) if !id.is_empty() => Some(valid_nonempty_id(id)?.to_owned()),
                Some(_) | None => None,
            };
            Some(NoticeClick {
                room_id: room_id.to_owned(),
                event: event_id.map(|id| (id, thread)),
            })
        }
        NoticeKind::Reminders => {
            if room_id.is_some_and(|id| !id.is_empty()) {
                return None;
            }
            Some(NoticeClick {
                room_id: String::new(),
                event: None,
            })
        }
    }
}

/// What to tell the user and console when `new Notification` fails while no active
/// service worker registration is available yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackNote {
    /// `navigator.serviceWorker` exists, so notifications will work once the worker is
    /// active (for example after reload on Android Chrome's first visit).
    WorkerPending,
    /// `navigator.serviceWorker` is absent and `new Notification` threw.
    Unavailable,
}

impl FallbackNote {
    /// Static console line kind (never raw browser error text).
    pub fn log_kind(self) -> &'static str {
        match self {
            FallbackNote::WorkerPending => {
                "notifications need the service worker before they can be shown"
            }
            FallbackNote::Unavailable => "notifications are not available without a service worker",
        }
    }

    pub fn worker_pending(self) -> bool {
        match self {
            FallbackNote::WorkerPending => true,
            FallbackNote::Unavailable => false,
        }
    }
}

/// Tracks one-time notification delivery failures so a browser that refuses page-level
/// `new Notification` (Android Chrome before the worker activates) or rejects
/// `showNotification` logs and notifies the user at most once instead of repeating on
/// every incoming message.
#[derive(Debug, Default)]
pub struct DeliveryState {
    fallback_failed_reported: bool,
    worker_failed_reported: bool,
}

impl DeliveryState {
    /// Records that fallback `new Notification` failed (no active worker registration).
    /// Returns `Some` only on the first failure.
    pub fn on_fallback_failed(&mut self, worker_supported: bool) -> Option<FallbackNote> {
        if self.fallback_failed_reported {
            return None;
        }
        self.fallback_failed_reported = true;
        Some(if worker_supported {
            FallbackNote::WorkerPending
        } else {
            FallbackNote::Unavailable
        })
    }

    /// Records that `ServiceWorkerRegistration.showNotification` rejected.
    /// Returns `true` only on the first failure since the last successful show.
    pub fn on_worker_rejected(&mut self) -> bool {
        if self.worker_failed_reported {
            return false;
        }
        self.worker_failed_reported = true;
        true
    }

    /// Records that `ServiceWorkerRegistration.showNotification` succeeded.
    pub fn on_worker_shown(&mut self) {
        self.worker_failed_reported = false;
    }
}

fn sanitize_notice(notice: &Notice) -> Notice {
    Notice {
        room_id: notice.room_id.clone(),
        room: sanitize_plain(&notice.room),
        sender: sanitize_plain(&notice.sender),
        body: sanitize_plain(&notice.body),
        highlight: notice.highlight,
        thread: notice.thread.clone(),
    }
}

fn clean_title(raw: &str) -> String {
    let cleaned = sanitize_plain(raw);
    if cleaned.trim().is_empty() {
        "matrix-rat".to_owned()
    } else {
        cleaned
    }
}

/// Removes control characters and invisible bidi overrides from plain notification text
/// while keeping normal punctuation (`<`, `>`, `&`) untouched.
fn sanitize_plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' | '\r' | '\t' => out.push(' '),
            c if is_unsafe_char(c) => {}
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200e}'
                | '\u{200f}'
                | '\u{061c}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{2028}'
                | '\u{2029}'
        )
}

fn valid_nonempty_id(id: &str) -> Option<&str> {
    if id.is_empty() || id.len() > MAX_ID_BYTES || id.chars().any(is_unsafe_char) {
        return None;
    }
    Some(id)
}

fn valid_optional_id(id: &str) -> Option<&str> {
    if id.is_empty() {
        return Some(id);
    }
    valid_nonempty_id(id)
}

#[cfg(test)]
mod tests {
    use matrix_rat_engine::engine::NotifyIcon;

    use super::*;

    fn sample_notice(room: &str, sender: &str, body: &str, highlight: bool) -> Notice {
        Notice {
            room_id: "!room:example.org".to_owned(),
            room: room.to_owned(),
            sender: sender.to_owned(),
            body: body.to_owned(),
            highlight,
            thread: None,
        }
    }

    #[test]
    fn group_and_direct_notices_match_terminal_formatting() {
        let group = sample_notice("Rust", "ann", "hello <world> & friends", false);
        let prepared = prepare_notice(&group, true);
        assert_eq!(prepared.title, "ann in Rust");
        assert_eq!(prepared.body, "hello <world> & friends");
        assert_eq!(prepared.data.kind, NoticeKind::Notice);
        assert_eq!(prepared.data.room_id, "!room:example.org");
        assert_eq!(prepared.data.event_id, None);
        assert_eq!(prepared.data.thread, None);

        // Direct chat: room name equals sender -> no "ann in ann".
        let dm = sample_notice("ann", "ann", "direct hi", false);
        let prepared = prepare_notice(&dm, true);
        assert_eq!(prepared.title, "ann");
        assert_eq!(prepared.body, "direct hi");

        // Invitation / empty sender: room name only.
        let invite = sample_notice("Lounge", "", "You are invited to this room", false);
        assert_eq!(prepare_notice(&invite, true).title, "Lounge");

        // Thread root is carried in structured data.
        let mut threaded = sample_notice("Rust", "bob", "in thread", false);
        threaded.thread = Some("$root:example.org".to_owned());
        assert_eq!(
            prepare_notice(&threaded, true).data.thread.as_deref(),
            Some("$root:example.org")
        );
    }

    #[test]
    fn preview_off_hides_sender_room_and_message_text() {
        let secret = sample_notice("Secret Room", "alice", "top secret payload", false);
        let prepared = prepare_notice(&secret, false);
        assert_eq!(prepared.title, "matrix-rat");
        assert_eq!(prepared.body, "New message");
        assert!(!prepared.title.contains("Secret") && !prepared.title.contains("alice"));
        assert!(!prepared.body.contains("top secret"));
        // Room ID stays in data so clicking still opens the room.
        assert_eq!(prepared.data.room_id, "!room:example.org");

        let mention = sample_notice("Secret Room", "alice", "@you look", true);
        let prepared = prepare_notice(&mention, false);
        assert_eq!(prepared.title, "matrix-rat");
        assert_eq!(prepared.body, "You were mentioned");
    }

    #[test]
    fn empty_whitespace_and_control_characters_are_sanitized() {
        let empty = sample_notice("   ", "  ", "   ", false);
        let prepared = prepare_notice(&empty, true);
        assert_eq!(prepared.title, "matrix-rat");
        assert_eq!(prepared.body, "");

        let blank_sender = sample_notice("Rust", "   ", "hi", false);
        assert_eq!(prepare_notice(&blank_sender, true).title, "Rust");

        let dirty = sample_notice(
            "Room\x1b[31m\u{202e}",
            "bob\n\t",
            "line1\nline2\x07\u{202e}",
            false,
        );
        let prepared = prepare_notice(&dirty, true);
        assert!(!prepared.title.contains('\x1b'));
        assert!(!prepared.title.contains('\u{202e}'));
        assert!(!prepared.title.contains('\n'));
        assert_eq!(prepared.body, "line1 line2");
    }

    #[test]
    fn reminders_format_for_single_and_multiple_and_respect_preview() {
        let single = DueReminder {
            notice: sample_notice("Rust", "ann", "review PR", false),
            event: Some(("$ev1".to_owned(), Some("$th1".to_owned()))),
            count: 1,
        };
        let shown = prepare_reminder(&single, true);
        assert_eq!(shown.title, "Reminder: Rust");
        assert_eq!(shown.body, "ann: review PR");
        assert_eq!(shown.data.kind, NoticeKind::Reminder);
        assert_eq!(shown.data.room_id, "!room:example.org");
        assert_eq!(shown.data.event_id.as_deref(), Some("$ev1"));
        assert_eq!(shown.data.thread.as_deref(), Some("$th1"));

        let hidden = prepare_reminder(&single, false);
        assert_eq!(hidden.title, "matrix-rat");
        assert_eq!(hidden.body, "A reminder is due");

        let many = DueReminder {
            notice: sample_notice("Rust", "ann", "secret", false),
            event: None,
            count: 4,
        };
        for preview in [true, false] {
            let prepared = prepare_reminder(&many, preview);
            assert_eq!(prepared.title, "matrix-rat");
            assert_eq!(prepared.body, "4 reminders are due");
            assert_eq!(prepared.data.kind, NoticeKind::Reminders);
            assert!(prepared.data.room_id.is_empty());
            assert_eq!(prepared.data.event_id, None);
        }
    }

    #[test]
    fn prepare_ready_honours_notify_mode() {
        let make = |mode| ReadyNotices {
            items: vec![(
                sample_notice("Rust", "ann", "hi", false),
                NotifyIcon::Generic,
            )],
            mode,
            preview: true,
            reminders: vec![(
                DueReminder {
                    notice: sample_notice("Rust", "ann", "later", false),
                    event: Some(("$ev".to_owned(), None)),
                    count: 1,
                },
                NotifyIcon::Generic,
            )],
        };
        assert!(prepare_ready(&make(NotifyMode::Off)).is_empty());
        assert_eq!(prepare_ready(&make(NotifyMode::Auto)).len(), 2);
        assert_eq!(prepare_ready(&make(NotifyMode::Desktop)).len(), 2);
        assert_eq!(prepare_ready(&make(NotifyMode::Terminal)).len(), 2);
    }

    #[test]
    fn parse_click_message_validates_shape_and_ids() {
        // Regular room notice (with and without explicit kind, with optional thread).
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some("!abc:example.org"),
                None,
                Some("$th:example.org"),
            ),
            Some(NoticeClick {
                room_id: "!abc:example.org".to_owned(),
                event: None,
            })
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                None,
                Some("!abc:example.org"),
                None,
                None,
            ),
            Some(NoticeClick {
                room_id: "!abc:example.org".to_owned(),
                event: None,
            })
        );

        // Single reminder with event and thread.
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("reminder"),
                Some("!abc:example.org"),
                Some("$ev:example.org"),
                Some("$th:example.org"),
            ),
            Some(NoticeClick {
                room_id: "!abc:example.org".to_owned(),
                event: Some((
                    "$ev:example.org".to_owned(),
                    Some("$th:example.org".to_owned())
                )),
            })
        );

        // Multi-reminder (empty room_id opens Saved list).
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("reminders"),
                Some(""),
                None,
                None
            ),
            Some(NoticeClick {
                room_id: String::new(),
                event: None,
            })
        );

        // Rejects wrong type, unknown kind, missing/empty room_id, control chars, oversized IDs.
        assert_eq!(
            parse_click_message(Some("other"), Some("notice"), Some("!a"), None, None),
            None
        );
        assert_eq!(
            parse_click_message(None, Some("notice"), Some("!a"), None, None),
            None
        );
        assert_eq!(
            parse_click_message(Some("notice-click"), Some("bogus"), Some("!a"), None, None),
            None
        );
        assert_eq!(
            parse_click_message(Some("notice-click"), Some("notice"), Some(""), None, None),
            None
        );
        assert_eq!(
            parse_click_message(Some("notice-click"), Some("notice"), None, None, None),
            None
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("reminders"),
                Some("!unexpected"),
                None,
                None,
            ),
            None
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some("!bad\nid"),
                None,
                None,
            ),
            None
        );
        let huge = format!("!{}", "a".repeat(MAX_ID_BYTES));
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some(&huge),
                None,
                None
            ),
            None
        );
    }

    #[test]
    fn fallback_and_worker_failures_report_at_most_once() {
        let mut pending = DeliveryState::default();
        assert_eq!(
            pending.on_fallback_failed(true),
            Some(FallbackNote::WorkerPending)
        );
        assert_eq!(pending.on_fallback_failed(true), None);
        assert_eq!(pending.on_fallback_failed(false), None);
        assert!(FallbackNote::WorkerPending.worker_pending());
        assert!(!FallbackNote::Unavailable.worker_pending());

        let mut unavailable = DeliveryState::default();
        assert_eq!(
            unavailable.on_fallback_failed(false),
            Some(FallbackNote::Unavailable)
        );
        assert_eq!(unavailable.on_fallback_failed(false), None);

        // Worker rejection logs once until a notification succeeds again.
        assert!(pending.on_worker_rejected());
        assert!(!pending.on_worker_rejected());
        pending.on_worker_shown();
        assert!(pending.on_worker_rejected());
    }

    #[test]
    fn debug_output_never_leaks_private_fields() {
        let notice = sample_notice("SecretRoom", "SecretSender", "SecretBody", false);
        let prepared = prepare_notice(&notice, true);
        let click = click_from_data(&prepared.data).unwrap();
        let dumped = format!("{prepared:?} {click:?}");
        for secret in [
            "SecretRoom",
            "SecretSender",
            "SecretBody",
            "!room:example.org",
        ] {
            assert!(!dumped.contains(secret), "{dumped}");
        }
    }
}
