//! A message's source for the message details popup: its JSON as this device holds
//! it, made safe to put on the screen and bounded in size.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::room::{IncludeRelations, RelationsOptions};
use matrix_sdk::ruma::api::Direction;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedUserId};
use matrix_sdk_ui::timeline::{Timeline, TimelineItemContent};
use tokio::sync::watch;

use super::safety::IgnoredSet;
use crate::model::ItemRef;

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
}

/// Lengths and flags only: message content stays out of logs.
impl std::fmt::Debug for EditVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditVersion")
            .field("body_bytes", &self.body.len())
            .field("timestamp", &self.timestamp.is_some())
            .field("original", &self.original)
            .field("undecryptable", &self.undecryptable)
            .finish()
    }
}

/// What [`super::MatrixCmd::FetchEditHistory`] found: versions newest first, with the
/// original last.
#[derive(Clone, PartialEq, Eq)]
pub struct EditHistory {
    pub versions: Vec<EditVersion>,
    /// `true` when older edits were omitted (hit [`MAX_EDIT_VERSIONS`], page cap, or timeout).
    pub truncated: bool,
    /// `true` when [`EDIT_HISTORY_BUDGET`] expired before finishing pagination.
    pub timed_out: bool,
}

/// Counts and flags only: message content stays out of logs.
impl std::fmt::Debug for EditHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditHistory")
            .field("versions", &self.versions.len())
            .field("truncated", &self.truncated)
            .field("timed_out", &self.timed_out)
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

/// Fetches the edit history of `item` via paged `Room::relations` (`m.replace`), newest
/// first, with the original last, enforcing the same-sender rule, [`MAX_EDIT_VERSIONS`],
/// [`MAX_EDIT_PAGES`], and [`EDIT_HISTORY_BUDGET`].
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

    // Original event from the timeline first (already decrypted), else loaded from server.
    let (original_sender, original_version) = if let Some(found) =
        timeline.item_by_event_id(&event_id).await
        && let Some(raw) = found.original_json()
    {
        let utd = found.content().is_unable_to_decrypt();
        parse_original_event(raw.json().get(), utd)
            .ok_or_else(|| "Could not read original message".to_owned())?
    } else {
        let ev = super::rt::timeout(
            EDIT_HISTORY_BUDGET,
            room.load_or_fetch_event(&event_id, None),
        )
        .await
        .map_err(|_| "Loading edit history timed out".to_owned())?
        .map_err(|err| {
            tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "load_or_fetch_event for edit history failed"
            );
            "Could not load original message".to_owned()
        })?;
        let utd = ev.kind.is_utd();
        parse_original_event(ev.raw().json().get(), utd)
            .ok_or_else(|| "Could not read original message".to_owned())?
    };

    let max_edits = MAX_EDIT_VERSIONS.saturating_sub(1);
    let deadline = crate::time::Instant::now() + EDIT_HISTORY_BUDGET;
    let mut from: Option<String> = None;
    let mut seen_tokens: HashSet<String> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut edits: Vec<(usize, EditVersion)> = Vec::new();
    let mut pages: usize = 0;
    let mut truncated = false;
    let mut timed_out = false;

    loop {
        if pages >= MAX_EDIT_PAGES {
            truncated = true;
            break;
        }
        let now = crate::time::Instant::now();
        let Some(remaining) = deadline.checked_duration_since(now) else {
            timed_out = true;
            truncated = true;
            break;
        };
        if remaining.is_zero() {
            timed_out = true;
            truncated = true;
            break;
        }
        let opts = RelationsOptions {
            from: from.clone(),
            dir: Direction::Backward,
            limit: Some(50u32.into()),
            include_relations: IncludeRelations::RelationsOfType(RelationType::Replacement),
            recurse: false,
        };
        let page = match super::rt::timeout(remaining, room.relations(event_id.clone(), opts)).await
        {
            Ok(Ok(page)) => page,
            Ok(Err(err)) => {
                tracing::debug!(
                    why = %crate::logsafe::kind(&err),
                    pages,
                    collected = edits.len(),
                    "Room::relations for edit history failed"
                );
                if edits.is_empty() {
                    return Err("Could not load edit history".to_owned());
                }
                truncated = true;
                break;
            }
            Err(_) => {
                timed_out = true;
                truncated = true;
                break;
            }
        };
        pages += 1;

        for ev in page.chunk {
            let utd = ev.kind.is_utd();
            let Some((edit_id, version)) = parse_edit_relation(
                ev.raw().json().get(),
                utd,
                &original_sender,
                event_id.as_str(),
            ) else {
                continue;
            };
            if let Some(id) = edit_id
                && !seen_ids.insert(id)
            {
                continue;
            }
            if edits.len() >= max_edits {
                truncated = true;
                break;
            }
            let order = edits.len();
            edits.push((order, version));
        }

        if truncated {
            break;
        }
        let Some(next) = page.next_batch_token.filter(|tok| !tok.is_empty()) else {
            break;
        };
        if !seen_tokens.insert(next.clone()) {
            break;
        }
        if edits.len() >= max_edits {
            truncated = true;
            break;
        }
        from = Some(next);
    }

    // Newest first (highest timestamp first, preserving server reverse-topological order on ties).
    edits.sort_by_key(|(order, version)| (Reverse(version.timestamp.unwrap_or(0)), *order));
    let mut versions: Vec<EditVersion> = edits.into_iter().map(|(_, v)| v).collect();
    versions.push(original_version);

    Ok(EditHistory {
        versions,
        truncated,
        timed_out,
    })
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

