//! The message details popup: who sent a message and when to the second, its event
//! ID, whether it was encrypted and how far it can be trusted, how far ours got, who
//! has read up to it, and its source.

use jiff::ZonedDateTime;

use crate::matrix::{
    EDIT_HISTORY_BUDGET, EditHistory, EditHistoryStop, EventSource, MAX_EDIT_PAGES,
    MAX_EDIT_VERSIONS, ReactionSenders, SOURCE_MAX, SourceKind,
};
use crate::model::{DeletedBy, ItemRef, Message, MsgKind, SendState, Shield};
use crate::text::{sanitize, sanitize_line, wrap};
use crate::time::Zone;

/// Maximum wrapped display lines shown per version in the edit history section.
pub const MAX_EDIT_VERSION_LINES: usize = 8;

/// Which page of the popup is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailsView {
    Facts,
    Source,
}

/// The source while it is asked for, once it is there, or why there is none.
#[derive(Clone)]
pub enum SourceState {
    Loading,
    Ready(Box<EventSource>),
    Missing(String),
}

/// Edit history for an edited message while it is asked for, once it is there, or why it
/// could not be fetched.
#[derive(Clone)]
pub enum EditHistoryState {
    NotEdited,
    Loading,
    Ready(EditHistory),
    Failed(String),
}

/// Counts and flags only: message content stays out of logs.
impl std::fmt::Debug for EditHistoryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotEdited => f.write_str("NotEdited"),
            Self::Loading => f.write_str("Loading"),
            Self::Ready(history) => f.debug_tuple("Ready").field(history).finish(),
            Self::Failed(_) => f.write_str("Failed(..)"),
        }
    }
}

/// How a line is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Muted,
    Warning,
}

/// One wrapped fact row cached per value-column width: `(label, line, tone)`.
pub type WrappedFact = (&'static str, String, Tone);

/// One fact: a label and its value.
#[derive(Clone, PartialEq, Eq)]
pub struct Fact {
    pub label: &'static str,
    pub value: String,
    pub tone: Tone,
    /// Optional cap on wrapped display lines (used by edit history version bodies).
    pub max_lines: Option<usize>,
}

/// Collapses runs of consecutive blank lines into a single blank line so huge newline
/// runs in hostile edits cannot blow up wrapping or row counts.
fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(1024));
    let mut prev_blank = false;
    for (i, line) in text.split('\n').enumerate() {
        let blank = line.trim().is_empty();
        if blank && prev_blank {
            continue;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
        prev_blank = blank;
    }
    out
}

#[derive(Clone)]
pub struct DetailsPopup {
    /// Numbers the request whose answer belongs to this popup.
    pub request: u64,
    sender: String,
    sender_id: Option<String>,
    sent: String,
    /// Who deleted it ("by carol (@carol:example.org)"), and why, for a deleted message.
    deleted: Option<(String, Option<String>)>,
    edited: bool,
    /// When the latest edit was sent, once the source has said.
    edited_at: Option<String>,
    pub event_id: Option<String>,
    encryption: (String, bool),
    /// How far a message of ours got; `None` for other people's.
    /// How far the message, and our changes to it, got: one line each.
    delivery: Vec<String>,
    readers: Vec<String>,
    more_readers: usize,
    has_reactions: bool,
    reactions: Vec<ReactionSenders>,
    pub history: EditHistoryState,
    pub source: SourceState,
    pub view: DetailsView,
    pub lines: crate::scroll::Text,
    /// The source's lines wrapped to the width they were last drawn at.
    pub wrapped: Option<(usize, Vec<(String, Tone)>)>,
    /// The facts' lines wrapped to the value-column width they were last drawn at.
    pub wrapped_facts: Option<(usize, Vec<WrappedFact>)>,
}

/// Hand-written: who sent what, and the source, stay out of logs.
impl std::fmt::Debug for DetailsPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetailsPopup")
            .field("request", &self.request)
            .field("view", &self.view)
            .field("loading", &matches!(self.source, SourceState::Loading))
            .field("history", &self.history)
            .finish_non_exhaustive()
    }
}

/// How far `message` got, for a message of ours, and then each change of ours to it
/// that could not be sent (on anyone's message: a reaction, a deletion as a moderator).
fn delivery(message: &Message) -> Vec<String> {
    let mut lines: Vec<String> = message
        .own
        .then(|| match message.state {
            SendState::Sent => "Sent".to_owned(),
            SendState::Sending => message.sending_label(),
            SendState::Failed => message.failed_label(),
        })
        .into_iter()
        .collect();
    let not_sent = |what: &str, why: &str| {
        let why = sanitize_line(why);
        if why.is_empty() {
            format!("{what}: not sent")
        } else {
            format!("{what}: not sent: {why}")
        }
    };
    if let Some(why) = &message.edit_error {
        lines.push(not_sent("Edit", why));
    }
    if let Some(why) = &message.delete_error {
        lines.push(not_sent("Deletion", why));
    }
    let refused = message.reactions.iter().filter(|r| r.failed).count();
    for reaction in message.reactions.iter().filter(|r| r.failed) {
        // The key is text the user chose; a custom emoji's is an address.
        let key = if reaction.key.trim_start().starts_with("mxc://") {
            "(custom emoji)".to_owned()
        } else {
            crate::text::truncate(&sanitize_line(&reaction.key), 20)
        };
        // (Of several, only the first one's reason is known.)
        let why = message.reaction_error.as_deref().filter(|_| refused == 1);
        lines.push(not_sent(
            &format!("Reaction {key}"),
            why.unwrap_or_default(),
        ));
    }
    if let Some(why) = &message.vote_error {
        lines.push(not_sent("Vote", why));
    }
    lines.extend(message.waits.labels().map(str::to_owned));
    if message.held {
        lines.push("Waiting for a failed change before it".to_owned());
    }
    lines
}

