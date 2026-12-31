//! A message's source for the message details popup: its JSON as this device holds
//! it, made safe to put on the screen and bounded in size.

use std::collections::HashSet;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::{EncryptionInfo, ShieldState, ShieldStateCode};
use matrix_sdk::room::{IncludeRelations, RelationsOptions};
use matrix_sdk::ruma::api::Direction;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedUserId};
use matrix_sdk_ui::timeline::{Timeline, TimelineItemContent};
use tokio::sync::watch;

use super::safety::IgnoredSet;
use crate::model::{ItemRef, Shield};

/// One JSON document of the source may be this long; the rest is cut. Events are at
/// most 64 KB, so only a misbehaving server comes near it. An event and its latest
/// edit stay within 256 KB together.
pub const SOURCE_MAX: usize = 128 * 1024;

/// Maximum number of individual reaction senders resolved per emoji in message details.
pub const MAX_REACTION_SENDERS: usize = 20;

/// Maximum number of versions shown in edit history (original + up to 49 newest edits).
pub const MAX_EDIT_VERSIONS: usize = 50;
/// Maximum byte length kept for each version's body text in edit history.
pub const MAX_EDIT_BODY_BYTES: usize = 16 * 1024;
/// Maximum pages fetched from `Room::relations` for edit history.
pub const MAX_EDIT_PAGES: usize = 10;
/// Total time budget across paged `Room::relations` calls for edit history.
pub const EDIT_HISTORY_BUDGET: Duration = Duration::from_secs(10);

const NOT_SENT: &str = "This message has not reached the server yet, so it has no source";

/// Who reacted with one reaction key (`key`), capped at [`MAX_REACTION_SENDERS`].
#[derive(Clone, PartialEq, Eq)]
pub struct ReactionSenders {
    pub key: String,
    pub senders: Vec<String>,
    pub more: usize,
}

/// Counts only: reaction keys, user IDs, and display names stay out of logs.
impl std::fmt::Debug for ReactionSenders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReactionSenders")
            .field("senders", &self.senders.len())
            .field("more", &self.more)
            .finish_non_exhaustive()
    }
}

/// Which JSON the source shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// Not encrypted: the event as the server sent it.
    Plain,
    /// Encrypted, shown as this device decrypted it.
    Decrypted,
    /// Encrypted and not decrypted here: the encrypted event.
    Encrypted,
}

/// What [`super::MatrixCmd::FetchSource`] found.
#[derive(Clone, PartialEq, Eq)]
pub struct EventSource {
    pub kind: SourceKind,
    /// Pretty-printed, safe for the terminal, at most [`SOURCE_MAX`] bytes.
    pub json: String,
    /// The latest edit's JSON in the same form, when the message was edited.
    pub edit_json: Option<String>,
    /// When the latest edit was sent, in milliseconds since 1970.
    pub edited_at: Option<u64>,
    /// Something was longer than [`SOURCE_MAX`] and is cut.
    pub cut: bool,
    /// Who reacted to this message, grouped by reaction key.
    pub reactions: Vec<ReactionSenders>,
}

/// Lengths only: the JSON is message content, and reactions name people.
impl std::fmt::Debug for EventSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSource")
            .field("kind", &self.kind)
            .field("json_bytes", &self.json.len())
            .field("edit_bytes", &self.edit_json.as_ref().map(String::len))
            .field("edited_at", &self.edited_at.is_some())
            .field("cut", &self.cut)
            .field("reactions", &self.reactions.len())
            .finish()
    }
}

/// Why edit history pagination stopped before reaching the end of relations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditHistoryStop {
    /// Hit [`MAX_EDIT_VERSIONS`].
    VersionsLimit,
    /// Hit [`MAX_EDIT_PAGES`].
    PagesLimit,
    /// Hit [`EDIT_HISTORY_BUDGET`].
    TimedOut,
    /// A relations request failed with a server/network error.
    Error,
}

/// One version of an edited message (either an `m.replace` edit or the original).
#[derive(Clone, PartialEq, Eq)]
pub struct EditVersion {
    /// Sanitised plain text of this version, bounded to [`MAX_EDIT_BODY_BYTES`].
    pub body: String,
    /// When this version was sent (`origin_server_ts`, milliseconds since 1970).
    pub timestamp: Option<u64>,
    /// `true` for the original (pre-edit) message; `false` for an `m.replace` edit.
    pub original: bool,
    /// `true` when this version was encrypted and could not be decrypted.
    pub undecryptable: bool,
    /// Per-version authenticity warning/remark from `EncryptionInfo` (lenient shield),
    /// or `Some(Shield::NotEncrypted)` for plaintext in an encrypted room.
    pub shield: Option<Shield>,
}

/// Lengths and flags only: message content stays out of logs.
impl std::fmt::Debug for EditVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditVersion")
            .field("body_bytes", &self.body.len())
            .field("timestamp", &self.timestamp.is_some())
            .field("original", &self.original)
            .field("undecryptable", &self.undecryptable)
            .field("shield", &self.shield)
            .finish()
    }
}

/// What [`super::MatrixCmd::FetchEditHistory`] found: versions newest first (in server
/// `dir=b` relation order), with the original last.
#[derive(Clone, PartialEq, Eq)]
pub struct EditHistory {
    pub versions: Vec<EditVersion>,
    /// Why older edits may be missing, or `None` when relations ran to completion.
    pub stopped: Option<EditHistoryStop>,
}

/// Counts and flags only: message content stays out of logs.
impl std::fmt::Debug for EditHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditHistory")
            .field("versions", &self.versions.len())
            .field("stopped", &self.stopped)
            .finish()
    }
}

