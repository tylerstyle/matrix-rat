//! What the agent channel does with one message that the caller names: hand over its
//! file, change it, add a reaction, and read what stands before it.
//!
//! The message is asked for from the server each time, and so is every edit of it:
//! what the room's timeline here holds can be older than what the message says now,
//! and who sent it is judged by what is known of the sender's devices now. What a
//! message says, which file it holds and whose word that is all come from the same
//! event (see [`collect::vouched`]). With an edit, both must stand up to the strict
//! judgement: the message, because it is what the caller named, and the edit, because
//! the file is the edit's.
//!
//! Older messages are paged with `room.messages`, as an archive does it, and not with
//! an event-focused timeline: the SDK keeps one of those for good for every message it
//! was opened at, and `serve` runs for weeks.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use matrix_sdk::deserialized_responses::{
    EncryptionInfo, ShieldState, ShieldStateCode, TimelineEvent, UnsignedDecryptionResult,
    UnsignedEventLocation,
};
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk::room::reply::{EnforceThread, Reply};
use matrix_sdk::room::{IncludeRelations, MessagesOptions, RelationsOptions};
use matrix_sdk::ruma::api::Direction;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::reaction::{ReactionEventContent, SyncReactionEvent};
use matrix_sdk::ruma::events::relation::{Annotation, RelationType};
use matrix_sdk::ruma::events::room::message::{AddMentions, MessageType};
use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId, UserId};
use matrix_sdk::{Client, Room};

use super::super::collect::{self, InRoom, Said, Vouched};
use super::super::direct::{Door, PATIENCE};
use super::super::media::{self, Refused};
use super::super::safety::IgnoredSet;
use super::messages::strict_doubt;
use super::number;
use super::reading::{PAGE_TIMEOUT, READ_BUDGET, READ_PAGES};
use super::sending::{SEND_TIMEOUT, answer, content_of, may_go, send_content};
use crate::agent::proto::{self, MediaHint, Msg, Page, Trust};
use crate::agent::retry::RetryKey;
use crate::model::{Message, Shield};
use crate::rt;
use crate::time::Instant;

/// How long the server may take to tell a message and its edits.
const LOOK_TIMEOUT: Duration = Duration::from_secs(30);
/// Events asked for at a time: edits, reactions, older messages.
const PAGE: u32 = 100;
/// How often the edits of a message, or the reactions to it, are asked for at most: what
/// others sent is passed over, and there can be much of it.
const RELATED_PAGES: usize = 20;
/// After so many pages a server that fails or is slow is not waited for any more.
const RELATED_ENOUGH: usize = 5;
/// The most edits of one sender to one message that are looked at.
const RELATED_MOST: usize = 500;
/// The events asked for around the message that a page stands before.
const AROUND: u32 = 20;

const NO_SUCH: &str = proto::NO_SUCH_MESSAGE;
const NO_FILE: &str = "there is no file in this message";
const NO_LAST_EDIT: &str = "so many events claim to change this message that its sender's last \
                            edit was not found, if there is one: what the message holds now is \
                            not certain. Ask for it to be sent again as a new message";
const TOO_LARGE: &str = "the file is larger than 25 MiB";
const IN_THE_CLEAR: &str = "the file is not encrypted, so nothing says that it is the one that \
                            was sent";

// ----- what is found ---------------------------------------------------------------------

/// The file of a message that was judged: where it is and how it is decrypted. It is
/// taken from the event that the judgement was about, and handed back for the download
/// as it is, so that nothing is looked up a second time in between.
pub struct HeldFile(Box<EncryptedFile>);

/// Hand-written: the address and the key of a file stay out of logs.
impl std::fmt::Debug for HeldFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldFile")
    }
}

#[cfg(test)]
impl HeldFile {
    /// A file on `example.org` that goes by `id`, for the tests of what does not fetch.
    pub fn for_test(id: &str) -> Self {
        let file = serde_json::from_value(serde_json::json!({
            "url": format!("mxc://example.org/{id}"),
            "v": "v2",
            "key": {
                "alg": "A256CTR", "ext": true, "key_ops": ["encrypt", "decrypt"], "kty": "oct",
                "k": "aWF6-32KGYaC3A_FEUCk1Bt0JA37zP0wrStgmdCaW-0",
            },
            "iv": "w+sE15fzSc0AAAAAAAAAAA",
            "hashes": { "sha256": "fdSLu/YkRx3Wyh3KQabP3rd6+SFiKg5lsJZQHtkSAYA" },
        }))
        .expect("an encrypted file");
        Self(Box::new(file))
    }