impl DetailsPopup {
    /// The details of `message`, as far as the timeline knows them. `room_encrypted`
    /// says what becomes of a message of ours that is not sent yet; `show_readers`
    /// is the `read_markers` setting.
    pub fn new(message: &Message, room_encrypted: bool, show_readers: bool, request: u64) -> Self {
        let event_id = match &message.item {
            Some(ItemRef::Event(id)) => Some(id.clone()),
            Some(ItemRef::Transaction(_)) => None,
            // The demo's messages have made-up ids at most.
            None => None,
        };
        let delivery = delivery(message);
        let (readers, more_readers) = if show_readers {
            let names: Vec<String> = message
                .read_by
                .readers
                .iter()
                .map(|reader| {
                    let name = sanitize_line(&reader.shown_name());
                    match sanitize_line(&reader.time) {
                        time if time.is_empty() => name,
                        time => format!("{name} · {time}"),
                    }
                })
                .collect();
            let more = (message.read_by.total as usize).saturating_sub(names.len());
            (names, more)
        } else {
            (Vec::new(), 0)
        };
        // Plain text: someone else's reason and name, never Markdown.
        let deleted = message.deleted.as_ref().map(|deletion| {
            let by = match &deletion.by {
                DeletedBy::Sender => "yes".to_owned(),
                DeletedBy::Us => "by you".to_owned(),
                DeletedBy::Other { user_id, name } => {
                    // With the user ID always; the name may carry it already.
                    let id = sanitize_line(user_id);
                    let name = sanitize_line(name);
                    let name = name.strip_suffix(&format!(" ({id})")).unwrap_or(&name);
                    if name == id {
                        format!("by {id}")
                    } else {
                        format!("by {name} ({id})")
                    }
                }
            };
            (by, deletion.reason.as_deref().map(sanitize_line))
        });
        Self {
            request,
            sender: sanitize_line(&message.sender),
            sender_id: message.sender_id.as_deref().map(sanitize_line),
            sent: message.sent_at.and_then(local).map_or_else(
                || {
                    let rough = format!("{} {}", message.day, message.time);
                    match sanitize_line(rough.trim()) {
                        rough if rough.is_empty() => "not known".to_owned(),
                        rough => rough,
                    }
                },
                |at| exact(&at),
            ),
            deleted,
            edited: message.edited,
            edited_at: None,
            event_id: event_id.map(|id| sanitize_line(&id)),
            encryption: encryption(message, room_encrypted),
            delivery,
            readers,
            more_readers,
            has_reactions: !message.reactions.is_empty(),
            reactions: Vec::new(),
            history: if message.edited {
                EditHistoryState::Loading
            } else {
                EditHistoryState::NotEdited
            },
            source: SourceState::Loading,
            view: DetailsView::Facts,
            lines: crate::scroll::Text::default(),
            wrapped: None,
            wrapped_facts: None,
        }
    }

    /// Takes the worker's answer.
    pub fn set_source(&mut self, result: Result<Box<EventSource>, String>) {
        self.source = match result {
            Ok(source) => {
                self.edited_at = source.edited_at.and_then(local).map(|at| exact(&at));
                self.reactions = source
                    .reactions
                    .iter()
                    .map(|group| {
                        let key = if group.key.trim_start().starts_with("mxc://") {
                            "(custom emoji)".to_owned()
                        } else {
                            crate::text::truncate(&sanitize_line(&group.key), 20)
                        };
                        let senders = group.senders.iter().map(|s| sanitize_line(s)).collect();
                        ReactionSenders {
                            key,
                            senders,
                            more: group.more,
                        }
                    })
                    .collect();
                SourceState::Ready(source)
            }
            Err(reason) => {
                self.reactions.clear();
                SourceState::Missing(sanitize_line(&reason))
            }
        };
        self.wrapped = None;
        self.wrapped_facts = None;
    }

    /// Takes the worker's edit-history answer. Does not touch `edited_at` so the
    /// `Edited` fact stays identical regardless of whether source or history arrives first.
    pub fn set_edit_history(&mut self, result: Result<EditHistory, String>) {
        self.history = match result {
            Ok(mut history) => {
                for version in &mut history.versions {
                    version.body = collapse_blank_lines(&sanitize(&version.body));
                }
                EditHistoryState::Ready(history)
            }
            Err(reason) => EditHistoryState::Failed(sanitize_line(&reason)),
        };
        self.wrapped_facts = None;
    }

    /// The worker has stopped: what is still on its way does not come any more.
    pub fn stop_waiting(&mut self) {
        if matches!(self.source, SourceState::Loading) {
            self.set_source(Err(
                "The connection stopped before the source came".to_owned()
            ));
        }
        if matches!(self.history, EditHistoryState::Loading) {
            self.set_edit_history(Err(
                "The connection stopped before the edit history came".to_owned()
            ));
        }
    }