/// Collects visible reaction senders per key, filtering `ignored` and capping each key
/// at [`MAX_REACTION_SENDERS`] resolved names.
pub(super) async fn collect_reaction_senders<'a, F, Fut>(
    reactions: impl IntoIterator<Item = (&'a String, impl IntoIterator<Item = &'a OwnedUserId>)>,
    ignored: &IgnoredSet,
    mut resolve_name: F,
) -> Vec<ReactionSenders>
where
    F: FnMut(&'a OwnedUserId) -> Fut,
    Fut: std::future::Future<Output = String>,
{
    let mut out = Vec::new();
    for (key, senders) in reactions {
        let visible: Vec<&'a OwnedUserId> = senders
            .into_iter()
            .filter(|user| !ignored.contains(*user))
            .collect();
        let total = visible.len();
        if total == 0 {
            continue;
        }
        let mut resolved = Vec::with_capacity(total.min(MAX_REACTION_SENDERS));
        for user in visible.into_iter().take(MAX_REACTION_SENDERS) {
            resolved.push(resolve_name(user).await);
        }
        let more = total.saturating_sub(resolved.len());
        out.push(ReactionSenders {
            key: key.clone(),
            senders: resolved,
            more,
        });
    }
    out
}

/// The source of `item` in `timeline`, or why there is none. Only what the timeline
/// holds already is used: nothing is asked of the server.
pub(super) async fn fetch(
    timeline: &Timeline,
    room: Option<&Room>,
    ignored: &watch::Receiver<IgnoredSet>,
    item: &ItemRef,
) -> Result<EventSource, String> {
    let ignored_set = ignored.borrow().clone();
    let ItemRef::Event(event_id) = item else {
        return Err(NOT_SENT.to_owned());
    };
    let event_id = EventId::parse(event_id).map_err(|_| "That is not an event ID".to_owned())?;
    let found = timeline
        .item_by_event_id(&event_id)
        .await
        .ok_or_else(|| "This message is no longer loaded".to_owned())?;
    let original = found.original_json().ok_or_else(|| NOT_SENT.to_owned())?;
    // The timeline keeps decrypted events as they were decrypted; an event that could
    // not be decrypted is kept as it came.
    let kind = if found.content().is_unable_to_decrypt() {
        SourceKind::Encrypted
    } else if found.encryption_info().is_some() {
        SourceKind::Decrypted
    } else {
        SourceKind::Plain
    };
    let (json, cut) = pretty(original.json().get(), SOURCE_MAX);
    let edit = found.latest_edit_json();
    let edited_at = edit
        .and_then(|raw| {
            raw.get_field::<MilliSecondsSinceUnixEpoch>("origin_server_ts")
                .ok()
                .flatten()
        })
        .map(|at| u64::from(at.get()));
    let (edit_json, edit_cut) = match edit {
        Some(raw) => {
            let (json, cut) = pretty(raw.json().get(), SOURCE_MAX);
            (Some(json), cut)
        }
        None => (None, false),
    };
    let reactions = if matches!(found.content(), TimelineItemContent::MsgLike(_)) {
        let groups: Vec<(&String, Vec<&OwnedUserId>)> = found
            .reactions()
            .iter()
            .map(|(key, map)| (key, map.keys().collect()))
            .collect();
        collect_reaction_senders(groups, &ignored_set, |user| async move {
            match room {
                Some(room) => super::search::member_name(room, user).await,
                None => crate::text::sanitize_line(user.localpart()),
            }
        })
        .await
    } else {
        Vec::new()
    };
    Ok(EventSource {
        kind,
        json,
        edit_json,
        edited_at,
        cut: cut || edit_cut,
        reactions,
    })
}

/// Maps one event's `EncryptionInfo` (in lenient mode, matching `convert.rs::shield`) to
/// a per-version [`Shield`], flagging unencrypted versions inside an encrypted room.
fn shield_from_encryption(info: Option<&EncryptionInfo>, room_encrypted: bool) -> Option<Shield> {
    let Some(info) = info else {
        return room_encrypted.then_some(Shield::NotEncrypted);
    };
    let (ShieldState::Red { code, .. } | ShieldState::Grey { code, .. }) =
        info.verification_state.to_shield_state_lax()
    else {
        return None;
    };
    match code {
        ShieldStateCode::UnknownDevice | ShieldStateCode::UnsignedDevice => {
            Some(Shield::UnverifiedDevice)
        }
        ShieldStateCode::VerificationViolation => Some(Shield::IdentityChanged),
        ShieldStateCode::MismatchedSender => Some(Shield::SenderMismatch),
        ShieldStateCode::AuthenticityNotGuaranteed => Some(Shield::Unconfirmed),
        ShieldStateCode::UnverifiedIdentity => None,
    }
}

/// One raw relation event fed into [`EditHistoryCollector`].
struct RawEditEvent<'a> {
    raw: &'a Raw<AnySyncTimelineEvent>,
    encryption_info: Option<&'a EncryptionInfo>,
    is_utd: bool,
}

/// Pure page-folding state machine for edit history pagination (`dir=b`, newest first).
///
/// Kept separate from `Room::relations` so ordering, deduplication, token cycles, version
/// and page caps, partial errors, timeouts, and local-latest preservation are unit-tested
/// directly.
struct EditHistoryCollector<'a> {
    original_raw: &'a Raw<AnySyncTimelineEvent>,
    original_enc: Option<&'a EncryptionInfo>,
    original_sender: String,
    original_event_id: String,
    room_encrypted: bool,
    max_edits: usize,
    max_pages: usize,
    seen_tokens: HashSet<String>,
    seen_ids: HashSet<String>,
    edits: Vec<EditVersion>,
    pages: usize,
    stopped: Option<EditHistoryStop>,
}

impl<'a> EditHistoryCollector<'a> {
    fn new(
        original_raw: &'a Raw<AnySyncTimelineEvent>,
        original_enc: Option<&'a EncryptionInfo>,
        original_sender: String,
        original_event_id: String,
        room_encrypted: bool,
    ) -> Self {
        Self {
            original_raw,
            original_enc,
            original_sender,
            original_event_id,
            room_encrypted,
            max_edits: MAX_EDIT_VERSIONS.saturating_sub(1),
            max_pages: MAX_EDIT_PAGES,
            seen_tokens: HashSet::new(),
            seen_ids: HashSet::new(),
            edits: Vec::new(),
            pages: 0,
            stopped: None,
        }
    }