    /// The id it goes by.
    pub fn id(&self) -> String {
        self.0
            .url
            .parts()
            .map(|(_, id)| id.to_owned())
            .unwrap_or_default()
    }
}

/// A message that was asked for because of its file.
pub struct Found {
    pub message: Msg,
    /// What the sender calls the file: a name without a path, and data only.
    pub name: Option<String>,
    /// The file, or why there is none to be had (a sentence for the caller).
    pub file: Result<HeldFile, &'static str>,
}

/// Hand-written: the name is the sender's.
impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found")
            .field("message", &self.message)
            .field("name", &self.name.is_some())
            .field("file", &self.file.is_ok())
            .finish()
    }
}

// ----- judging ---------------------------------------------------------------------------

/// What a message with a file says about it.
pub(super) struct Attached<'a> {
    kind: &'static str,
    source: &'a MediaSource,
    name: &'a str,
    bytes: Option<u64>,
    mime: Option<&'a str>,
}

impl Attached<'_> {
    pub(super) fn hint(&self) -> MediaHint {
        MediaHint {
            kind: self.kind.to_owned(),
            bytes: self.bytes,
            mime: self.mime.and_then(proto::clean_mime),
        }
    }
}

/// The picture or file in `content`, if it is a message with one.
pub(super) fn attached(content: &MessageType) -> Option<Attached<'_>> {
    let kind = super::message_kind(content);
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MessageType")]
    let (source, name, bytes, mime) = match content {
        MessageType::Image(c) => {
            let info = c.info.as_deref();
            (
                &c.source,
                c.filename(),
                info.and_then(|info| info.size),
                info.and_then(|info| info.mimetype.as_deref()),
            )
        }
        MessageType::File(c) => {
            let info = c.info.as_deref();
            (
                &c.source,
                c.filename(),
                info.and_then(|info| info.size),
                info.and_then(|info| info.mimetype.as_deref()),
            )
        }
        MessageType::Video(c) => {
            let info = c.info.as_deref();
            (
                &c.source,
                c.filename(),
                info.and_then(|info| info.size),
                info.and_then(|info| info.mimetype.as_deref()),
            )
        }
        MessageType::Audio(c) => {
            let info = c.info.as_deref();
            (
                &c.source,
                c.filename(),
                info.and_then(|info| info.size),
                info.and_then(|info| info.mimetype.as_deref()),
            )
        }
        _ => return None,
    };
    Some(Attached {
        kind,
        source,
        name,
        bytes: bytes.map(u64::from),
        mime,
    })
}

/// The strict judgement of an event that came as `info` says (`None`: in the clear).
fn doubt_of(kind: &str, info: Option<&EncryptionInfo>) -> Option<&'static str> {
    strict_doubt(
        kind,
        info.map(|info| &info.verification_state),
        info.is_some_and(|info| info.forwarder.is_some()),
    )
}

/// What the app would show about an event that came as `info` says: the same rules as
/// `convert::shield`, which has the SDK's timeline item to go by.
fn shield_of(kind: &str, info: Option<&EncryptionInfo>, encrypted: bool) -> Option<Shield> {
    if !encrypted || matches!(kind, "undecryptable" | "redacted") {
        return None;
    }
    let Some(info) = info else {
        return Some(Shield::NotEncrypted);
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
        // Never produced in lenient mode.
        ShieldStateCode::UnverifiedIdentity => None,
    }
}

/// What stands beside the text of a message as it is handed out: what it answers, what
/// it says about its file, and the reactions to it. `content`: what the message is.
pub(super) fn beside(
    message: &Message,
    content: Option<&MessageType>,
) -> (Option<String>, Option<MediaHint>, Vec<proto::Reaction>) {
    let reactions = message
        .reactions
        .iter()
        .filter(|reaction| !reaction.failed)
        .map(|reaction| (reaction.key.as_str(), reaction.count));
    (
        message.reply_event.as_deref().and_then(proto::clean_id),
        content.and_then(attached).map(|file| file.hint()),
        proto::reactions(reactions),
    )
}