/// Parses the original (pre-edit) event JSON into `(sender, EditVersion)`.
pub(super) fn parse_original_event(raw: &str, is_utd: bool) -> Option<(String, EditVersion)> {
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
        extract_message_body(content, is_reply).unwrap_or_else(|| "(non-text message)".to_owned())
    };
    Some((
        sender,
        EditVersion {
            body,
            timestamp,
            original: true,
            undecryptable: false,
        },
    ))
}

/// Parses one `m.replace` relation event JSON, enforcing the Matrix spec same-sender rule
/// (`sender == original_sender`) and matching target (`event_id == original_event_id`).
pub(super) fn parse_edit_relation(
    raw: &str,
    is_utd: bool,
    original_sender: &str,
    original_event_id: &str,
) -> Option<(Option<String>, EditVersion)> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let sender = value.get("sender")?.as_str()?;
    // Matrix spec: only edits sent by the original message's sender count.
    if sender != original_sender {
        return None;
    }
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
    let relates = content.get("m.relates_to")?;
    if relates.get("rel_type").and_then(serde_json::Value::as_str) != Some("m.replace") {
        return None;
    }
    if relates.get("event_id").and_then(serde_json::Value::as_str) != Some(original_event_id) {
        return None;
    }
    if is_utd {
        return Some((
            event_id,
            EditVersion {
                body: "Encrypted edit (unable to decrypt)".to_owned(),
                timestamp,
                original: false,
                undecryptable: true,
            },
        ));
    }
    let new_content = content.get("m.new_content")?;
    if !new_content.is_object() {
        return None;
    }
    let body = extract_message_body(new_content, false)?;
    Some((
        event_id,
        EditVersion {
            body,
            timestamp,
            original: false,
            undecryptable: false,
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

    #[test]
    fn parse_edit_relation_enforces_same_sender_target_bounds_and_utd() {
        let orig = r#"{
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
        let (sender, v0) = parse_original_event(orig, false).unwrap();
        assert_eq!(sender, "@alice:example.org");
        assert_eq!(v0.body, "original text");
        assert_eq!(v0.timestamp, Some(1000));
        assert!(v0.original);

        // Valid same-sender m.replace.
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
        let (id, v1) =
            parse_edit_relation(good_edit, false, "@alice:example.org", "$orig:example.org")
                .unwrap();
        assert_eq!(id.as_deref(), Some("$e1:example.org"));
        assert_eq!(v1.body, "edited[31m text");
        assert_eq!(v1.timestamp, Some(2000));
        assert!(!v1.original && !v1.undecryptable);

        // Forged m.replace from another sender is ignored.
        let other_sender = good_edit.replace("@alice:example.org", "@bob:example.org");
        assert!(
            parse_edit_relation(
                &other_sender,
                false,
                "@alice:example.org",
                "$orig:example.org"
            )
            .is_none()
        );

        // Forged m.replace targeting a different event ID is ignored.
        let wrong_target = good_edit.replace("$orig:example.org", "$other:example.org");
        assert!(
            parse_edit_relation(
                &wrong_target,
                false,
                "@alice:example.org",
                "$orig:example.org"
            )
            .is_none()
        );

        // Redacted edit (empty content) is ignored.
        let redacted = r#"{"event_id":"$r:example.org","sender":"@alice:example.org","origin_server_ts":3000,"content":{}}"#;
        assert!(
            parse_edit_relation(redacted, false, "@alice:example.org", "$orig:example.org")
                .is_none()
        );

        // Undecryptable edit from same sender targeting the same event is reported as undecryptable;
        // another sender or another target event is ignored.
        let utd = r#"{"event_id":"$u:example.org","sender":"@alice:example.org","origin_server_ts":4000,"content":{"algorithm":"m.megolm.v1.aes-sha2","ciphertext":"abc","m.relates_to":{"rel_type":"m.replace","event_id":"$orig:example.org"}}}"#;
        let (_, vu) =
            parse_edit_relation(utd, true, "@alice:example.org", "$orig:example.org").unwrap();
        assert!(vu.undecryptable && !vu.original);
        assert!(parse_edit_relation(utd, true, "@bob:example.org", "$orig:example.org").is_none());
        assert!(
            parse_edit_relation(utd, true, "@alice:example.org", "$other:example.org").is_none()
        );

        // Hostile huge body is bounded to MAX_EDIT_BODY_BYTES, and Debug leaks no text.
        let huge = format!(
            r#"{{"event_id":"$h:example.org","sender":"@alice:example.org","origin_server_ts":5000,"content":{{"m.new_content":{{"msgtype":"m.text","body":"{}"}},"m.relates_to":{{"rel_type":"m.replace","event_id":"$orig:example.org"}}}}}}"#,
            "s".repeat(MAX_EDIT_BODY_BYTES + 2000)
        );
        let (_, vh) =
            parse_edit_relation(&huge, false, "@alice:example.org", "$orig:example.org").unwrap();
        assert!(vh.body.len() <= MAX_EDIT_BODY_BYTES);
        assert!(vh.body.ends_with('…'));
        let history = EditHistory {
            versions: vec![v1, v0],
            truncated: false,
            timed_out: false,
        };
        let dbg = format!("{history:?} {:?}", history.versions);
        assert!(
            !dbg.contains("original text") && !dbg.contains("edited text"),
            "{dbg}"
        );
        assert!(dbg.contains("versions: 2"), "{dbg}");
    }
}