    fn can_request_page(&mut self) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        if self.pages >= self.max_pages {
            self.stopped = Some(EditHistoryStop::PagesLimit);
            return false;
        }
        true
    }

    /// Folds one `dir=b` relations page. Returns the next pagination token to request, or
    /// `None` when pagination should stop.
    fn push_page<'b>(
        &mut self,
        chunk: impl IntoIterator<Item = RawEditEvent<'b>>,
        next_batch_token: Option<String>,
    ) -> Option<String> {
        self.pages += 1;
        for ev in chunk {
            let Some((edit_id, version)) = parse_edit_relation(
                self.original_raw,
                self.original_enc,
                ev.raw,
                ev.encryption_info,
                ev.is_utd,
                &self.original_sender,
                &self.original_event_id,
                self.room_encrypted,
            ) else {
                continue;
            };
            if let Some(id) = edit_id
                && !self.seen_ids.insert(id)
            {
                continue;
            }
            if self.edits.len() >= self.max_edits {
                self.stopped = Some(EditHistoryStop::VersionsLimit);
                return None;
            }
            self.edits.push(version);
        }
        let next = next_batch_token.filter(|tok| !tok.is_empty())?;
        if !self.seen_tokens.insert(next.clone()) {
            return None;
        }
        if self.edits.len() >= self.max_edits {
            self.stopped = Some(EditHistoryStop::VersionsLimit);
            return None;
        }
        Some(next)
    }

    fn mark_stopped(&mut self, reason: EditHistoryStop) {
        if self.stopped.is_none() {
            self.stopped = Some(reason);
        }
    }

    /// Finalises the history in server `dir=b` order (newest first, original last),
    /// ensuring the timeline's locally known current edit (`local_latest`) is never lost
    /// even when hostile relations fill all pages or pagination stops early.
    fn finish(
        mut self,
        original_version: EditVersion,
        local_latest: Option<(Option<String>, EditVersion)>,
    ) -> Result<EditHistory, String> {
        let had_page_edits = !self.edits.is_empty();
        if let Some((local_id, local_ver)) = local_latest {
            let already_present = match &local_id {
                Some(id) => self.seen_ids.contains(id),
                None => had_page_edits,
            };
            if !already_present && self.max_edits > 0 {
                if self.edits.len() >= self.max_edits {
                    self.edits.pop();
                    self.stopped.get_or_insert(EditHistoryStop::VersionsLimit);
                }
                self.edits.insert(0, local_ver);
            }
        }
        if self.pages == 0 && self.edits.is_empty() && self.stopped == Some(EditHistoryStop::Error)
        {
            return Err("Could not load edit history".to_owned());
        }
        let mut versions = self.edits;
        versions.push(original_version);
        Ok(EditHistory {
            versions,
            stopped: self.stopped,
        })
    }
}

/// Fetches the edit history of `item` via paged `Room::relations` (`m.replace`), newest
/// first in server `dir=b` order with the original last, enforcing the Matrix replacement
/// validity rules ([`valid_edit`]),
/// [`MAX_EDIT_VERSIONS`], [`MAX_EDIT_PAGES`], and one end-to-end [`EDIT_HISTORY_BUDGET`].
pub(super) async fn fetch_edit_history(
    timeline: &Timeline,
    room: Option<&Room>,
    item: &ItemRef,
) -> Result<EditHistory, String> {
    let ItemRef::Event(raw_id) = item else {
        return Err(NOT_SENT.to_owned());
    };
    let event_id = EventId::parse(raw_id).map_err(|_| "That is not an event ID".to_owned())?;
    let Some(room) = room else {
        return Err("Room is not available".to_owned());
    };
    let room_encrypted = room.encryption_state().is_encrypted();
    let deadline = crate::time::Instant::now() + EDIT_HISTORY_BUDGET;

    // Original event from the timeline first (already decrypted), else loaded from server
    // within the same overall `EDIT_HISTORY_BUDGET` deadline.
    let (original_raw, original_enc, original_utd, local_latest_raw, local_latest_enc) =
        if let Some(found) = timeline.item_by_event_id(&event_id).await
            && let Some(raw) = found.original_json()
        {
            let enc = found.encryption_info().cloned();
            let latest_raw = found.latest_edit_json().cloned();
            let latest_enc = latest_raw.as_ref().and_then(|_| enc.clone());
            (
                raw.clone(),
                enc,
                found.content().is_unable_to_decrypt(),
                latest_raw,
                latest_enc,
            )
        } else {
            let remaining = deadline
                .checked_duration_since(crate::time::Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| "Loading edit history timed out".to_owned())?;
            let ev = crate::rt::timeout(remaining, room.load_or_fetch_event(&event_id, None))
                .await
                .map_err(|_| "Loading edit history timed out".to_owned())?
                .map_err(|err| {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "load_or_fetch_event for edit history failed"
                    );
                    "Could not load original message".to_owned()
                })?;
            let enc = ev.encryption_info().map(|info| (**info).clone());
            let utd = ev.kind.is_utd();
            (ev.raw().clone(), enc, utd, None, None)
        };

    let (original_sender, original_version) = parse_original_event(
        original_raw.json().get(),
        original_utd,
        original_enc.as_ref(),
        room_encrypted,
    )
    .ok_or_else(|| "Could not read original message".to_owned())?;

    let local_latest = local_latest_raw.as_ref().and_then(|raw| {
        parse_edit_relation(
            &original_raw,
            original_enc.as_ref(),
            raw,
            local_latest_enc.as_ref(),
            false,
            &original_sender,
            event_id.as_str(),
            room_encrypted,
        )
    });

    let mut collector = EditHistoryCollector::new(
        &original_raw,
        original_enc.as_ref(),
        original_sender,
        event_id.to_string(),
        room_encrypted,
    );
    let mut from: Option<String> = None;

    while collector.can_request_page() {
        let Some(remaining) = deadline
            .checked_duration_since(crate::time::Instant::now())
            .filter(|d| !d.is_zero())
        else {
            collector.mark_stopped(EditHistoryStop::TimedOut);
            break;
        };
        let opts = RelationsOptions {
            from: from.clone(),
            dir: Direction::Backward,
            limit: Some(50u32.into()),
            include_relations: IncludeRelations::RelationsOfType(RelationType::Replacement),
            recurse: false,
        };
        let page = match crate::rt::timeout(remaining, room.relations(event_id.clone(), opts)).await
        {
            Ok(Ok(page)) => page,
            Ok(Err(err)) => {
                tracing::debug!(
                    why = %crate::logsafe::kind(&err),
                    pages = collector.pages,
                    collected = collector.edits.len(),
                    "Room::relations for edit history failed"
                );
                collector.mark_stopped(EditHistoryStop::Error);
                break;
            }
            Err(_) => {
                collector.mark_stopped(EditHistoryStop::TimedOut);
                break;
            }
        };

        let chunk: Vec<RawEditEvent<'_>> = page
            .chunk
            .iter()
            .map(|ev| RawEditEvent {
                raw: ev.raw(),
                encryption_info: ev.encryption_info().map(std::sync::Arc::as_ref),
                is_utd: ev.kind.is_utd(),
            })
            .collect();
        let Some(next) = collector.push_page(chunk, page.next_batch_token) else {
            break;
        };
        from = Some(next);
    }

    collector.finish(original_version, local_latest)
}