/// A judged message as it is handed out; `None` for one whose ids cannot be handed out
/// as they are. `encrypted`: whether the room is.
///
/// A message that was edited counts as its sender's only if both events do.
fn told(vouched: &Vouched, encrypted: bool) -> Option<Msg> {
    let message = &vouched.message;
    let (kind, content) = match &vouched.said {
        Said::Message(content) => (super::message_kind(content), Some(&**content)),
        Said::Sticker => ("sticker", None),
        Said::Poll => ("poll", None),
        Said::Redacted => ("redacted", None),
        Said::Undecryptable => ("undecryptable", None),
        Said::Unknown => ("other", None),
    };
    let original = vouched.original.as_deref();
    let edit = vouched.edit.as_ref().map(Option::as_deref);
    let untrusted = doubt_of(kind, original).or_else(|| edit.and_then(|info| doubt_of(kind, info)));
    let warning = shield_of(kind, original, encrypted)
        .or_else(|| edit.and_then(|info| shield_of(kind, info, encrypted)));
    let words = proto::Words::of(kind, &message.body, &message.sender);
    let (reply_to, media, reactions) = beside(message, content);
    Some(Msg {
        event_id: proto::clean_id(&message.id)?,
        sender: proto::clean_id(message.sender_id.as_deref()?)?,
        sender_name: words.sender_name,
        timestamp_ms: message.sent_at.unwrap_or_default(),
        kind: kind.to_owned(),
        body: words.body,
        edited: message.edited,
        own: message.own,
        truncated: words.truncated,
        hidden_characters: words.hidden,
        warning: warning.map(|shield| super::warning(shield).to_owned()),
        verified: untrusted.is_none(),
        untrusted: untrusted.map(str::to_owned),
        reply_to,
        media,
        reactions,
    })
}

/// One message as it stands now.
struct Sighted {
    message: Msg,
    said: Said,
    /// An edit by its sender is among what was looked at, readable or not. The newest are
    /// looked at first, so the message says what the last one says.
    edit_seen: bool,
}

/// The message `id` among `events`: itself, and the edits of it, oldest first, as the
/// server told them.
///
/// An edit by the same sender that cannot be read says that the message holds
/// something else now, and not what: then nobody's word is taken for what it says.
async fn sighted(
    events: Vec<TimelineEvent>,
    id: &EventId,
    room: Option<&mut InRoom<'_>>,
    own: &UserId,
    rules: &matrix_sdk::ruma::room_version_rules::RoomVersionRules,
    ignored: &IgnoredSet,
    encrypted: bool,
) -> Option<Sighted> {
    let sender = events
        .iter()
        .find(|event| event.event_id() == Some(id))?
        .sender()?;
    let unread = events.iter().any(|event| {
        if event.event_id() == Some(id) {
            bundles_unread_edit(event, &sender)
        } else {
            event.kind.is_utd() && event.sender().as_ref() == Some(&sender)
        }
    });
    let vouched = collect::vouched(events, rules, room, own, ignored)
        .await
        .into_iter()
        .find(|vouched| vouched.message.id == id.as_str())?;
    let mut message = told(&vouched, encrypted)?;
    if unread {
        holds_something_else(&mut message);
    }
    Some(Sighted {
        message,
        said: vouched.said,
        edit_seen: unread || vouched.edit.is_some(),
    })
}

/// An edit of `message` by its sender cannot be read: nobody's word is taken for what it
/// says. (One that was deleted says nothing.)
fn holds_something_else(message: &mut Msg) {
    if message.kind != "redacted" {
        message.verified = false;
        message.untrusted = Some("undecryptable".to_owned());
    }
}

/// Whether the server sent an edit by `sender` along with `event` that cannot be read.
fn bundles_unread_edit(event: &TimelineEvent, sender: &UserId) -> bool {
    let edit = event
        .kind
        .unsigned_encryption_map()
        .and_then(|along| along.get(&UnsignedEventLocation::RelationsReplace));
    if !matches!(edit, Some(UnsignedDecryptionResult::UnableToDecrypt(_))) {
        return false;
    }
    let unsigned = event.raw().get_field::<serde_json::Value>("unsigned");
    unsigned.ok().flatten().is_none_or(|unsigned| {
        unsigned
            .pointer("/m.relations/m.replace/sender")
            .is_none_or(|by| by.as_str() == Some(sender.as_str()))
    })
}