    /// The facts wrapped to `value_room` columns (cached per width until source or edit
    /// history changes), capping long history version bodies at [`MAX_EDIT_VERSION_LINES`].
    pub fn wrapped_facts(&mut self, value_room: usize) -> &[WrappedFact] {
        let value_room = value_room.max(8);
        if self
            .wrapped_facts
            .as_ref()
            .is_none_or(|(at, _)| *at != value_room)
        {
            let mut rows = Vec::new();
            for fact in self.facts() {
                let parts = wrap(&fact.value, value_room);
                let total = parts.len();
                let limit = fact.max_lines.unwrap_or(total);
                for (n, part) in parts.into_iter().take(limit).enumerate() {
                    let label = if n == 0 { fact.label } else { "" };
                    rows.push((label, part, fact.tone));
                }
                if total > limit {
                    let omitted = total - limit;
                    let noun = if omitted == 1 { "line" } else { "lines" };
                    rows.push((
                        "",
                        format!("… {omitted} more {noun} · v source"),
                        Tone::Muted,
                    ));
                }
            }
            self.wrapped_facts = Some((value_room, rows));
        }
        self.wrapped_facts
            .as_ref()
            .map(|(_, rows)| rows.as_slice())
            .unwrap_or(&[])
    }

    /// The facts, top to bottom. A label is given once, for the first line of its value.
    pub fn facts(&self) -> Vec<Fact> {
        let fact = |label, value: String, tone| Fact {
            label,
            value,
            tone,
            max_lines: None,
        };
        let mut out = vec![fact(
            "From",
            if self.sender.is_empty() {
                "not known".to_owned()
            } else {
                self.sender.clone()
            },
            Tone::Normal,
        )];
        if let Some(id) = &self.sender_id {
            out.push(fact("", id.clone(), Tone::Muted));
        }
        out.push(fact("Sent", self.sent.clone(), Tone::Normal));
        if let Some((by, reason)) = &self.deleted {
            out.push(fact("Deleted", by.clone(), Tone::Normal));
            if let Some(reason) = reason {
                out.push(fact("Reason", reason.clone(), Tone::Normal));
            }
        }
        if self.edited {
            let when = match (&self.edited_at, &self.source) {
                (Some(at), _) => at.clone(),
                (None, SourceState::Loading) => "yes (asking when…)".to_owned(),
                (None, _) => "yes (when is not known)".to_owned(),
            };
            out.push(fact("Edited", when, Tone::Normal));
        }
        out.push(fact(
            "Event ID",
            self.event_id
                .clone()
                .unwrap_or_else(|| "none yet (not on the server)".to_owned()),
            Tone::Normal,
        ));
        let (security, warning) = &self.encryption;
        out.push(fact(
            "Security",
            security.clone(),
            if *warning {
                Tone::Warning
            } else {
                Tone::Normal
            },
        ));
        for (n, line) in self.delivery.iter().enumerate() {
            let label = if n == 0 { "Delivery" } else { "" };
            out.push(fact(label, line.clone(), Tone::Normal));
        }
        for (n, reader) in self.readers.iter().enumerate() {
            let label = if n == 0 { "Read by" } else { "" };
            out.push(fact(label, reader.clone(), Tone::Normal));
        }
        if self.more_readers > 0 {
            let label = if self.readers.is_empty() {
                "Read by"
            } else {
                ""
            };
            out.push(fact(
                label,
                format!("and {} more", self.more_readers),
                Tone::Muted,
            ));
        }
        if !self.reactions.is_empty() {
            for (n, group) in self.reactions.iter().enumerate() {
                let label = if n == 0 { "Reactions" } else { "" };
                let mut value = format!("{}  {}", group.key, group.senders.join(", "));
                if group.more > 0 {
                    value.push_str(&format!(", and {} more", group.more));
                }
                out.push(fact(label, value, Tone::Normal));
            }
        } else if self.has_reactions && matches!(self.source, SourceState::Loading) {
            out.push(fact("Reactions", "asking who…".to_owned(), Tone::Muted));
        }
        match &self.history {
            EditHistoryState::NotEdited => {}
            EditHistoryState::Loading => {
                out.push(fact(
                    "History",
                    "asking for previous versions…".to_owned(),
                    Tone::Muted,
                ));
            }
            EditHistoryState::Failed(reason) => {
                out.push(fact("History", reason.clone(), Tone::Muted));
            }
            EditHistoryState::Ready(history) => {
                for (idx, version) in history.versions.iter().enumerate() {
                    let when = version
                        .timestamp
                        .and_then(local)
                        .map_or_else(|| "time not known".to_owned(), |at| exact(&at));
                    let heading = if version.original {
                        format!("{when} · original")
                    } else if idx == 0 {
                        format!("{when} · latest")
                    } else {
                        when
                    };
                    let label = if idx == 0 { "History" } else { "" };
                    out.push(fact(label, heading, Tone::Muted));
                    if let Some(shield) = version.shield {
                        let shield_tone = if shield.serious() || shield == Shield::NotEncrypted {
                            Tone::Warning
                        } else {
                            Tone::Muted
                        };
                        out.push(fact("", shield.label().to_owned(), shield_tone));
                    }
                    let (body, tone) = if version.body.is_empty() {
                        ("(empty)".to_owned(), Tone::Muted)
                    } else if version.undecryptable {
                        (version.body.clone(), Tone::Warning)
                    } else {
                        (version.body.clone(), Tone::Normal)
                    };
                    out.push(Fact {
                        label: "",
                        value: body,
                        tone,
                        max_lines: Some(MAX_EDIT_VERSION_LINES),
                    });
                }
                if !history.versions.iter().any(|v| !v.original) && history.stopped.is_none() {
                    out.push(fact("", "no earlier edits found".to_owned(), Tone::Muted));
                }
                if let Some(stop) = history.stopped {
                    let note = match stop {
                        EditHistoryStop::VersionsLimit => {
                            format!("… older edits not shown (limit {MAX_EDIT_VERSIONS} versions)")
                        }
                        EditHistoryStop::PagesLimit => format!(
                            "… stopped after {MAX_EDIT_PAGES} pages; older edits may be missing"
                        ),
                        EditHistoryStop::TimedOut => format!(
                            "… stopped after {} s; older edits may be missing",
                            EDIT_HISTORY_BUDGET.as_secs()
                        ),
                        EditHistoryStop::Error => {
                            "… could not load older edits (server error)".to_owned()
                        }
                    };
                    out.push(fact("", note, Tone::Muted));
                }
            }
        }
        out
    }

