//! Browser notifications while the app is open (docs/WEB-PHASE-2.md §2), apart from
//! the DOM so the formatting, opaque tags, click-message parsing and fallback once-guard
//! are tested natively.
//!
//! Title and body come from the engine's own `title_and_text` and
//! `reminder_title_and_text`, so the browser shows the same words as the terminal and
//! honours the `notification_preview` setting. Privacy: `Debug` implementations never
//! print room names, senders, message text, notification tags, room IDs, event IDs or
//! thread IDs.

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
/// Message type posted by `sw.js` over a `MessageChannel` to find the window owning the
/// live session.
pub const PROBE_MESSAGE_TYPE: &str = "notice-probe";
/// Notification tag shared by combined multi-reminder notifications.
pub const REMINDERS_TAG: &str = "mr-reminders";

/// Upper bound on Matrix room/event IDs per the Matrix spec (Common Identifier Format).
const MAX_ID_BYTES: usize = 255;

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
    /// Opaque tag grouping notifications of one room (or one reminder) so later notices
    /// replace earlier ones (`renotify: true`) and opening a room clears its notice.
    pub tag: String,
    pub data: NoticeData,
}

/// Hand-written: title, body, tag and IDs stay out of logs.
impl fmt::Debug for PreparedNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedNotice")
            .field("title_bytes", &self.title.len())
            .field("body_bytes", &self.body.len())
            .field("has_tag", &!self.tag.is_empty())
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

/// Opaque per-room notification tag (`mr-room-<32 hex>`): deterministic for one room ID,
/// never contains the raw room ID, and never collides with reminder tags.
pub fn room_tag(room_id: &str) -> String {
    format!("mr-room-{}", opaque_hash("room", room_id, ""))
}

/// Opaque per-reminder notification tag (`mr-rem-<32 hex>`): separate namespace from
/// [`room_tag`] so opening a room or receiving a regular room message never clears due
/// reminders.
pub fn reminder_tag(room_id: &str, event_id: Option<&str>) -> String {
    format!(
        "mr-rem-{}",
        opaque_hash("reminder", room_id, event_id.unwrap_or(""))
    )
}