/// What a message that was asked for because of its file comes to.
fn found(sighted: Sighted) -> Found {
    let attached = match &sighted.said {
        Said::Message(content) => attached(content),
        Said::Sticker | Said::Poll | Said::Redacted | Said::Undecryptable | Said::Unknown => None,
    };
    let (name, file) = match attached {
        None => (None, Err(NO_FILE)),
        Some(file) => (
            proto::clean_file_name(file.name),
            match file.source {
                _ if file
                    .bytes
                    .is_some_and(|bytes| bytes > proto::MAX_FILE as u64) =>
                {
                    Err(TOO_LARGE)
                }
                MediaSource::Encrypted(file) => Ok(HeldFile(file.clone())),
                // Its address stands in the message, and what lies there is whatever
                // the server says.
                MediaSource::Plain(_) => Err(IN_THE_CLEAR),
            },
        ),
    };
    Found {
        message: sighted.message,
        name,
        file,
    }
}

/// Whether an agent that signs with `signature` may change this message: only what it
/// said itself. All agents write from one account, so "the account's own" is not
/// enough, and the homeserver could name the account as the sender of anything.
fn may_edit(sighted: &Sighted, signature: &str) -> Result<()> {
    let message = &sighted.message;
    if !message.own {
        bail!("the message is not one that was sent from here");
    }
    match message.kind.as_str() {
        "redacted" => bail!("the message was deleted"),
        "undecryptable" => bail!("the message cannot be read here"),
        _ => {}
    }
    if message.doubt(Trust::AllowUnverified).is_some()
        || message.untrusted.as_deref() == Some("undecryptable")
    {
        bail!("it is not certain that the message was sent from here");
    }
    let Said::Message(content) = &sighted.said else {
        bail!("only a text message can be edited");
    };
    let MessageType::Text(text) = &**content else {
        bail!("only a text message can be edited");
    };
    if !text.body.starts_with(signature) {
        bail!("the message is not signed with this agent's name");
    }
    Ok(())
}

// ----- asking the server -----------------------------------------------------------------

/// The id of an event as the caller gave it.
fn parsed(id: &str) -> Result<OwnedEventId> {
    EventId::parse(id).map_err(|_| anyhow!(NO_SUCH))
}

/// Whether the server knows no such thing (or says that it is none of our business).
fn unknown(err: &matrix_sdk::Error) -> bool {
    matches!(
        err.client_api_error_kind(),
        Some(ErrorKind::NotFound | ErrorKind::Forbidden)
    )
}

/// The event `id` of `room`, from the server.
async fn event_of(room: &Room, id: &EventId) -> Result<TimelineEvent> {
    let event = match rt::timeout(LOOK_TIMEOUT, room.event(id, None)).await {
        Ok(Ok(event)) => event,
        Ok(Err(err)) if unknown(&err) => bail!(NO_SUCH),
        Ok(Err(err)) => return Err(err).context("could not load the message"),
        Err(_) => bail!("loading the message timed out"),
    };
    // Asked for by its room and its id; what comes must be that, whatever the server
    // sends. (An event names its room when it is told on its own.)
    let elsewhere = event
        .raw()
        .get_field::<OwnedRoomId>("room_id")
        .ok()
        .flatten()
        .is_some_and(|told| told != room.room_id());
    if elsewhere || event.event_id() != Some(id) {
        bail!(NO_SUCH);
    }
    Ok(event)
}

/// What one sender sent that relates to a message.
struct Related {
    /// Newest first.
    events: Vec<TimelineEvent>,
    /// There was no end of what others sent: something of the sender's can stand behind it.
    more: bool,
}