/// Sanitises and bounds a version body to [`MAX_EDIT_BODY_BYTES`] on a char boundary.
fn bound_body(raw: &str) -> String {
    let clean = crate::text::sanitize(raw);
    if clean.len() <= MAX_EDIT_BODY_BYTES {
        return clean;
    }
    let mut cut = MAX_EDIT_BODY_BYTES.saturating_sub(3);
    while cut > 0 && !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = clean[..cut].to_owned();
    out.push('…');
    out
}

/// Strips legacy Matrix reply fallback quotes (`> ...\n\n`) from a reply's plain body.
fn strip_reply_fallback(body: &str) -> &str {
    if !body.starts_with("> ") {
        return body;
    }
    let mut rest = body;
    while let Some(line_end) = rest.find('\n') {
        let line = &rest[..line_end];
        if !line.starts_with("> ") && line != ">" {
            break;
        }
        rest = &rest[line_end + 1..];
    }
    rest.strip_prefix('\n').unwrap_or(rest)
}

fn extract_message_body(content: &serde_json::Value, is_reply: bool) -> Option<String> {
    let body = content.get("body")?.as_str()?;
    let body = if is_reply {
        strip_reply_fallback(body)
    } else {
        body
    };
    let msgtype = content
        .get("msgtype")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let formatted = if msgtype == "m.emote" {
        format!("* {body}")
    } else {
        body.to_owned()
    };
    Some(bound_body(&formatted))
}

fn extract_poll_question(content: &serde_json::Value) -> Option<String> {
    let poll = content
        .get("m.poll.start")
        .or_else(|| content.get("org.matrix.msc3381.poll.start"))?;
    let question = poll.get("question")?;
    let text = question
        .get("m.text")
        .or_else(|| question.get("org.matrix.msc1767.text"))
        .or_else(|| question.get("body"))
        .and_then(serde_json::Value::as_str)?;
    Some(bound_body(&format!("Poll: {text}")))
}

fn extract_content_body(content: &serde_json::Value, is_reply: bool, is_edit: bool) -> String {
    extract_message_body(content, is_reply)
        .or_else(|| extract_poll_question(content))
        .unwrap_or_else(|| {
            if is_edit {
                "(non-text edit)".to_owned()
            } else {
                "(non-text message)".to_owned()
            }
        })
}

/// Parses the original (pre-edit) event JSON into `(sender, EditVersion)`.
pub(super) fn parse_original_event(
    raw: &str,
    is_utd: bool,
    encryption_info: Option<&EncryptionInfo>,
    room_encrypted: bool,
) -> Option<(String, EditVersion)> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let sender = value.get("sender")?.as_str()?.to_owned();
    let timestamp = value
        .get("origin_server_ts")
        .and_then(serde_json::Value::as_u64);
    if is_utd {
        return Some((
            sender,
            EditVersion {
                body: "Encrypted message (unable to decrypt)".to_owned(),
                timestamp,
                original: true,
                undecryptable: true,
                shield: None,
            },
        ));
    }
    let content = value.get("content")?;
    let is_reply = content
        .get("m.relates_to")
        .and_then(|rel| rel.get("m.in_reply_to"))
        .is_some();
    let body = if content.as_object().is_none_or(serde_json::Map::is_empty) {
        "[message deleted]".to_owned()
    } else {
        extract_content_body(content, is_reply, false)
    };
    Some((
        sender,
        EditVersion {
            body,
            timestamp,
            original: true,
            undecryptable: false,
            shield: shield_from_encryption(encryption_info, room_encrypted),
        },
    ))
}

/// Whether `edit` counts as an edit of `original`, by the rule the timeline goes by
/// ([`matrix_sdk::check_validity_of_replacement_events`]): it names it, is by the same
/// sender and of the same type, neither is a state event, the original is no edit
/// itself, and the edit of an encrypted message is encrypted too. Each comes with its
/// encryption: `None` for an event that came in the clear.
///
/// Every place that applies an edit by itself asks this.
pub(super) fn valid_edit(
    original: &Raw<AnySyncTimelineEvent>,
    original_enc: Option<&EncryptionInfo>,
    edit: &Raw<AnySyncTimelineEvent>,
    edit_enc: Option<&EncryptionInfo>,
) -> bool {
    matrix_sdk::check_validity_of_replacement_events(original, original_enc, edit, edit_enc).is_ok()
}