    /// The source page, line by line before wrapping: what is shown, then the JSON.
    pub fn source_lines(&self) -> Vec<(String, Tone)> {
        let source = match &self.source {
            SourceState::Loading => return vec![("Loading the source…".to_owned(), Tone::Muted)],
            SourceState::Missing(reason) => return vec![(reason.clone(), Tone::Muted)],
            SourceState::Ready(source) => source,
        };
        let what = match source.kind {
            SourceKind::Plain => "The event as the server sent it:",
            SourceKind::Decrypted => {
                "The event as this device decrypted it (the server holds it encrypted):"
            }
            SourceKind::Encrypted => {
                "The encrypted event, as the server holds it: this device could not decrypt it."
            }
        };
        let mut out = vec![(what.to_owned(), Tone::Muted)];
        out.extend(
            source
                .json
                .lines()
                .map(|line| (line.to_owned(), Tone::Normal)),
        );
        if let Some(edit) = &source.edit_json {
            out.push((String::new(), Tone::Normal));
            out.push(("Its latest edit:".to_owned(), Tone::Muted));
            out.extend(edit.lines().map(|line| (line.to_owned(), Tone::Normal)));
        }
        if source.cut {
            out.push((
                format!("… cut here: longer than {} KB", SOURCE_MAX / 1024),
                Tone::Warning,
            ));
        }
        out
    }

    /// What copying on the source page puts on the clipboard: the JSON, and the latest
    /// edit's after a blank line. `Err` says why there is nothing.
    pub fn source_json(&self) -> Result<String, String> {
        match &self.source {
            SourceState::Loading => Err("The source has not arrived yet".to_owned()),
            SourceState::Missing(reason) => Err(reason.clone()),
            SourceState::Ready(source) => Ok(match &source.edit_json {
                Some(edit) => format!("{}\n\n{edit}", source.json),
                None => source.json.clone(),
            }),
        }
    }

    /// Switches between the facts and the source, from the top.
    pub fn flip(&mut self) {
        self.view = match self.view {
            DetailsView::Facts => DetailsView::Source,
            DetailsView::Source => DetailsView::Facts,
        };
        self.lines.scroll = 0;
    }
}

fn local(millis: u64) -> Option<ZonedDateTime> {
    Zone::Local.at_millis(millis)
}

/// A moment to the second, with the date and the offset from UTC.
pub fn exact(at: &ZonedDateTime) -> String {
    at.strftime("%a %-d %b %Y, %H:%M:%S (UTC%:z)").to_string()
}