/// What `sender` sent that relates to `id` in the way `kind`. What others sent is passed
/// over, page by page, and if there is no end of that, the answer says so. `None` when
/// `sender` alone sent more than is looked at; `Err` when it cannot be loaded: what is
/// missing could be what counts.
async fn related(
    room: &Room,
    id: &EventId,
    kind: RelationType,
    sender: &UserId,
) -> Result<Option<Related>> {
    let give_up = Instant::now() + LOOK_TIMEOUT;
    let mut all = Vec::new();
    let mut more = true;
    let mut from: Option<String> = None;
    for asked in 0..RELATED_PAGES {
        let options = RelationsOptions {
            from: from.clone(),
            dir: Direction::Backward,
            limit: Some(PAGE.into()),
            include_relations: IncludeRelations::RelationsOfType(kind.clone()),
            recurse: false,
        };
        let page = match rt::timeout_at(give_up, room.relations(id.to_owned(), options)).await {
            Ok(Ok(page)) => page,
            Ok(Err(_)) | Err(_) if asked >= RELATED_ENOUGH => break,
            Ok(Err(err)) => {
                return Err(err).context("could not load what belongs to the message");
            }
            Err(_) => bail!("loading what belongs to the message timed out"),
        };
        // Some servers name a place to go on from until nothing comes from there.
        if page.chunk.is_empty() {
            more = false;
            break;
        }
        let of_sender = |event: &TimelineEvent| event.sender().as_deref() == Some(sender);
        all.extend(page.chunk.into_iter().filter(of_sender));
        match page.next_batch_token {
            Some(_) if all.len() >= RELATED_MOST => return Ok(None),
            Some(next) if from.as_ref() != Some(&next) => from = Some(next),
            Some(_) => bail!("the server did not say all that belongs to the message"),
            None => {
                more = false;
                break;
            }
        }
    }
    Ok(Some(Related { events: all, more }))
}

/// Whether `room` is encrypted, asked of the server if the sync has not said it. One
/// that is not known not to be counts as encrypted.
async fn encrypted(room: &Room) -> bool {
    use matrix_sdk::EncryptionState;
    #[expect(
        clippy::disallowed_methods,
        reason = "an agent runs in the terminal, where the write fence stays down"
    )]
    let asking = room.latest_encryption_state();
    let state = rt::timeout(LOOK_TIMEOUT, asking).await;
    !matches!(state, Ok(Ok(EncryptionState::NotEncrypted)))
}

/// The message `id` of `room` as it stands now, edits and all; and whether that is certain.
/// It is not if there was no end of edits by others and none by the sender was seen.
async fn look_up(
    mut in_room: InRoom<'_>,
    id: &EventId,
    ignored: &IgnoredSet,
) -> Result<(Sighted, bool)> {
    let room = in_room.room();
    let event = event_of(room, id).await?;
    let sender = event.sender().ok_or_else(|| anyhow!(NO_SUCH))?;
    let mut events = vec![event];
    let edits = related(room, id, RelationType::Replacement, &sender)
        .await?
        .ok_or_else(|| anyhow!("too much belongs to the message"))?;
    events.extend(edits.events.into_iter().rev());
    let rules = room.clone_info().room_version_rules_or_default();
    let sighted = sighted(
        events,
        id,
        Some(&mut in_room),
        room.own_user_id(),
        &rules,
        ignored,
        encrypted(room).await,
    )
    .await
    .ok_or_else(|| anyhow!(NO_SUCH))?;
    let certain = !edits.more || sighted.edit_seen;
    Ok((sighted, certain))
}

/// The message `id` as it stands now and the file in it, with nothing of the file fetched.
/// Refused if it is not certain what the message holds now: that somebody else can keep it
/// from being had does less harm than an older file in the place of the one that is meant.
pub(super) async fn find(room: &Room, id: &str, ignored: &IgnoredSet) -> Result<Found> {
    let id = parsed(id)?;
    let in_room = InRoom::new(room).saying_why(Instant::now() + READ_BUDGET);
    let (sighted, certain) = look_up(in_room, &id, ignored).await?;
    // (Of a deleted one nothing is left that could have been edited.)
    if !certain && sighted.message.kind != "redacted" {
        bail!(NO_LAST_EDIT);
    }
    Ok(found(sighted))
}

/// The id `id`, once the server has told that there is such an event in `room`: nothing
/// outside it can be answered.
pub(super) async fn in_room(room: &Room, id: &str) -> Result<OwnedEventId> {
    let id = parsed(id)?;
    event_of(room, &id).await?;
    Ok(id)
}

/// The bytes of a file that was [found](find).
pub(super) async fn fetch(client: &Client, file: &HeldFile) -> Result<Vec<u8>> {
    match media::fetch_encrypted(client, &file.0, proto::MAX_FILE as u64).await {
        Ok(bytes) => Ok(bytes),
        Err(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. }) => bail!(TOO_LARGE),
        Err(Refused::Busy | Refused::Failed) => bail!("could not fetch the file"),
    }
}