/// Turns the engine's [`ReadyNotices`] into browser notifications, honouring `mode` and
/// `preview`. Returns nothing when notifications are off.
pub fn prepare_ready(ready: &ReadyNotices) -> Vec<PreparedNotice> {
    match ready.mode {
        NotifyMode::Off => return Vec::new(),
        // `NotifyMode::Terminal` is hidden in the browser's settings UI, so it can only
        // arrive from an imported terminal `config.toml`; keeping it active here avoids
        // silently disabling notifications for an imported config.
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
    let tag = room_tag(&notice.room_id);
    PreparedNotice {
        title,
        body,
        tag,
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
    let (tag, data) = if due.count > 1 {
        (
            REMINDERS_TAG.to_owned(),
            NoticeData {
                kind: NoticeKind::Reminders,
                room_id: String::new(),
                event_id: None,
                thread: None,
            },
        )
    } else {
        let event_id = due.event.as_ref().map(|(id, _)| id.clone());
        let tag = reminder_tag(&due.notice.room_id, event_id.as_deref());
        (
            tag,
            NoticeData {
                kind: NoticeKind::Reminder,
                room_id: due.notice.room_id.clone(),
                event_id,
                thread: due.event.as_ref().and_then(|(_, thread)| thread.clone()),
            },
        )
    };
    PreparedNotice {
        title,
        body,
        tag,
        data,
    }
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
/// `navigator.serviceWorker` (or read from a fallback `Notification`'s `data`). Rejects
/// unknown message types, malformed Matrix IDs (`!` for rooms, `$` for events/threads,
/// at most 255 bytes), and empty room IDs on room/single-reminder clicks. For a plain
/// notice, an invalid `thread` field is ignored rather than rejecting the room click.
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
            let room_id = valid_room_id(room_id?)?;
            // A plain notice opens the room only (`event: None`); an invalid `thread`
            // value is ignored rather than dropping the click.
            let _ = thread;
            Some(NoticeClick {
                room_id: room_id.to_owned(),
                event: None,
            })
        }
        NoticeKind::Reminder => {
            let room_id = valid_room_id(room_id?)?;
            let event_id = match event_id {
                Some(id) if !id.is_empty() => Some(valid_event_id(id)?.to_owned()),
                Some(_) | None => None,
            };
            let thread = match thread {
                Some(id) if !id.is_empty() => Some(valid_event_id(id)?.to_owned()),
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

/// What to tell the user and console when notifications could not be shown (after waiting
/// for `navigator.serviceWorker.ready` if supported, and after `new Notification` failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackNote {
    /// `navigator.serviceWorker` exists, but the worker could not be started (or never
    /// became ready) and `new Notification` threw.
    WorkerFailed,
    /// `navigator.serviceWorker` is absent and `new Notification` threw.
    Unavailable,
}

impl FallbackNote {
    /// Static console line kind (never raw browser error text).
    pub fn log_kind(self) -> &'static str {
        match self {
            FallbackNote::WorkerFailed => "notifications could not start the app's service worker",
            FallbackNote::Unavailable => "notifications are not available without a service worker",
        }
    }

    pub fn worker_failed(self) -> bool {
        match self {
            FallbackNote::WorkerFailed => true,
            FallbackNote::Unavailable => false,
        }
    }
}

/// Tracks one-time notification delivery failures so a browser that refuses page-level
/// `new Notification` (when the service worker is absent or failed to start) or rejects
/// `showNotification` logs and notifies the user at most once instead of repeating on
/// every incoming message.
#[derive(Debug, Default)]
pub struct DeliveryState {
    fallback_failed_reported: bool,
    worker_failed_reported: bool,
}

impl DeliveryState {
    /// Records that fallback `new Notification` failed (after any worker wait).
    /// Returns `Some` only on the first failure.
    pub fn on_fallback_failed(&mut self, worker_supported: bool) -> Option<FallbackNote> {
        if self.fallback_failed_reported {
            return None;
        }
        self.fallback_failed_reported = true;
        Some(if worker_supported {
            FallbackNote::WorkerFailed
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

/// Two-lane 128-bit domain-separated opaque hash (FNV-1a + SplitMix64 avalanche),
/// formatted as 32 lowercase hex characters. Deterministic across platforms without extra
/// dependencies; never exposes the input ID.
fn opaque_hash(domain: &str, a: &str, b: &str) -> String {
    fn lane(seed: u64, prime: u64, domain: &str, a: &str, b: &str) -> u64 {
        let mut h = seed;
        for part in [domain.as_bytes(), a.as_bytes(), b.as_bytes()] {
            for &byte in &(part.len() as u64).to_le_bytes() {
                h ^= u64::from(byte);
                h = h.wrapping_mul(prime);
            }
            for &byte in part {
                h ^= u64::from(byte);
                h = h.wrapping_mul(prime);
            }
            h ^= 0xff;
            h = h.wrapping_mul(prime);
        }
        // SplitMix64 finalizer for full bit diffusion.
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    }
    let hi = lane(0xcbf2_9ce4_8422_2325, 0x0000_0100_0000_01b3, domain, a, b);
    let lo = lane(0x8422_2325_cbf2_9ce4, 0x9e37_79b1_85eb_ca87, domain, b, a);
    format!("{hi:016x}{lo:016x}")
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

/// Removes control characters, invisible bidi overrides and zero-width/soft-hyphen format
/// characters (`U+200B`, `U+2060..=U+2064`, `U+FEFF`, `U+00AD`) from plain notification
/// text while keeping normal punctuation (`<`, `>`, `&`) and script/emoji joiners
/// (`U+200C` ZWNJ, `U+200D` ZWJ) untouched.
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
            '\u{00ad}'
                | '\u{061c}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn valid_sigil_id(id: &str, sigil: char) -> Option<&str> {
    if id.len() < 2
        || id.len() > MAX_ID_BYTES
        || !id.starts_with(sigil)
        || id.chars().any(|c| c.is_whitespace() || is_unsafe_char(c))
    {
        return None;
    }
    Some(id)
}

fn valid_room_id(id: &str) -> Option<&str> {
    valid_sigil_id(id, '!')
}

fn valid_event_id(id: &str) -> Option<&str> {
    valid_sigil_id(id, '$')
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
        assert_eq!(prepared.tag, room_tag("!room:example.org"));
        assert!(prepared.tag.starts_with("mr-room-"));
        assert!(!prepared.tag.contains("!room"));
        assert!(!prepared.tag.contains("example.org"));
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
    fn opaque_tags_group_per_room_and_keep_reminders_separate() {
        let r1 = room_tag("!alpha:example.org");
        let r2 = room_tag("!beta:example.org");
        assert_eq!(r1, room_tag("!alpha:example.org"));
        assert_ne!(r1, r2);
        assert!(r1.starts_with("mr-room-") && r1.len() == "mr-room-".len() + 32);
        assert!(!r1.contains("alpha") && !r1.contains("example.org"));

        let rem1 = reminder_tag("!alpha:example.org", Some("$ev1"));
        let rem2 = reminder_tag("!alpha:example.org", Some("$ev2"));
        assert_ne!(rem1, r1);
        assert_ne!(rem1, rem2);
        assert!(rem1.starts_with("mr-rem-"));
        assert!(!rem1.contains("alpha") && !rem1.contains("ev1"));
        assert_ne!(REMINDERS_TAG, r1);
        assert_ne!(REMINDERS_TAG, rem1);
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
    fn empty_whitespace_control_and_invisible_characters_are_sanitized() {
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

        // Zero-width space, word joiner/invisible math ops (U+2060..=U+2064), BOM (U+FEFF),
        // and soft hyphen (U+00AD) are stripped, while ZWNJ (U+200C) and ZWJ (U+200D) stay
        // intact so scripts and emoji sequences render properly.
        let invis = "a\u{200b}b\u{2060}c\u{2061}d\u{2062}e\u{2063}f\u{2064}g\u{feff}h\u{00ad}i \
             \u{0645}\u{06cc}\u{200c}\u{062e}\u{0648}\u{0627}\u{0647}\u{0645} \
             \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let cleaned = sanitize_plain(invis);
        assert_eq!(
            cleaned,
            "abcdefghi \u{0645}\u{06cc}\u{200c}\u{062e}\u{0648}\u{0627}\u{0647}\u{0645} \
             \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"
        );
        assert!(cleaned.contains('\u{200c}'));
        assert!(cleaned.contains('\u{200d}'));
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
        assert_eq!(shown.tag, reminder_tag("!room:example.org", Some("$ev1")));
        assert_ne!(shown.tag, room_tag("!room:example.org"));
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
            assert_eq!(prepared.tag, REMINDERS_TAG);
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
    }

    #[test]
    fn imported_terminal_mode_stays_enabled_in_browser() {
        // Browser settings hide `NotifyMode::Terminal`; only an imported terminal
        // `config.toml` can set it, so it stays active rather than silently turning off.
        let ready = ReadyNotices {
            items: vec![(
                sample_notice("Rust", "ann", "from imported config", false),
                NotifyIcon::Generic,
            )],
            mode: NotifyMode::Terminal,
            preview: true,
            reminders: Vec::new(),
        };
        let prepared = prepare_ready(&ready);
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].title, "ann in Rust");
    }

    #[test]
    fn parse_click_message_validates_shape_and_matrix_ids() {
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

        // Plain notice ignores an invalid thread value instead of rejecting the room click.
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some("!abc:example.org"),
                None,
                Some("not-a-valid-thread\nid"),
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

        // Rejects wrong type, unknown kind, missing/empty room_id, wrong sigils,
        // whitespace/control chars, and IDs exceeding 255 bytes.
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
            parse_click_message(Some("notice-click"), Some("notice"), Some("!"), None, None),
            None
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some("#alias:example.org"),
                None,
                None,
            ),
            None
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some("room-no-sigil"),
                None,
                None,
            ),
            None
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("reminder"),
                Some("!abc:example.org"),
                Some("no-dollar-sigil"),
                None,
            ),
            None
        );
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("reminder"),
                Some("!abc:example.org"),
                Some("$ev:example.org"),
                Some("bad-thread-sigil"),
            ),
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
                Some("!bad id"),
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
        let max_ok = format!("!{}", "a".repeat(MAX_ID_BYTES - 1));
        assert!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some(&max_ok),
                None,
                None
            )
            .is_some()
        );
        let too_long = format!("!{}", "a".repeat(MAX_ID_BYTES));
        assert_eq!(
            parse_click_message(
                Some("notice-click"),
                Some("notice"),
                Some(&too_long),
                None,
                None
            ),
            None
        );
    }

    #[test]
    fn fallback_and_worker_failures_report_at_most_once() {
        let mut failed = DeliveryState::default();
        assert_eq!(
            failed.on_fallback_failed(true),
            Some(FallbackNote::WorkerFailed)
        );
        assert_eq!(failed.on_fallback_failed(true), None);
        assert_eq!(failed.on_fallback_failed(false), None);
        assert!(FallbackNote::WorkerFailed.worker_failed());
        assert!(!FallbackNote::Unavailable.worker_failed());

        let mut unavailable = DeliveryState::default();
        assert_eq!(
            unavailable.on_fallback_failed(false),
            Some(FallbackNote::Unavailable)
        );
        assert_eq!(unavailable.on_fallback_failed(false), None);

        // Worker rejection logs once until a notification succeeds again.
        assert!(failed.on_worker_rejected());
        assert!(!failed.on_worker_rejected());
        failed.on_worker_shown();
        assert!(failed.on_worker_rejected());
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
            prepared.tag.as_str(),
        ] {
            assert!(!dumped.contains(secret), "{dumped}");
        }
    }
}
