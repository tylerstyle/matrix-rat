//! Browser notifications while the app is open (docs/developers/WEB-PHASE-2.md §2), apart from
//! the DOM so the formatting, opaque tags, click-message parsing and fallback once-guard
//! are tested natively.
//!
//! Title and body come from the engine's own `title_and_text` and
//! `reminder_title_and_text`, so the browser shows the same words as the terminal and
//! honours the `notification_preview` setting. Privacy: `Debug` implementations never
//! print room names, senders, message text, notification tags, room IDs, event IDs or
//! thread IDs.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use matrix_rat_engine::engine::{
    DueReminder, Notice, NotificationFailure, NotifyMode, ReadyNotices, reminder_title_and_text,
    title_and_text,
};
use sha2::Sha256;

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
/// `localStorage` key storing the per-session random 32-byte key (64 hex chars) used to
/// compute keyed notification tags (`mr-room-…` / `mr-rem-…`). Removed on logout.
pub const NOTICE_KEY_STORAGE: &str = "mr.notice_key";
/// Byte length of the per-session HMAC-SHA256 notification tag key.
pub const NOTICE_KEY_BYTES: usize = 32;

/// Encodes a 32-byte notification tag key as 64 lowercase hex characters.
pub fn encode_notice_key(key: &[u8; NOTICE_KEY_BYTES]) -> String {
    let mut out = String::with_capacity(NOTICE_KEY_BYTES * 2);
    for &b in key {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Parses a 64-character hex notification tag key read from `localStorage`.
pub fn parse_notice_key(raw: &str) -> Option<[u8; NOTICE_KEY_BYTES]> {
    let bytes = raw.as_bytes();
    if bytes.len() != NOTICE_KEY_BYTES * 2 {
        return None;
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; NOTICE_KEY_BYTES];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_val(bytes[i * 2])?;
        let lo = hex_val(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

/// Outcome of reading `mr.notice_key` from `localStorage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageRead {
    /// Storage is readable and held a value.
    Present(String),
    /// Storage is readable and held no value (absent or removed on logout/session end).
    Missing,
    /// Storage is unavailable or threw (e.g. disabled storage / privacy restriction).
    Refused,
}

/// Per-tab resolver for the HMAC-SHA256 notification tag key (`mr.notice_key`).
///
/// Always reads `localStorage` first so a session end (`SessionEnd::Expired` / logout)
/// or external removal takes effect immediately without a page reload. Falls back to the
/// in-tab memory cache ONLY when `localStorage` is refused/unwritable, and drops that
/// cache on `LoggedOut` / `NeedLogin` / session stop. Never synthesizes a weak key when
/// `crypto.getRandomValues` is unavailable: returns `None` so notifications are shown
/// without tags.
#[derive(Default)]
pub struct NoticeKeyStore {
    fallback_cache: Option<[u8; NOTICE_KEY_BYTES]>,
    storage_refused: bool,
}

impl NoticeKeyStore {
    /// Drops any in-tab fallback key (called on `LoggedOut`, `NeedLogin`, and shell stop).
    pub fn clear(&mut self) {
        self.fallback_cache = None;
        self.storage_refused = false;
    }

    /// Reads an existing notification tag key without creating one.
    /// Reads storage first; uses the in-tab cache only when storage is refused.
    pub fn existing(
        &mut self,
        read: impl FnOnce() -> StorageRead,
    ) -> Option<[u8; NOTICE_KEY_BYTES]> {
        match read() {
            StorageRead::Present(raw) => {
                self.storage_refused = false;
                self.fallback_cache = None;
                parse_notice_key(&raw)
            }
            StorageRead::Missing => {
                if self.storage_refused {
                    self.fallback_cache
                } else {
                    self.fallback_cache = None;
                    None
                }
            }
            StorageRead::Refused => {
                self.storage_refused = true;
                self.fallback_cache
            }
        }
    }

    /// Reads the existing key from storage or creates a new 32-byte key from
    /// `random_bytes` (`crypto.getRandomValues`). Returns `None` if cryptographic
    /// randomness is unavailable so notifications are shown without tags (no weak key).
    pub fn get_or_create(
        &mut self,
        read: impl FnOnce() -> StorageRead,
        write: impl FnOnce(&str) -> bool,
        random_bytes: impl FnOnce(&mut [u8; NOTICE_KEY_BYTES]) -> bool,
    ) -> Option<[u8; NOTICE_KEY_BYTES]> {
        match read() {
            StorageRead::Present(raw) => {
                if let Some(key) = parse_notice_key(&raw) {
                    self.storage_refused = false;
                    self.fallback_cache = None;
                    return Some(key);
                }
                // Corrupt value in readable storage: replace with a fresh random key.
                self.storage_refused = false;
                self.fallback_cache = None;
            }
            StorageRead::Missing => {
                if self.storage_refused
                    && let Some(key) = self.fallback_cache
                {
                    return Some(key);
                }
                self.fallback_cache = None;
            }
            StorageRead::Refused => {
                self.storage_refused = true;
                if let Some(key) = self.fallback_cache {
                    return Some(key);
                }
            }
        }
        let mut key = [0u8; NOTICE_KEY_BYTES];
        if !random_bytes(&mut key) {
            return None;
        }
        if !self.storage_refused && write(&encode_notice_key(&key)) {
            self.fallback_cache = None;
        } else {
            self.storage_refused = true;
            self.fallback_cache = Some(key);
        }
        Some(key)
    }
}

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
    /// Opaque keyed tag grouping notifications of one room (or one reminder) so later
    /// notices replace earlier ones (`renotify: true`) and opening a room clears its
    /// notice. `None` when `crypto.getRandomValues` is unavailable (no weak tag key:
    /// notifications are shown without tags).
    pub tag: Option<String>,
    pub data: NoticeData,
}

/// Hand-written: title, body, tag and IDs stay out of logs.
impl fmt::Debug for PreparedNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedNotice")
            .field("title_bytes", &self.title.len())
            .field("body_bytes", &self.body.len())
            .field("has_tag", &self.tag.is_some())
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

/// Opaque per-room notification tag (`mr-room-<32 hex>`): keyed HMAC-SHA256 truncated to
/// 128 bits, deterministic for `(key, room_id)`, never exposing the room ID or allowing
/// an unkeyed observer to confirm a guessed room ID.
pub fn room_tag(key: &[u8; NOTICE_KEY_BYTES], room_id: &str) -> String {
    format!("mr-room-{}", keyed_opaque_hash(key, "room", room_id, ""))
}

/// Opaque per-reminder notification tag (`mr-rem-<32 hex>`): separate domain from
/// [`room_tag`] so opening a room or receiving a regular room message never clears due
/// reminders.
pub fn reminder_tag(key: &[u8; NOTICE_KEY_BYTES], room_id: &str, event_id: Option<&str>) -> String {
    format!(
        "mr-rem-{}",
        keyed_opaque_hash(key, "reminder", room_id, event_id.unwrap_or(""))
    )
}

/// Turns the engine's [`ReadyNotices`] into browser notifications, honouring `mode` and
/// `preview`. Returns nothing when notifications are off. When `key` is `None` (no
/// cryptographic randomness available), notifications are produced without tags.
pub fn prepare_ready(
    key: Option<&[u8; NOTICE_KEY_BYTES]>,
    ready: &ReadyNotices,
) -> Vec<PreparedNotice> {
    match ready.mode {
        NotifyMode::Off => return Vec::new(),
        // `NotifyMode::Terminal` is hidden in the browser's settings UI, so it can only
        // arrive from an imported terminal `config.toml`; keeping it active here avoids
        // silently disabling notifications for an imported config.
        NotifyMode::Auto | NotifyMode::Desktop | NotifyMode::Terminal => {}
    }
    let mut out = Vec::with_capacity(ready.items.len() + ready.reminders.len());
    for (notice, _icon) in &ready.items {
        out.push(prepare_notice(key, notice, ready.preview));
    }
    for (due, _icon) in &ready.reminders {
        out.push(prepare_reminder(key, due, ready.preview));
    }
    out
}

/// Formats a room/DM message or invitation notice for browser notifications, matching
/// the terminal's `title_and_text` (no HTML escaping: browser notifications take plain
/// text). When `key` is `None`, the notification is shown without a tag.
pub fn prepare_notice(
    key: Option<&[u8; NOTICE_KEY_BYTES]>,
    notice: &Notice,
    preview: bool,
) -> PreparedNotice {
    let cleaned = sanitize_notice(notice);
    let (raw_title, raw_body) = title_and_text(&cleaned, preview);
    let title = clean_title(&raw_title);
    let body = sanitize_plain(&raw_body);
    let tag = key.map(|k| room_tag(k, &notice.room_id));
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
/// `reminder_title_and_text`. When `key` is `None`, the notification is shown without a
/// tag.
pub fn prepare_reminder(
    key: Option<&[u8; NOTICE_KEY_BYTES]>,
    due: &DueReminder,
    preview: bool,
) -> PreparedNotice {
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
            key.map(|_| REMINDERS_TAG.to_owned()),
            NoticeData {
                kind: NoticeKind::Reminders,
                room_id: String::new(),
                event_id: None,
                thread: None,
            },
        )
    } else {
        let event_id = due.event.as_ref().map(|(id, _)| id.clone());
        let tag = key.map(|k| reminder_tag(k, &due.notice.room_id, event_id.as_deref()));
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
    /// `navigator.serviceWorker.register()` failed and `new Notification` threw.
    WorkerFailed,
    /// `navigator.serviceWorker` is supported and did not fail to register, but
    /// `navigator.serviceWorker.ready` timed out on a slow install and `new Notification` threw.
    WorkerNotReady,
    /// `navigator.serviceWorker` is absent and `new Notification` threw.
    Unavailable,
}

impl FallbackNote {
    /// Static console line kind (never raw browser error text).
    pub fn log_kind(self) -> &'static str {
        match self {
            FallbackNote::WorkerFailed => "notifications could not start the app's service worker",
            FallbackNote::WorkerNotReady => "notifications are not ready yet",
            FallbackNote::Unavailable => "notifications are not available without a service worker",
        }
    }

    pub fn failure(self) -> NotificationFailure {
        match self {
            FallbackNote::WorkerFailed => NotificationFailure::WorkerFailed,
            FallbackNote::WorkerNotReady => NotificationFailure::WorkerNotReady,
            FallbackNote::Unavailable => NotificationFailure::Unavailable,
        }
    }
}

/// Tracks one-time notification delivery failures so a browser that refuses page-level
/// `new Notification` (when the service worker is absent, failed to start, or timed out
/// waiting for `ready`) or rejects `showNotification` logs and notifies the user at most
/// once instead of repeating on every incoming message.
#[derive(Debug, Default)]
pub struct DeliveryState {
    fallback_failed_reported: bool,
    worker_failed_reported: bool,
}

impl DeliveryState {
    /// Records that fallback `new Notification` failed (after any worker wait).
    /// Returns `Some` only on the first failure.
    pub fn on_fallback_failed(
        &mut self,
        worker_supported: bool,
        worker_failed: bool,
    ) -> Option<FallbackNote> {
        if self.fallback_failed_reported {
            return None;
        }
        self.fallback_failed_reported = true;
        Some(if worker_failed {
            FallbackNote::WorkerFailed
        } else if worker_supported {
            FallbackNote::WorkerNotReady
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

/// 128-bit truncated domain-separated HMAC-SHA256 keyed with the per-session 32-byte key
/// from `localStorage` (`mr.notice_key`), formatted as 32 lowercase hex characters.
#[expect(
    clippy::expect_used,
    reason = "HMAC takes a key of any length: `new_from_slice` cannot fail"
)]
fn keyed_opaque_hash(key: &[u8; NOTICE_KEY_BYTES], domain: &str, a: &str, b: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any 32-byte key");
    for part in [domain.as_bytes(), a.as_bytes(), b.as_bytes()] {
        mac.update(&(part.len() as u64).to_le_bytes());
        mac.update(part);
    }
    let digest = mac.finalize().into_bytes();
    let mut out = String::with_capacity(32);
    for &byte in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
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

/// Removes control characters, invisible bidi overrides and other invisible format
/// characters ([`is_unsafe_char`]) from plain notification text while keeping normal
/// punctuation (`<`, `>`, `&`) and script/emoji joiners (`U+200C` ZWNJ, `U+200D` ZWJ)
/// untouched.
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

/// The characters `UNSAFE` in `sw.js` takes out of a push's names too: the notification of
/// a push and the page's own say the same. `web/tools/test_tools.py` holds the two lists
/// together, and reads this one as it stands here.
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
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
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

    const KEY_A: [u8; NOTICE_KEY_BYTES] = [0x11; NOTICE_KEY_BYTES];
    const KEY_B: [u8; NOTICE_KEY_BYTES] = [0x22; NOTICE_KEY_BYTES];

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
        let prepared = prepare_notice(Some(&KEY_A), &group, true);
        assert_eq!(prepared.title, "ann in Rust");
        assert_eq!(prepared.body, "hello <world> & friends");
        let tag = prepared.tag.as_deref().expect("tag present");
        assert_eq!(tag, room_tag(&KEY_A, "!room:example.org"));
        assert!(tag.starts_with("mr-room-"));
        assert!(!tag.contains("!room"));
        assert!(!tag.contains("example.org"));
        assert_eq!(prepared.data.kind, NoticeKind::Notice);
        assert_eq!(prepared.data.room_id, "!room:example.org");
        assert_eq!(prepared.data.event_id, None);
        assert_eq!(prepared.data.thread, None);

        // Direct chat: room name equals sender -> no "ann in ann".
        let dm = sample_notice("ann", "ann", "direct hi", false);
        let prepared = prepare_notice(Some(&KEY_A), &dm, true);
        assert_eq!(prepared.title, "ann");
        assert_eq!(prepared.body, "direct hi");

        // Invitation / empty sender: room name only.
        let invite = sample_notice("Lounge", "", "You are invited to this room", false);
        assert_eq!(prepare_notice(Some(&KEY_A), &invite, true).title, "Lounge");

        // Thread root is carried in structured data.
        let mut threaded = sample_notice("Rust", "bob", "in thread", false);
        threaded.thread = Some("$root:example.org".to_owned());
        assert_eq!(
            prepare_notice(Some(&KEY_A), &threaded, true)
                .data
                .thread
                .as_deref(),
            Some("$root:example.org")
        );
    }

    #[test]
    fn opaque_tags_are_keyed_group_per_room_and_keep_reminders_separate() {
        let r1 = room_tag(&KEY_A, "!alpha:example.org");
        let r2 = room_tag(&KEY_A, "!beta:example.org");
        assert_eq!(r1, room_tag(&KEY_A, "!alpha:example.org"));
        assert_ne!(r1, r2);
        // Different keys produce different tags for the exact same room ID.
        assert_ne!(r1, room_tag(&KEY_B, "!alpha:example.org"));
        assert!(r1.starts_with("mr-room-") && r1.len() == "mr-room-".len() + 32);
        assert!(!r1.contains("alpha") && !r1.contains("example.org"));

        let rem1 = reminder_tag(&KEY_A, "!alpha:example.org", Some("$ev1"));
        let rem2 = reminder_tag(&KEY_A, "!alpha:example.org", Some("$ev2"));
        assert_ne!(rem1, r1);
        assert_ne!(rem1, rem2);
        assert_ne!(
            rem1,
            reminder_tag(&KEY_B, "!alpha:example.org", Some("$ev1"))
        );
        assert!(rem1.starts_with("mr-rem-"));
        assert!(!rem1.contains("alpha") && !rem1.contains("ev1"));
        assert_ne!(REMINDERS_TAG, r1);
        assert_ne!(REMINDERS_TAG, rem1);

        // Hex round-trip and validation for `mr.notice_key`.
        let encoded = encode_notice_key(&KEY_A);
        assert_eq!(encoded.len(), NOTICE_KEY_BYTES * 2);
        assert_eq!(parse_notice_key(&encoded), Some(KEY_A));
        assert_eq!(parse_notice_key("short"), None);
        assert_eq!(parse_notice_key(&"zz".repeat(NOTICE_KEY_BYTES)), None);
    }

    #[test]
    fn preview_off_hides_sender_room_and_message_text() {
        let secret = sample_notice("Secret Room", "alice", "top secret payload", false);
        let prepared = prepare_notice(Some(&KEY_A), &secret, false);
        assert_eq!(prepared.title, "matrix-rat");
        assert_eq!(prepared.body, "New message");
        assert!(!prepared.title.contains("Secret") && !prepared.title.contains("alice"));
        assert!(!prepared.body.contains("top secret"));
        // Room ID stays in data so clicking still opens the room.
        assert_eq!(prepared.data.room_id, "!room:example.org");

        let mention = sample_notice("Secret Room", "alice", "@you look", true);
        let prepared = prepare_notice(Some(&KEY_A), &mention, false);
        assert_eq!(prepared.title, "matrix-rat");
        assert_eq!(prepared.body, "You were mentioned");
    }

    #[test]
    fn empty_whitespace_control_and_invisible_characters_are_sanitized() {
        let empty = sample_notice("   ", "  ", "   ", false);
        let prepared = prepare_notice(Some(&KEY_A), &empty, true);
        assert_eq!(prepared.title, "matrix-rat");
        assert_eq!(prepared.body, "");

        let blank_sender = sample_notice("Rust", "   ", "hi", false);
        assert_eq!(
            prepare_notice(Some(&KEY_A), &blank_sender, true).title,
            "Rust"
        );

        let dirty = sample_notice(
            "Room\x1b[31m\u{202e}",
            "bob\n\t",
            "line1\nline2\x07\u{202e}",
            false,
        );
        let prepared = prepare_notice(Some(&KEY_A), &dirty, true);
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

        // The unassigned U+2065, the deprecated format characters (U+206A..=U+206F) and the
        // marks around an annotation (U+FFF9..=U+FFFB) go too, and what is beside them stays.
        let more = "a\u{2065}b\u{206a}c\u{206f}d\u{fff9}e\u{fffa}f\u{fffb}g\u{2070}\u{fffd}";
        assert_eq!(sanitize_plain(more), "abcdefg\u{2070}\u{fffd}");
    }

    #[test]
    fn reminders_format_for_single_and_multiple_and_respect_preview() {
        let single = DueReminder {
            notice: sample_notice("Rust", "ann", "review PR", false),
            event: Some(("$ev1".to_owned(), Some("$th1".to_owned()))),
            count: 1,
        };
        let shown = prepare_reminder(Some(&KEY_A), &single, true);
        assert_eq!(shown.title, "Reminder: Rust");
        assert_eq!(shown.body, "ann: review PR");
        assert_eq!(
            shown.tag.as_deref(),
            Some(reminder_tag(&KEY_A, "!room:example.org", Some("$ev1")).as_str())
        );
        assert_ne!(
            shown.tag.as_deref(),
            Some(room_tag(&KEY_A, "!room:example.org").as_str())
        );
        assert_eq!(shown.data.kind, NoticeKind::Reminder);
        assert_eq!(shown.data.room_id, "!room:example.org");
        assert_eq!(shown.data.event_id.as_deref(), Some("$ev1"));
        assert_eq!(shown.data.thread.as_deref(), Some("$th1"));

        let hidden = prepare_reminder(Some(&KEY_A), &single, false);
        assert_eq!(hidden.title, "matrix-rat");
        assert_eq!(hidden.body, "A reminder is due");

        let many = DueReminder {
            notice: sample_notice("Rust", "ann", "secret", false),
            event: None,
            count: 4,
        };
        for preview in [true, false] {
            let prepared = prepare_reminder(Some(&KEY_A), &many, preview);
            assert_eq!(prepared.title, "matrix-rat");
            assert_eq!(prepared.body, "4 reminders are due");
            assert_eq!(prepared.tag.as_deref(), Some(REMINDERS_TAG));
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
        assert!(prepare_ready(Some(&KEY_A), &make(NotifyMode::Off)).is_empty());
        assert_eq!(
            prepare_ready(Some(&KEY_A), &make(NotifyMode::Auto)).len(),
            2
        );
        assert_eq!(
            prepare_ready(Some(&KEY_A), &make(NotifyMode::Desktop)).len(),
            2
        );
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
        let prepared = prepare_ready(Some(&KEY_A), &ready);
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
            failed.on_fallback_failed(true, true),
            Some(FallbackNote::WorkerFailed)
        );
        assert_eq!(failed.on_fallback_failed(true, true), None);
        assert_eq!(failed.on_fallback_failed(true, false), None);
        assert_eq!(
            FallbackNote::WorkerFailed.failure(),
            NotificationFailure::WorkerFailed
        );

        let mut not_ready = DeliveryState::default();
        assert_eq!(
            not_ready.on_fallback_failed(true, false),
            Some(FallbackNote::WorkerNotReady)
        );
        assert_eq!(not_ready.on_fallback_failed(true, false), None);
        assert_eq!(
            FallbackNote::WorkerNotReady.failure(),
            NotificationFailure::WorkerNotReady
        );

        let mut unavailable = DeliveryState::default();
        assert_eq!(
            unavailable.on_fallback_failed(false, false),
            Some(FallbackNote::Unavailable)
        );
        assert_eq!(unavailable.on_fallback_failed(false, false), None);
        assert_eq!(
            FallbackNote::Unavailable.failure(),
            NotificationFailure::Unavailable
        );

        // Worker rejection logs once until a notification succeeds again.
        assert!(failed.on_worker_rejected());
        assert!(!failed.on_worker_rejected());
        failed.on_worker_shown();
        assert!(failed.on_worker_rejected());
    }

    #[test]
    fn debug_output_never_leaks_private_fields() {
        let notice = sample_notice("SecretRoom", "SecretSender", "SecretBody", false);
        let prepared = prepare_notice(Some(&KEY_A), &notice, true);
        let click = click_from_data(&prepared.data).unwrap();
        let dumped = format!("{prepared:?} {click:?}");
        let tag = prepared.tag.as_deref().expect("tag present");
        for secret in [
            "SecretRoom",
            "SecretSender",
            "SecretBody",
            "!room:example.org",
            tag,
        ] {
            assert!(!dumped.contains(secret), "{dumped}");
        }
    }

    #[test]
    fn notice_key_store_reads_storage_first_clears_on_session_end_and_refuses_weak_keys() {
        // 1. Storage-first: when storage is cleared without a page reload (e.g.
        //    SessionEnd::Expired -> forget()), existing() returns None and get_or_create()
        //    mints a fresh key into storage rather than reusing an old in-tab cache.
        let mut store = NoticeKeyStore::default();
        let backing = std::cell::RefCell::new(None::<String>);
        let read_mem = || match backing.borrow().as_ref() {
            Some(v) => StorageRead::Present(v.clone()),
            None => StorageRead::Missing,
        };
        let k1 = store.get_or_create(
            read_mem,
            |v| {
                *backing.borrow_mut() = Some(v.to_owned());
                true
            },
            |buf| {
                buf.copy_from_slice(&KEY_A);
                true
            },
        );
        assert_eq!(k1, Some(KEY_A));
        assert_eq!(store.existing(read_mem), Some(KEY_A));

        // Simulate SessionEnd::Expired deleting mr.notice_key without reloading the tab.
        *backing.borrow_mut() = None;
        assert_eq!(store.existing(read_mem), None);
        store.clear();
        let k2 = store.get_or_create(
            read_mem,
            |v| {
                *backing.borrow_mut() = Some(v.to_owned());
                true
            },
            |buf| {
                buf.copy_from_slice(&KEY_B);
                true
            },
        );
        assert_eq!(k2, Some(KEY_B));
        assert_eq!(
            backing.borrow().as_deref(),
            Some(encode_notice_key(&KEY_B).as_str())
        );

        // 2. Storage refused: falls back to in-tab cache for consistency within the
        //    session, then drops it on clear() (LoggedOut / NeedLogin / stop).
        let mut refused = NoticeKeyStore::default();
        let rk1 = refused.get_or_create(
            || StorageRead::Refused,
            |_| false,
            |buf| {
                buf.copy_from_slice(&KEY_A);
                true
            },
        );
        assert_eq!(rk1, Some(KEY_A));
        assert_eq!(refused.existing(|| StorageRead::Refused), Some(KEY_A));
        refused.clear();
        assert_eq!(refused.existing(|| StorageRead::Refused), None);

        // Storage readable (Missing) but write throws (e.g. QuotaExceededError): keeps
        // in-tab fallback until clear().
        let mut write_refused = NoticeKeyStore::default();
        let wk1 = write_refused.get_or_create(
            || StorageRead::Missing,
            |_| false,
            |buf| {
                buf.copy_from_slice(&KEY_A);
                true
            },
        );
        assert_eq!(wk1, Some(KEY_A));
        assert_eq!(write_refused.existing(|| StorageRead::Missing), Some(KEY_A));
        write_refused.clear();
        assert_eq!(write_refused.existing(|| StorageRead::Missing), None);

        // 3. Missing crypto.getRandomValues: returns None (no weak key) and notifications
        //    are prepared without tags.
        let mut no_rng = NoticeKeyStore::default();
        assert_eq!(
            no_rng.get_or_create(|| StorageRead::Missing, |_| true, |_| false),
            None
        );
        let notice = sample_notice("Rust", "ann", "hi", false);
        let untagged = prepare_notice(None, &notice, true);
        assert_eq!(untagged.tag, None);
        let due = DueReminder {
            notice,
            event: Some(("$ev1".to_owned(), None)),
            count: 1,
        };
        assert_eq!(prepare_reminder(None, &due, true).tag, None);
    }
}