/// Sends `text` as an answer to the message `id`. It goes to the room's main timeline,
/// also when that message stands in a thread: nobody asked for the thread, and there
/// fewer people would see it.
pub(super) async fn reply(
    door: &Door,
    room: &Room,
    id: &str,
    text: &str,
    key: Option<&RetryKey>,
) -> Result<String> {
    let id = in_room(room, id).await?;
    let content = content_of(text)?;
    let reply = Reply {
        event_id: id,
        enforce_thread: EnforceThread::Unthreaded,
        add_mentions: AddMentions::Yes,
    };
    let content = rt::timeout(LOOK_TIMEOUT, room.make_reply_event(content.into(), reply))
        .await
        .map_err(|_| anyhow!("loading the message timed out"))?
        .context("could not answer this message")?;
    send_content(door, room, content, key).await
}

/// Changes the message `id` to say `text`, if an agent that signs with `signature` may
/// (see [`may_edit`]).
pub(super) async fn edit(
    door: &Door,
    room: &Room,
    id: &str,
    signature: &str,
    text: &str,
    key: Option<&RetryKey>,
    ignored: &IgnoredSet,
) -> Result<String> {
    let id = parsed(id)?;
    // (Whether an older edit was found makes no difference: the new one takes its place, and
    // whose message it is stands in the message itself.)
    let (sighted, _) = look_up(InRoom::new(room), &id, ignored).await?;
    may_edit(&sighted, signature)?;
    let content = EditedContent::RoomMessage(content_of(text)?.into());
    let content = rt::timeout(LOOK_TIMEOUT, room.make_edit_event(&id, content))
        .await
        .map_err(|_| anyhow!("loading the message timed out"))?
        .context("could not edit this message")?;
    let send = room
        .send(content)
        .with_transaction_id(number::of(room.room_id(), key));
    may_go(door.before_direct(room, PATIENCE).await)?;
    let sent = answer(
        door.send(SEND_TIMEOUT, send.into_future()).await,
        "the message may or may not have been edited",
    )?
    .context("could not send the edit")?;
    Ok(sent.response.event_id.to_string())
}

/// Whether `event` is the reaction `key` of `own`.
fn is_reaction(event: &TimelineEvent, own: &UserId, key: &str) -> bool {
    matches!(
        event.raw().deserialize(),
        Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Reaction(
            SyncReactionEvent::Original(reaction),
        ))) if reaction.sender == own && reaction.content.relates_to.key == key
    )
}

/// Adds the reaction `key` to the message `id`. `Ok(true)`: it was there before, from
/// whichever program of this account, and stays. Nothing here ever takes one away.
/// (The SDK sends a reaction in the clear in an encrypted room, too: there is no key that somebody
/// could miss.)
pub(super) async fn react(
    door: &Door,
    room: &Room,
    id: &str,
    key: &str,
    ignored: &IgnoredSet,
) -> Result<bool> {
    let id = parsed(id)?;
    let rules = room.clone_info().room_version_rules_or_default();
    let event = event_of(room, &id).await?;
    let sighted = sighted(
        vec![event],
        &id,
        Some(&mut InRoom::new(room)),
        room.own_user_id(),
        &rules,
        ignored,
        encrypted(room).await,
    )
    .await
    .ok_or_else(|| anyhow!(NO_SUCH))?;
    match sighted.message.kind.as_str() {
        "redacted" => bail!("the message was deleted"),
        "undecryptable" => bail!("the message cannot be read here"),
        _ => {}
    }
    // (If it is there and was not among these, the server says so when it is sent.)
    let reactions = related(room, &id, RelationType::Annotation, room.own_user_id()).await?;
    if reactions
        .iter()
        .flat_map(|reactions| &reactions.events)
        .any(|event| is_reaction(event, room.own_user_id(), key))
    {
        return Ok(true);
    }
    let content = ReactionEventContent::new(Annotation::new(id, key.to_owned()));
    let send = room.send(content).into_future();
    may_go(door.check_live(room))?;
    let unsure = "the reaction may or may not have been sent";
    match answer(door.send(SEND_TIMEOUT, send).await, unsure)? {
        Ok(_) => Ok(false),
        // Another program of the account was faster.
        Err(err)
            if matches!(
                err.client_api_error_kind(),
                Some(ErrorKind::DuplicateAnnotation)
            ) =>
        {
            Ok(true)
        }
        Err(err) => Err(err).context("could not react"),
    }
}