/// Parses and validates one `m.replace` relation event, enforcing all Matrix replacement
/// rules (see [`valid_edit`]).
///
/// Undecryptable edits cannot run that check (their outer
/// type is `m.room.encrypted` with no `m.new_content`), so they are validated on sender,
/// target event ID, `rel_type == "m.replace"`, and absent `state_key`.
#[expect(
    clippy::too_many_arguments,
    reason = "pure helper taking original + replacement raw events, encryption metadata, and room context"
)]
pub(super) fn parse_edit_relation(
    original_raw: &Raw<AnySyncTimelineEvent>,
    original_enc: Option<&EncryptionInfo>,
    edit_raw: &Raw<AnySyncTimelineEvent>,
    edit_enc: Option<&EncryptionInfo>,
    is_utd: bool,
    original_sender: &str,
    original_event_id: &str,
    room_encrypted: bool,
) -> Option<(Option<String>, EditVersion)> {
    let value: serde_json::Value = serde_json::from_str(edit_raw.json().get()).ok()?;
    let event_id = value
        .get("event_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let timestamp = value
        .get("origin_server_ts")
        .and_then(serde_json::Value::as_u64);
    let content = value.get("content")?;
    if content.as_object().is_none_or(serde_json::Map::is_empty) {
        // Redacted edit event.
        return None;
    }
    if is_utd {
        if value.get("sender").and_then(serde_json::Value::as_str) != Some(original_sender) {
            return None;
        }
        if value.get("state_key").is_some() {
            return None;
        }
        let relates = content.get("m.relates_to")?;
        if relates.get("rel_type").and_then(serde_json::Value::as_str) != Some("m.replace") {
            return None;
        }
        if relates.get("event_id").and_then(serde_json::Value::as_str) != Some(original_event_id) {
            return None;
        }
        return Some((
            event_id,
            EditVersion {
                body: "Encrypted edit (unable to decrypt)".to_owned(),
                timestamp,
                original: false,
                undecryptable: true,
                shield: None,
            },
        ));
    }

    if !valid_edit(original_raw, original_enc, edit_raw, edit_enc) {
        return None;
    }

    let new_content = content.get("m.new_content")?;
    if !new_content.is_object() {
        return None;
    }
    let body = extract_content_body(new_content, false, true);
    Some((
        event_id,
        EditVersion {
            body,
            timestamp,
            original: false,
            undecryptable: false,
            shield: shield_from_encryption(edit_enc, room_encrypted),
        },
    ))
}

/// `raw` pretty-printed, with every character that could act on the terminal written
/// as a JSON escape (inside JSON they can only be in strings, so it stays valid JSON),
/// cut at `max` bytes. What does not read as JSON (or is too long or too deeply nested
/// to read) is shown as it came, made safe the same way. `true` if it was cut.
pub(super) fn pretty(raw: &str, max: usize) -> (String, bool) {
    use std::fmt::Write as _;
    let pretty = if raw.len() <= max {
        serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
    } else {
        None
    };
    let text = pretty.as_deref().unwrap_or(raw);
    let mut safe = String::with_capacity(text.len().min(max + 16));
    let mut cut = false;
    for ch in text.chars() {
        let len = safe.len();
        if crate::text::unsafe_char(ch) && ch != '\n' {
            let _ = write!(safe, "\\u{:04x}", u32::from(ch));
        } else {
            safe.push(ch);
        }
        if safe.len() > max {
            safe.truncate(len);
            cut = true;
            break;
        }
    }
    // Nothing unsafe is left; this only guards the rule that all shown text passes here.
    (crate::text::sanitize(&safe), cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_pretty_printed() {
        let (text, cut) = pretty(r#"{"type":"m.room.message","content":{"body":"hi"}}"#, 1000);
        assert!(!cut);
        assert!(
            text.contains("\n  \"content\": {\n    \"body\": \"hi\"\n  }"),
            "{text}"
        );
        assert!(text.starts_with('{') && text.ends_with('}'));
    }

    #[test]
    fn what_could_act_on_the_terminal_becomes_an_escape_and_stays_json() {
        // DEL, a C1 control and a direction override are not escaped by JSON itself.
        let raw = "{\"body\":\"a\u{7f}b\u{9b}c\u{202e}d\\u001b[31m\"}";
        let (text, _) = pretty(raw, 1000);
        for bad in ['\u{7f}', '\u{9b}', '\u{202e}', '\u{1b}'] {
            assert!(!text.contains(bad), "{text:?}");
        }
        let escaped = concat!(r"a\u007fb\u009bc\u", "202e", r"d\u001b[31m");
        assert!(text.contains(escaped), "{text}");
        let back: serde_json::Value = serde_json::from_str(&text).expect("still JSON");
        assert_eq!(back["body"], "a\u{7f}b\u{9b}c\u{202e}d\u{1b}[31m");
    }

    #[test]
    fn what_is_not_json_is_shown_as_it_came_but_safe() {
        let (text, cut) = pretty("not json \u{1b}]52;c;x\u{7}", 1000);
        assert!(!cut);
        assert_eq!(text, r"not json \u001b]52;c;x\u0007");
    }

    #[test]
    fn a_long_source_is_cut_at_the_bound() {
        let raw = format!("{{\"body\":\"{}\"}}", "é".repeat(5000));
        let (text, cut) = pretty(&raw, 1001);
        assert!(cut);
        assert!(text.len() <= 1001);
        // Too long to read: shown as it came, cut on a character boundary.
        let (text, cut) = pretty(&"x".repeat(5000), 100);
        assert!(cut && text.len() == 100);
        let (_, cut) = pretty("{}", 2);
        assert!(!cut);
    }

    #[test]
    fn debug_output_shows_no_content() {
        let source = EventSource {
            kind: SourceKind::Decrypted,
            json: "{\"body\":\"secret words\"}".into(),
            edit_json: Some("{\"body\":\"other secret\"}".into()),
            edited_at: Some(1),
            cut: false,
            reactions: vec![ReactionSenders {
                key: "👍".into(),
                senders: vec!["Alice".into()],
                more: 0,
            }],
        };
        let debug = format!("{source:?}");
        assert!(!debug.contains("secret"), "{debug}");
        assert!(!debug.contains("Alice"), "{debug}");
        assert!(!debug.contains("👍"), "{debug}");
        assert!(debug.contains("reactions: 1"), "{debug}");
    }

    #[tokio::test]
    async fn reaction_senders_filter_ignored_and_cap_at_twenty() {
        let ignored_user: OwnedUserId = "@ignored:example.org".try_into().unwrap();
        let ignored: IgnoredSet =
            std::sync::Arc::new(std::iter::once(ignored_user.clone()).collect());

        let mut many_users: Vec<OwnedUserId> = (0..25)
            .map(|i| format!("@u{i:02}:example.org").try_into().unwrap())
            .collect();
        many_users.push(ignored_user.clone());

        let only_ignored = vec![ignored_user];
        let reactions = [
            ("👍".to_owned(), many_users),
            ("👎".to_owned(), only_ignored),
        ];

        let collected = collect_reaction_senders(
            reactions.iter().map(|(k, v)| (k, v.iter())),
            &ignored,
            |user| async move { format!("Name {}", user.localpart()) },
        )
        .await;

        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].key, "👍");
        assert_eq!(collected[0].senders.len(), MAX_REACTION_SENDERS);
        assert_eq!(collected[0].more, 5);
        assert!(collected[0].senders.iter().all(|s| !s.contains("ignored")));

        let r_dbg = format!("{:?}", collected[0]);
        assert!(r_dbg.contains("senders: 20"), "{r_dbg}");
        assert!(r_dbg.contains("more: 5"), "{r_dbg}");
        assert!(!r_dbg.contains("👍"), "{r_dbg}");
        assert!(!r_dbg.contains("Name "), "{r_dbg}");
    }

    fn raw_event(json: &str) -> Raw<AnySyncTimelineEvent> {
        serde_json::from_str(json).expect("valid raw event JSON")
    }

    fn enc_info(state: matrix_sdk::deserialized_responses::VerificationState) -> EncryptionInfo {
        use matrix_sdk::deserialized_responses::AlgorithmInfo;
        EncryptionInfo {
            sender: "@alice:example.org".try_into().unwrap(),
            sender_device: None,
            forwarder: None,
            algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
                curve25519_key: "k".into(),
                sender_claimed_keys: Default::default(),
                session_id: Some("s".into()),
            },
            verification_state: state,
        }
    }

    #[test]
    fn parse_edit_relation_enforces_all_spec_validity_rules_shields_polls_and_utd() {
        use matrix_sdk::deserialized_responses::{
            DeviceLinkProblem, VerificationLevel, VerificationState,
        };

        let orig_str = r#"{
            "event_id": "$orig:example.org",
            "sender": "@alice:example.org",
            "origin_server_ts": 1000,
            "type": "m.room.message",
            "content": {
                "msgtype": "m.text",
                "body": "> <@bob:example.org> hi\n\noriginal text",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$prev:example.org" } }
            }
        }"#;
        let orig_raw = raw_event(orig_str);
        let (sender, v0) = parse_original_event(orig_str, false, None, false).unwrap();
        assert_eq!(sender, "@alice:example.org");
        assert_eq!(v0.body, "original text");
        assert_eq!(v0.timestamp, Some(1000));
        assert!(v0.original);
        assert_eq!(v0.shield, None);

        // Valid same-sender m.replace in a plaintext room.
        let good_edit = r#"{
            "event_id": "$e1:example.org",
            "sender": "@alice:example.org",
            "origin_server_ts": 2000,
            "type": "m.room.message",
            "content": {
                "msgtype": "m.text",
                "body": "* edited text",
                "m.new_content": { "msgtype": "m.text", "body": "edited\u001b[31m text" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig:example.org" }
            }
        }"#;
        let good_raw = raw_event(good_edit);
        let (id, v1) = parse_edit_relation(
            &orig_raw,
            None,
            &good_raw,
            None,
            false,
            "@alice:example.org",
            "$orig:example.org",
            false,
        )
        .unwrap();
        assert_eq!(id.as_deref(), Some("$e1:example.org"));
        assert_eq!(v1.body, "edited[31m text");
        assert_eq!(v1.timestamp, Some(2000));
        assert!(!v1.original && !v1.undecryptable && v1.shield.is_none());

        // Rule 1: Forged m.replace from another sender is rejected.
        let other_sender = raw_event(&good_edit.replace("@alice:example.org", "@bob:example.org"));
        assert!(
            parse_edit_relation(
                &orig_raw,
                None,
                &other_sender,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );

        // Rule 2: Wrong target event ID is rejected.
        let wrong_target = raw_event(&good_edit.replace("$orig:example.org", "$other:example.org"));
        assert!(
            parse_edit_relation(
                &orig_raw,
                None,
                &wrong_target,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );

        // Rule 3: Mismatched event type is rejected.
        let wrong_type = raw_event(&good_edit.replace("m.room.message", "m.room.other"));
        assert!(
            parse_edit_relation(
                &orig_raw,
                None,
                &wrong_type,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );

        // Rule 4: state_key on either edit or original is rejected.
        let edit_with_state_key = raw_event(&good_edit.replace(
            r#""type": "m.room.message","#,
            r#""type": "m.room.message", "state_key": "","#,
        ));
        assert!(
            parse_edit_relation(
                &orig_raw,
                None,
                &edit_with_state_key,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );
        let orig_with_state_key = raw_event(&orig_str.replace(
            r#""type": "m.room.message","#,
            r#""type": "m.room.message", "state_key": "","#,
        ));
        assert!(
            parse_edit_relation(
                &orig_with_state_key,
                None,
                &good_raw,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );

        // Rule 5: Original that is itself an m.replace cannot be edited.
        let orig_is_replace = raw_event(
            r#"{
                "event_id": "$orig:example.org",
                "sender": "@alice:example.org",
                "origin_server_ts": 1000,
                "type": "m.room.message",
                "content": {
                    "msgtype": "m.text",
                    "body": "already an edit",
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$root:example.org" }
                }
            }"#,
        );
        assert!(
            parse_edit_relation(
                &orig_is_replace,
                None,
                &good_raw,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );

        // Rule 6: Plaintext replacement for an encrypted original is rejected.
        let verified_enc = enc_info(VerificationState::Verified);
        assert!(
            parse_edit_relation(
                &orig_raw,
                Some(&verified_enc),
                &good_raw,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                true,
            )
            .is_none()
        );

        // Encrypted edit with red/grey shield carries that Shield on the EditVersion.
        for (state, expected) in [
            (VerificationState::Verified, None),
            (
                VerificationState::Unverified(VerificationLevel::MismatchedSender),
                Some(Shield::SenderMismatch),
            ),
            (
                VerificationState::Unverified(VerificationLevel::VerificationViolation),
                Some(Shield::IdentityChanged),
            ),
            (
                VerificationState::Unverified(VerificationLevel::UnsignedDevice),
                Some(Shield::UnverifiedDevice),
            ),
            (
                VerificationState::Unverified(VerificationLevel::None(
                    DeviceLinkProblem::InsecureSource,
                )),
                Some(Shield::Unconfirmed),
            ),
        ] {
            let edit_enc = enc_info(state);
            let (_, ver) = parse_edit_relation(
                &orig_raw,
                Some(&verified_enc),
                &good_raw,
                Some(&edit_enc),
                false,
                "@alice:example.org",
                "$orig:example.org",
                true,
            )
            .unwrap();
            assert_eq!(ver.shield, expected);
        }

        // Redacted edit (empty content) is ignored.
        let redacted = raw_event(
            r#"{"event_id":"$r:example.org","sender":"@alice:example.org","origin_server_ts":3000,"type":"m.room.message","content":{}}"#,
        );
        assert!(
            parse_edit_relation(
                &orig_raw,
                None,
                &redacted,
                None,
                false,
                "@alice:example.org",
                "$orig:example.org",
                false,
            )
            .is_none()
        );

        // Edited poll (no top-level body in m.new_content) is preserved, not dropped.
        let poll_orig_str = r#"{
            "event_id": "$poll:example.org",
            "sender": "@alice:example.org",
            "origin_server_ts": 1000,
            "type": "org.matrix.msc3381.poll.start",
            "content": {
                "org.matrix.msc3381.poll.start": {
                    "question": { "org.matrix.msc1767.text": "Tea or coffee?" },
                    "answers": []
                }
            }
        }"#;
        let poll_edit_str = r#"{
            "event_id": "$poll_e1:example.org",
            "sender": "@alice:example.org",
            "origin_server_ts": 2000,
            "type": "org.matrix.msc3381.poll.start",
            "content": {
                "m.new_content": {
                    "org.matrix.msc3381.poll.start": {
                        "question": { "org.matrix.msc1767.text": "Tea, coffee, or mate?" },
                        "answers": []
                    }
                },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$poll:example.org" }
            }
        }"#;
        let (_, poll_v0) = parse_original_event(poll_orig_str, false, None, false).unwrap();
        assert_eq!(poll_v0.body, "Poll: Tea or coffee?");
        let poll_orig_raw = raw_event(poll_orig_str);
        let poll_edit_raw = raw_event(poll_edit_str);
        let (_, poll_v1) = parse_edit_relation(
            &poll_orig_raw,
            None,
            &poll_edit_raw,
            None,
            false,
            "@alice:example.org",
            "$poll:example.org",
            false,
        )
        .unwrap();
        assert_eq!(poll_v1.body, "Poll: Tea, coffee, or mate?");

        // Non-text edit without body or poll question shows a clean placeholder.
        let non_text_edit = raw_event(
            r#"{
                "event_id": "$nt:example.org",
                "sender": "@alice:example.org",
                "origin_server_ts": 2500,
                "type": "m.room.message",
                "content": {
                    "m.new_content": { "custom_field": 42 },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig:example.org" }
                }
            }"#,
        );
        let (_, v_nt) = parse_edit_relation(
            &orig_raw,
            None,
            &non_text_edit,
            None,
            false,
            "@alice:example.org",
            "$orig:example.org",
            false,
        )
        .unwrap();
        assert_eq!(v_nt.body, "(non-text edit)");

        // Undecryptable edit from same sender targeting the same event is reported as
        // undecryptable; another sender, state_key, or wrong target is ignored.
        let utd = raw_event(
            r#"{"event_id":"$u:example.org","sender":"@alice:example.org","origin_server_ts":4000,"type":"m.room.encrypted","content":{"algorithm":"m.megolm.v1.aes-sha2","ciphertext":"abc","m.relates_to":{"rel_type":"m.replace","event_id":"$orig:example.org"}}}"#,
        );
        let (_, vu) = parse_edit_relation(
            &orig_raw,
            Some(&verified_enc),
            &utd,
            None,
            true,
            "@alice:example.org",
            "$orig:example.org",
            true,
        )
        .unwrap();
        assert!(vu.undecryptable && !vu.original);
        assert!(
            parse_edit_relation(
                &orig_raw,
                Some(&verified_enc),
                &utd,
                None,
                true,
                "@bob:example.org",
                "$orig:example.org",
                true,
            )
            .is_none()
        );
        assert!(
            parse_edit_relation(
                &orig_raw,
                Some(&verified_enc),
                &utd,
                None,
                true,
                "@alice:example.org",
                "$other:example.org",
                true,
            )
            .is_none()
        );

        // Hostile huge body is bounded to MAX_EDIT_BODY_BYTES, and Debug leaks no text.
        let huge = raw_event(&format!(
            r#"{{"event_id":"$h:example.org","sender":"@alice:example.org","origin_server_ts":5000,"type":"m.room.message","content":{{"m.new_content":{{"msgtype":"m.text","body":"{}"}},"m.relates_to":{{"rel_type":"m.replace","event_id":"$orig:example.org"}}}}}}"#,
            "s".repeat(MAX_EDIT_BODY_BYTES + 2000)
        ));
        let (_, vh) = parse_edit_relation(
            &orig_raw,
            None,
            &huge,
            None,
            false,
            "@alice:example.org",
            "$orig:example.org",
            false,
        )
        .unwrap();
        assert!(vh.body.len() <= MAX_EDIT_BODY_BYTES);
        assert!(vh.body.ends_with('…'));
        let history = EditHistory {
            versions: vec![v1, v0],
            stopped: None,
        };
        let dbg = format!("{history:?} {:?}", history.versions);
        assert!(
            !dbg.contains("original text") && !dbg.contains("edited text"),
            "{dbg}"
        );
        assert!(dbg.contains("versions: 2"), "{dbg}");
    }

    #[test]
    fn edit_history_collector_preserves_server_order_dedups_caps_and_keeps_local_latest() {
        let orig_str = r#"{
            "event_id": "$orig:example.org",
            "sender": "@alice:example.org",
            "origin_server_ts": 1000,
            "type": "m.room.message",
            "content": { "msgtype": "m.text", "body": "original" }
        }"#;
        let orig_raw = raw_event(orig_str);
        let (sender, orig_ver) = parse_original_event(orig_str, false, None, false).unwrap();

        let mk_edit = |id: &str, who: &str, ts: u64, body: &str| {
            raw_event(&format!(
                r#"{{
                    "event_id": "{id}",
                    "sender": "{who}",
                    "origin_server_ts": {ts},
                    "type": "m.room.message",
                    "content": {{
                        "msgtype": "m.text",
                        "body": "* {body}",
                        "m.new_content": {{ "msgtype": "m.text", "body": "{body}" }},
                        "m.relates_to": {{ "rel_type": "m.replace", "event_id": "$orig:example.org" }}
                    }}
                }}"#
            ))
        };

        // 1. Server dir=b order is kept even when timestamps are out of order (forged/backdated ts),
        //    duplicates across pages are dropped, and token cycles stop cleanly.
        let e_new = mk_edit("$e3:example.org", "@alice:example.org", 1500, "newest body");
        let e_old = mk_edit(
            "$e1:example.org",
            "@alice:example.org",
            u64::MAX,
            "older backdated",
        );
        let e_dup = mk_edit("$e3:example.org", "@alice:example.org", 1500, "newest body");
        let mut col = EditHistoryCollector::new(
            &orig_raw,
            None,
            sender.clone(),
            "$orig:example.org".into(),
            false,
        );
        assert!(col.can_request_page());
        let next = col.push_page(
            [RawEditEvent {
                raw: &e_new,
                encryption_info: None,
                is_utd: false,
            }],
            Some("tok1".into()),
        );
        assert_eq!(next.as_deref(), Some("tok1"));
        // Second page repeats tok1 (cycle) and includes a duplicate $e3 plus $e1.
        let next2 = col.push_page(
            [
                RawEditEvent {
                    raw: &e_dup,
                    encryption_info: None,
                    is_utd: false,
                },
                RawEditEvent {
                    raw: &e_old,
                    encryption_info: None,
                    is_utd: false,
                },
            ],
            Some("tok1".into()),
        );
        assert_eq!(next2, None);
        let hist = col.finish(orig_ver.clone(), None).unwrap();
        assert_eq!(hist.stopped, None);
        let bodies: Vec<&str> = hist.versions.iter().map(|v| v.body.as_str()).collect();
        assert_eq!(bodies, ["newest body", "older backdated", "original"]);

        // 2. Hostile Bob spam exhausts MAX_EDIT_PAGES: stop reason is PagesLimit AND the
        //    timeline's locally known latest edit is still shown first.
        let bob_spam = mk_edit("$bob:example.org", "@bob:example.org", 2000, "spam");
        let local_latest = parse_edit_relation(
            &orig_raw,
            None,
            &e_new,
            None,
            false,
            "@alice:example.org",
            "$orig:example.org",
            false,
        );
        let mut col = EditHistoryCollector::new(
            &orig_raw,
            None,
            sender.clone(),
            "$orig:example.org".into(),
            false,
        );
        let mut page_num = 0usize;
        while col.can_request_page() {
            page_num += 1;
            let _ = col.push_page(
                [RawEditEvent {
                    raw: &bob_spam,
                    encryption_info: None,
                    is_utd: false,
                }],
                Some(format!("p{page_num}")),
            );
        }
        let hist = col.finish(orig_ver.clone(), local_latest.clone()).unwrap();
        assert_eq!(hist.stopped, Some(EditHistoryStop::PagesLimit));
        let bodies: Vec<&str> = hist.versions.iter().map(|v| v.body.as_str()).collect();
        assert_eq!(bodies, ["newest body", "original"]);

        // 3. Version cap stops at MAX_EDIT_VERSIONS with VersionsLimit.
        let many: Vec<Raw<AnySyncTimelineEvent>> = (0..MAX_EDIT_VERSIONS + 5)
            .map(|i| {
                mk_edit(
                    &format!("$v{i}:example.org"),
                    "@alice:example.org",
                    2000 + i as u64,
                    &format!("v{i}"),
                )
            })
            .collect();
        let mut col = EditHistoryCollector::new(
            &orig_raw,
            None,
            sender.clone(),
            "$orig:example.org".into(),
            false,
        );
        let next = col.push_page(
            many.iter().map(|raw| RawEditEvent {
                raw,
                encryption_info: None,
                is_utd: false,
            }),
            Some("more".into()),
        );
        assert_eq!(next, None);
        let hist = col.finish(orig_ver.clone(), None).unwrap();
        assert_eq!(hist.stopped, Some(EditHistoryStop::VersionsLimit));
        assert_eq!(hist.versions.len(), MAX_EDIT_VERSIONS);
        assert!(hist.versions.last().unwrap().original);

        // 4. Error on page 2 keeps page 1 results with EditHistoryStop::Error; error on
        //    page 1 with no local edit returns Err, while with local edit returns it + original.
        let mut col = EditHistoryCollector::new(
            &orig_raw,
            None,
            sender.clone(),
            "$orig:example.org".into(),
            false,
        );
        let _ = col.push_page(
            [RawEditEvent {
                raw: &e_new,
                encryption_info: None,
                is_utd: false,
            }],
            Some("p2".into()),
        );
        col.mark_stopped(EditHistoryStop::Error);
        let hist = col.finish(orig_ver.clone(), None).unwrap();
        assert_eq!(hist.stopped, Some(EditHistoryStop::Error));
        assert_eq!(hist.versions.len(), 2);

        let mut col_err_empty = EditHistoryCollector::new(
            &orig_raw,
            None,
            sender.clone(),
            "$orig:example.org".into(),
            false,
        );
        col_err_empty.mark_stopped(EditHistoryStop::Error);
        assert!(col_err_empty.finish(orig_ver.clone(), None).is_err());

        let mut col_err_local = EditHistoryCollector::new(
            &orig_raw,
            None,
            sender.clone(),
            "$orig:example.org".into(),
            false,
        );
        col_err_local.mark_stopped(EditHistoryStop::Error);
        let hist = col_err_local
            .finish(orig_ver.clone(), local_latest)
            .unwrap();
        assert_eq!(hist.stopped, Some(EditHistoryStop::Error));
        assert_eq!(hist.versions.len(), 2);
        assert_eq!(hist.versions[0].body, "newest body");

        // 5. Timeout marks TimedOut cleanly.
        let mut col_to =
            EditHistoryCollector::new(&orig_raw, None, sender, "$orig:example.org".into(), false);
        col_to.mark_stopped(EditHistoryStop::TimedOut);
        let hist = col_to.finish(orig_ver, None).unwrap();
        assert_eq!(hist.stopped, Some(EditHistoryStop::TimedOut));
    }
}