/// Whether the message was encrypted, in words that say how far it can be trusted
/// (the wording of the timeline's warnings), and whether that is a warning.
fn encryption(message: &Message, room_encrypted: bool) -> (String, bool) {
    if message.kind == MsgKind::Undecryptable {
        // What the message says in place of its text.
        return (format!("Encrypted · {}", message.body), true);
    }
    match message.shield {
        Some(Shield::NotEncrypted) => ("Not encrypted, in an encrypted room".to_owned(), true),
        Some(shield) if message.encrypted => {
            (format!("Encrypted · {}", shield.label()), shield.serious())
        }
        _ if message.encrypted => ("Encrypted · no doubts about the sender".to_owned(), false),
        _ if message.own && message.state != SendState::Sent && room_encrypted => {
            ("Encrypted when it is sent".to_owned(), false)
        }
        _ => ("Not encrypted".to_owned(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ReadBy, Reader, UtdWhy};
    use jiff::civil::date;
    use jiff::tz::{Offset, TimeZone};

    fn message() -> Message {
        Message {
            id: "x".into(),
            item: Some(ItemRef::Event("$ev:example.org".into())),
            sender: "Alice\u{1b}[31m".into(),
            sender_id: Some("@alice:example.org".into()),
            day: "Today".into(),
            time: "14:05".into(),
            body: "secret words".into(),
            ..Message::default()
        }
    }

    fn value(popup: &DetailsPopup, label: &str) -> String {
        popup
            .facts()
            .into_iter()
            .find(|fact| fact.label == label)
            .map(|fact| fact.value)
            .unwrap_or_else(|| panic!("no {label}"))
    }

    fn source(kind: SourceKind, edit: bool) -> Box<EventSource> {
        Box::new(EventSource {
            kind,
            json: "{\n  \"type\": \"m.room.message\"\n}".into(),
            edit_json: edit.then(|| "{\n  \"type\": \"edit\"\n}".into()),
            edited_at: edit.then_some(1_700_000_000_000),
            cut: false,
            reactions: Vec::new(),
        })
    }

    #[test]
    fn times_are_given_to_the_second_with_the_offset() {
        let at = date(2026, 11, 14)
            .at(14, 5, 33, 0)
            .to_zoned_datetime(TimeZone::fixed(Offset::constant(1)))
            .unwrap();
        assert_eq!(exact(&at), "Sat 14 Nov 2026, 14:05:33 (UTC+01:00)");
    }

    #[test]
    fn facts_name_the_sender_safely_and_fall_back_to_the_rough_time() {
        let popup = DetailsPopup::new(&message(), false, true, 1);
        assert_eq!(value(&popup, "From"), "Alice[31m");
        assert!(
            popup
                .facts()
                .iter()
                .any(|fact| fact.label.is_empty() && fact.value == "@alice:example.org")
        );
        assert_eq!(value(&popup, "Sent"), "Today 14:05");
        assert_eq!(value(&popup, "Event ID"), "$ev:example.org");
        assert_eq!(value(&popup, "Security"), "Not encrypted");
        // Other people's messages have no delivery to speak of.
        assert!(popup.facts().iter().all(|fact| fact.label != "Delivery"));

        let mut with_time = message();
        with_time.sent_at = Some(1_700_000_000_000);
        let popup = DetailsPopup::new(&with_time, false, true, 1);
        assert_eq!(
            value(&popup, "Sent"),
            exact(&local(1_700_000_000_000).unwrap())
        );
    }

    #[test]
    fn security_uses_the_timeline_wording() {
        let mut encrypted = message();
        encrypted.encrypted = true;
        let popup = DetailsPopup::new(&encrypted, true, true, 1);
        assert_eq!(
            value(&popup, "Security"),
            "Encrypted · no doubts about the sender"
        );
        encrypted.shield = Some(Shield::UnverifiedDevice);
        let popup = DetailsPopup::new(&encrypted, true, true, 1);
        assert_eq!(
            value(&popup, "Security"),
            format!("Encrypted · {}", Shield::UnverifiedDevice.label())
        );
        assert!(popup.facts().iter().any(|fact| fact.tone == Tone::Warning));

        encrypted.shield = Some(Shield::SenderMismatch);
        let popup = DetailsPopup::new(&encrypted, true, true, 1);
        let mismatch = value(&popup, "Security");
        assert_eq!(
            mismatch,
            format!("Encrypted · {}", Shield::SenderMismatch.label())
        );
        assert!(mismatch.contains("sent on the sender's behalf"));
        assert!(mismatch.contains("not this room's bridge"));
        assert!(
            popup
                .facts()
                .iter()
                .any(|fact| fact.label == "Security" && fact.tone == Tone::Warning)
        );

        let mut locked = message();
        locked.kind = MsgKind::Undecryptable;
        locked.utd = Some(UtdWhy::SentBeforeJoin);
        locked.body = UtdWhy::SentBeforeJoin.text().to_owned();
        let popup = DetailsPopup::new(&locked, true, true, 1);
        assert_eq!(
            value(&popup, "Security"),
            format!("Encrypted · {}", UtdWhy::SentBeforeJoin.text())
        );

        let mut clear = message();
        clear.shield = Some(Shield::NotEncrypted);
        let popup = DetailsPopup::new(&clear, true, true, 1);
        assert_eq!(
            value(&popup, "Security"),
            "Not encrypted, in an encrypted room"
        );
    }

    #[test]
    fn our_own_messages_say_how_far_they_got() {
        let mut own = message();
        own.own = true;
        own.state = SendState::Failed;
        own.send_error = Some("too large".into());
        own.item = Some(ItemRef::Transaction("t1".into()));
        let popup = DetailsPopup::new(&own, true, true, 1);
        assert_eq!(value(&popup, "Delivery"), "✕ not sent: too large");
        assert_eq!(value(&popup, "Event ID"), "none yet (not on the server)");
        assert_eq!(value(&popup, "Security"), "Encrypted when it is sent");
    }

    /// Changes of ours that could not be sent are listed under Delivery, on someone
    /// else's message too; a message held up behind one says so.
    #[test]
    fn changes_that_were_not_sent_are_listed() {
        let lines = |popup: &DetailsPopup| -> Vec<(&'static str, String)> {
            let facts = popup.facts();
            let at = facts.iter().position(|fact| fact.label == "Delivery");
            at.map(|at| {
                facts[at..]
                    .iter()
                    .take_while(|fact| fact.label == "Delivery" || fact.label.is_empty())
                    .map(|fact| (fact.label, fact.value.clone()))
                    .collect()
            })
            .unwrap_or_default()
        };
        let mut theirs = message();
        theirs.delete_error = Some("not allowed in this room".into());
        theirs.reactions = vec![
            crate::model::Reaction {
                key: "👍\u{1b}[31m".into(),
                count: 2,
                own: true,
                failed: true,
            },
            crate::model::Reaction {
                key: "mxc://example.org/party".into(),
                count: 1,
                own: true,
                failed: true,
            },
            crate::model::Reaction {
                key: "🎉".into(),
                count: 1,
                own: true,
                failed: false,
            },
        ];
        assert_eq!(
            lines(&DetailsPopup::new(&theirs, false, true, 1)),
            [
                (
                    "Delivery",
                    "Deletion: not sent: not allowed in this room".to_owned()
                ),
                ("", "Reaction 👍[31m: not sent".to_owned()),
                ("", "Reaction (custom emoji): not sent".to_owned()),
            ]
        );
        let mut poll = message();
        poll.vote_error = Some("not allowed in this room".into());
        assert_eq!(
            lines(&DetailsPopup::new(&poll, false, true, 1)),
            [(
                "Delivery",
                "Vote: not sent: not allowed in this room".to_owned()
            )]
        );
        let mut own = message();
        own.own = true;
        own.edit_error = Some("not allowed in this room".into());
        assert_eq!(
            lines(&DetailsPopup::new(&own, false, true, 1)),
            [
                ("Delivery", "Sent".to_owned()),
                ("", "Edit: not sent: not allowed in this room".to_owned()),
            ]
        );
        let mut waiting = message();
        waiting.own = true;
        waiting.state = SendState::Sending;
        waiting.held = true;
        assert_eq!(
            lines(&DetailsPopup::new(&waiting, false, true, 1)),
            [
                ("Delivery", "◌ sending".to_owned()),
                ("", "Waiting for a failed change before it".to_owned()),
            ]
        );
    }

    #[test]
    fn readers_are_listed_when_read_markers_are_wanted() {
        let mut read = message();
        read.read_by = ReadBy {
            readers: vec![
                Reader {
                    name: "bob".into(),
                    time: "14:06".into(),
                    ..Default::default()
                },
                Reader {
                    name: "carol\u{7}".into(),
                    time: String::new(),
                    ..Default::default()
                },
            ],
            total: 5,
        };
        let popup = DetailsPopup::new(&read, false, true, 1);
        let lines: Vec<(&str, String)> = popup
            .facts()
            .into_iter()
            .skip_while(|fact| fact.label != "Read by")
            .map(|fact| (fact.label, fact.value))
            .collect();
        assert_eq!(
            lines,
            [
                ("Read by", "bob · 14:06".to_owned()),
                ("", "carol".to_owned()),
                ("", "and 3 more".to_owned()),
            ]
        );
        let quiet = DetailsPopup::new(&read, false, false, 1);
        assert!(quiet.facts().iter().all(|fact| fact.label != "Read by"));
    }

    #[test]
    fn the_source_says_which_json_it_is_and_brings_the_edit_time() {
        let mut edited = message();
        edited.edited = true;
        let mut popup = DetailsPopup::new(&edited, true, true, 1);
        assert_eq!(value(&popup, "Edited"), "yes (asking when…)");
        assert_eq!(popup.source_lines()[0].0, "Loading the source…");
        assert!(popup.source_json().is_err());

        popup.set_source(Ok(source(SourceKind::Decrypted, true)));
        assert_eq!(
            value(&popup, "Edited"),
            exact(&local(1_700_000_000_000).unwrap())
        );
        let lines = popup.source_lines();
        assert!(lines[0].0.contains("decrypted"));
        assert!(lines.iter().any(|(line, _)| line == "Its latest edit:"));
        assert_eq!(
            popup.source_json().unwrap(),
            "{\n  \"type\": \"m.room.message\"\n}\n\n{\n  \"type\": \"edit\"\n}"
        );

        popup.set_source(Ok(source(SourceKind::Encrypted, false)));
        assert!(popup.source_lines()[0].0.contains("could not decrypt"));
        assert_eq!(value(&popup, "Edited"), "yes (when is not known)");

        popup.set_source(Err("This message is no longer loaded\u{1b}".into()));
        assert_eq!(
            popup.source_lines(),
            [("This message is no longer loaded".to_owned(), Tone::Muted)]
        );
    }

    /// A deleted message says who deleted it, with their user ID, and why, right after
    /// when it was sent; the reason as plain text, whole.
    #[test]
    fn a_deleted_message_says_who_and_why() {
        use crate::model::Deletion;
        let deleted = |by: DeletedBy, reason: Option<&str>| {
            let message = Message {
                kind: crate::model::MsgKind::Redacted,
                body: "Message deleted".into(),
                deleted: Some(Deletion {
                    reason: reason.map(Into::into),
                    by,
                }),
                ..message()
            };
            DetailsPopup::new(&message, false, true, 1)
        };
        let reason = "spam link; see the room rules pinned at the top for what is allowed here";
        let carol = || DeletedBy::Other {
            user_id: "@carol:example.org".into(),
            name: "carol".into(),
        };
        let popup = deleted(carol(), Some(reason));
        let labels: Vec<&str> = popup.facts().iter().map(|fact| fact.label).collect();
        let sent = labels.iter().position(|label| *label == "Sent").unwrap();
        assert_eq!(labels[sent + 1..sent + 3], ["Deleted", "Reason"]);
        assert_eq!(value(&popup, "Deleted"), "by carol (@carol:example.org)");
        assert_eq!(value(&popup, "Reason"), reason);
        // A name told apart already carries the ID: it is not said twice.
        let told_apart = DeletedBy::Other {
            user_id: "@carol:example.org".into(),
            name: "carol (@carol:example.org)".into(),
        };
        let popup = deleted(told_apart, None);
        assert_eq!(value(&popup, "Deleted"), "by carol (@carol:example.org)");
        assert!(popup.facts().iter().all(|fact| fact.label != "Reason"));
        // Known by the ID only.
        let unnamed = DeletedBy::Other {
            user_id: "@carol:example.org".into(),
            name: "@carol:example.org".into(),
        };
        assert_eq!(
            value(&deleted(unnamed, None), "Deleted"),
            "by @carol:example.org"
        );
        assert_eq!(value(&deleted(DeletedBy::Us, None), "Deleted"), "by you");
        assert_eq!(value(&deleted(DeletedBy::Sender, None), "Deleted"), "yes");
        // Someone else's text, made safe for one line; nothing of it in Debug.
        let popup = deleted(carol(), Some("red\u{1b}[31m\u{202e}text"));
        assert_eq!(value(&popup, "Reason"), "red[31mtext");
        let debug = format!("{popup:?}");
        assert!(
            !debug.contains("red") && !debug.contains("carol"),
            "{debug}"
        );
        // Not deleted: no such facts.
        let popup = DetailsPopup::new(&message(), false, true, 1);
        assert!(popup.facts().iter().all(|fact| fact.label != "Deleted"));
    }

    #[test]
    fn debug_output_shows_nothing_of_the_message() {
        let mut popup = DetailsPopup::new(&message(), false, true, 1);
        popup.set_source(Ok(source(SourceKind::Plain, true)));
        let debug = format!("{popup:?}");
        for secret in ["Alice", "alice", "$ev", "secret", "m.room.message"] {
            assert!(!debug.contains(secret), "{secret} in {debug}");
        }
    }

    #[test]
    fn reactions_show_loading_then_resolved_senders_with_custom_emoji_and_cap() {
        let mut msg = message();
        msg.reactions = vec![
            crate::model::Reaction {
                key: "👍".into(),
                count: 25,
                own: true,
                failed: false,
            },
            crate::model::Reaction {
                key: "mxc://example.org/custom".into(),
                count: 1,
                own: false,
                failed: false,
            },
        ];

        let mut popup = DetailsPopup::new(&msg, false, true, 1);
        let loading_facts = popup.facts();
        let loading_rxn = loading_facts
            .iter()
            .find(|f| f.label == "Reactions")
            .expect("loading Reactions fact");
        assert_eq!(loading_rxn.value, "asking who…");
        assert_eq!(loading_rxn.tone, Tone::Muted);

        let mut src = source(SourceKind::Plain, false);
        src.reactions = vec![
            ReactionSenders {
                key: "👍".into(),
                senders: vec!["Alice\u{1b}[31m".into(), "Bob".into()],
                more: 5,
            },
            ReactionSenders {
                key: "mxc://example.org/custom".into(),
                senders: vec!["Carol".into()],
                more: 0,
            },
        ];
        popup.set_source(Ok(src));

        let facts = popup.facts();
        let rxn_rows: Vec<&Fact> = facts
            .iter()
            .skip_while(|f| f.label != "Reactions")
            .take(2)
            .collect();
        assert_eq!(rxn_rows.len(), 2);
        assert_eq!(rxn_rows[0].label, "Reactions");
        assert_eq!(rxn_rows[0].value, "👍  Alice[31m, Bob, and 5 more");
        assert_eq!(rxn_rows[0].tone, Tone::Normal);
        assert_eq!(rxn_rows[1].label, "");
        assert_eq!(rxn_rows[1].value, "(custom emoji)  Carol");

        let debug = format!("{popup:?}");
        for secret in ["Alice", "Bob", "Carol", "👍", "mxc://", "custom"] {
            assert!(!debug.contains(secret), "{secret} in {debug}");
        }
    }

    #[test]
    fn edit_history_renders_versions_shields_stop_reasons_line_cap_and_stays_out_of_debug() {
        use crate::matrix::{EditHistory, EditHistoryStop, EditVersion};

        // Unedited messages carry no History row.
        let plain = DetailsPopup::new(&message(), false, true, 1);
        assert!(plain.facts().iter().all(|f| f.label != "History"));

        // Edited message starts in Loading state.
        let mut edited = message();
        edited.edited = true;
        let mut popup = DetailsPopup::new(&edited, true, true, 1);
        assert_eq!(value(&popup, "History"), "asking for previous versions…");

        // Arrival order of set_source vs set_edit_history produces the exact same Edited fact.
        let hist = EditHistory {
            versions: vec![
                EditVersion {
                    body: "latest secret\u{1b}[31m".into(),
                    timestamp: Some(1_700_000_060_000),
                    original: false,
                    undecryptable: false,
                    shield: Some(Shield::SenderMismatch),
                },
                EditVersion {
                    body: "middle revision".into(),
                    timestamp: Some(1_700_000_030_000),
                    original: false,
                    undecryptable: false,
                    shield: Some(Shield::Unconfirmed),
                },
                EditVersion {
                    body: "original words".into(),
                    timestamp: Some(1_700_000_000_000),
                    original: true,
                    undecryptable: false,
                    shield: None,
                },
            ],
            stopped: Some(EditHistoryStop::VersionsLimit),
        };
        let mut src_a = source(SourceKind::Decrypted, false);
        src_a.edited_at = Some(1_700_000_090_000);
        let src_b = src_a.clone();

        let mut history_first = DetailsPopup::new(&edited, true, true, 1);
        history_first.set_edit_history(Ok(hist.clone()));
        assert_eq!(value(&history_first, "Edited"), "yes (asking when…)");
        history_first.set_source(Ok(src_a));

        let mut source_first = DetailsPopup::new(&edited, true, true, 1);
        source_first.set_source(Ok(src_b));
        source_first.set_edit_history(Ok(hist.clone()));
        assert_eq!(
            value(&history_first, "Edited"),
            value(&source_first, "Edited")
        );
        assert_eq!(
            value(&history_first, "Edited"),
            exact(&local(1_700_000_090_000).unwrap())
        );

        popup.set_edit_history(Ok(hist));
        let rows: Vec<(&str, String, Tone)> = popup
            .facts()
            .into_iter()
            .skip_while(|f| f.label != "History")
            .map(|f| (f.label, f.value, f.tone))
            .collect();
        assert_eq!(rows.len(), 9, "{rows:?}");
        assert_eq!(rows[0].0, "History");
        assert!(rows[0].1.ends_with(" · latest"), "{}", rows[0].1);
        assert_eq!(rows[0].2, Tone::Muted);
        assert_eq!(rows[1].1, Shield::SenderMismatch.label());
        assert_eq!(rows[1].2, Tone::Warning);
        assert_eq!(rows[2].1, "latest secret[31m");
        assert_eq!(rows[2].2, Tone::Normal);
        assert!(!rows[3].1.contains("latest") && !rows[3].1.contains("original"));
        assert_eq!(rows[4].1, Shield::Unconfirmed.label());
        assert_eq!(rows[4].2, Tone::Muted);
        assert_eq!(rows[5].1, "middle revision");
        assert!(rows[6].1.ends_with(" · original"), "{}", rows[6].1);
        assert_eq!(rows[7].1, "original words");
        assert!(rows[8].1.contains("limit 50 versions"), "{}", rows[8].1);

        // Distinct stop reasons render distinct accurate notes.
        for (stop, needle) in [
            (EditHistoryStop::PagesLimit, "10 pages"),
            (EditHistoryStop::TimedOut, "10 s"),
            (EditHistoryStop::Error, "server error"),
        ] {
            popup.set_edit_history(Ok(EditHistory {
                versions: vec![EditVersion {
                    body: "orig".into(),
                    timestamp: None,
                    original: true,
                    undecryptable: false,
                    shield: None,
                }],
                stopped: Some(stop),
            }));
            assert!(
                popup.facts().iter().any(|f| f.value.contains(needle)),
                "missing {needle} for {stop:?}"
            );
        }

        // Blank-line collapsing, 8-line cap per version, and width caching.
        let mut spammy = String::from("line 1\n\n\n\n\n\nline 2");
        for i in 3..=20 {
            spammy.push_str(&format!("\nline {i}"));
        }
        popup.set_edit_history(Ok(EditHistory {
            versions: vec![EditVersion {
                body: spammy,
                timestamp: None,
                original: true,
                undecryptable: false,
                shield: None,
            }],
            stopped: None,
        }));
        assert!(popup.wrapped_facts.is_none());
        let wrapped = popup.wrapped_facts(40).to_vec();
        assert!(popup.wrapped_facts.as_ref().is_some_and(|(w, _)| *w == 40));
        // Collapsed 6 consecutive newlines into 1 blank line -> 21 lines total, capped at 8 + 13 more.
        let more_row = wrapped
            .iter()
            .find(|(_, text, _)| text.contains("more lines · v source"))
            .expect("line cap footer");
        assert_eq!(more_row.1, "… 13 more lines · v source");
        assert_eq!(more_row.2, Tone::Muted);
        assert!(wrapped.iter().all(|(_, text, _)| text != "line 20"));

        // Neither version text nor error details leak into Debug.
        popup.set_edit_history(Ok(EditHistory {
            versions: vec![EditVersion {
                body: "latest secret".into(),
                timestamp: None,
                original: true,
                undecryptable: false,
                shield: None,
            }],
            stopped: None,
        }));
        let debug = format!("{popup:?}");
        assert!(!debug.contains("latest secret"), "{debug}");
        popup.set_edit_history(Err("secret server error\u{1b}[31m".into()));
        assert_eq!(value(&popup, "History"), "secret server error[31m");
        let debug_err = format!("{popup:?}");
        assert!(!debug_err.contains("secret server error"), "{debug_err}");
    }
}