/// The messages among `events`, oldest first, as far as these tell what each says now. One
/// that came with an edit that cannot be read is nobody's word.
async fn messages_in(
    events: Vec<TimelineEvent>,
    room: Option<&mut InRoom<'_>>,
    own: &UserId,
    rules: &matrix_sdk::ruma::room_version_rules::RoomVersionRules,
    ignored: &IgnoredSet,
    encrypted: bool,
) -> Vec<Msg> {
    let unread: HashSet<OwnedEventId> = events
        .iter()
        .filter(|event| {
            let sender = event.sender();
            sender.is_some_and(|sender| bundles_unread_edit(event, &sender))
        })
        .filter_map(|event| event.event_id().map(ToOwned::to_owned))
        .collect();
    let vouched = collect::vouched(events, rules, room, own, ignored).await;
    let mut messages: Vec<Msg> = vouched
        .iter()
        .filter_map(|vouched| told(vouched, encrypted))
        .collect();
    for message in &mut messages {
        if unread.iter().any(|id| id.as_str() == message.event_id) {
            holds_something_else(message);
        }
    }
    messages
}

/// The newest `limit` messages of `room` that stand before the event `before`, oldest
/// first. The timelines of the room are not touched: what is loaded here is let go of.
///
/// Much of what a room holds is no message (reactions, edits, who joined). If there is
/// nothing else as far as one call looks, the page says from where to go on; that nothing
/// stands before it is only said when the server has nothing more to tell.
///
/// The messages say what they said by then: an edit that stands behind `before` is not
/// among what is loaded here.
pub(super) async fn page(
    room: &Room,
    before: &str,
    limit: usize,
    ignored: &IgnoredSet,
) -> Result<Page> {
    let before = parsed(before)?;
    let give_up = Instant::now() + READ_BUDGET;
    let around = room.event_with_context(&before, false, AROUND.into(), None);
    let around = match rt::timeout(PAGE_TIMEOUT, around).await {
        Ok(Ok(around)) => around,
        Ok(Err(err)) if unknown(&err) => bail!(NO_SUCH),
        Ok(Err(err)) => return Err(err).context("could not load older messages"),
        Err(_) => bail!("loading older messages timed out"),
    };
    if around.event.as_ref().and_then(TimelineEvent::event_id) != Some(&*before) {
        bail!(NO_SUCH);
    }
    let rules = room.clone_info().room_version_rules_or_default();
    let encrypted = encrypted(room).await;
    let mut in_room = InRoom::new(room).saying_why(give_up);
    // Newest first, as the server tells them.
    let mut events = around.events_before;
    let mut from = around.prev_batch_token;
    // Whether nothing stands before these.
    let mut start = from.is_none() && events.is_empty();
    let mut pages = 0;
    loop {
        let mut raw = events.clone();
        raw.reverse();
        let own = room.own_user_id();
        let mut messages =
            messages_in(raw, Some(&mut in_room), own, &rules, ignored, encrypted).await;
        messages.retain(|message| message.event_id != before.as_str());
        let Some(token) = from
            .take()
            .filter(|_| messages.len() < limit && pages < READ_PAGES)
        else {
            let cut = messages.len().saturating_sub(limit);
            messages.drain(..cut);
            let start = start && cut == 0;
            let next = events
                .iter()
                .rev()
                .filter_map(TimelineEvent::event_id)
                .find(|id| *id != &*before)
                .filter(|_| messages.is_empty() && !start)
                .and_then(|id| proto::clean_id(id.as_str()));
            if messages.is_empty() && !start && next.is_none() {
                bail!("could not load older messages");
            }
            return Ok(Page {
                messages,
                start,
                next,
            });
        };
        pages += 1;
        let mut options = MessagesOptions::backward().from(token.as_str());
        options.limit = PAGE.into();
        let until = give_up.min(Instant::now() + PAGE_TIMEOUT);
        match rt::timeout_at(until, room.messages(options)).await {
            Ok(Ok(page)) => {
                // The start of the room has no place to go on from; the same place
                // again would bring the same events.
                start = match &page.end {
                    None => true,
                    Some(next) => *next == token && page.chunk.is_empty(),
                };
                from = page.end.filter(|next| *next != token);
                events.extend(page.chunk);
            }
            // What is there by then is the answer, if only from where to go on; unless
            // there is nothing.
            Ok(Err(err)) if messages.is_empty() && pages == 1 => {
                return Err(err).context("could not load older messages");
            }
            Err(_) if messages.is_empty() && pages == 1 => {
                bail!("loading older messages timed out")
            }
            Ok(Err(_)) | Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests;
