//! Inviting someone to a room, and what they are given of the room's past.
//!
//! In an encrypted room whose history is open to new members, the SDK's own
//! `Room::invite_user_by_id` sends the invited person the keys to the past messages
//! (MSC4268), without a word: it fetches all of the room's keys from the backup, uploads
//! them as an encrypted file, tells the person's verified devices where it is, and only
//! then invites. If any of it fails, there is no invitation. So whether to share is asked
//! first ([`past_messages`]), the user decides, and an invitation without the past goes out
//! by a request of our own ([`invite_alone`]).
//!
//! The keys go to the devices that the person's identity vouches for. So before they do,
//! that identity is looked at as the server has it now ([`standing`]): if it is not the one
//! known here, or that cannot be told, nothing is sent until the user has said so
//! ([`Doubt`]). The SDK asks for the person's keys once more right before it sends: what
//! that brings is watched, and another identity stops it before anything goes out
//! ([`watched`]). It is looked at once more afterwards ([`PastShared::Changed`]).
//!
//! The SDK's switch for this (`with_enable_share_history_on_invite`) stays on: it is the
//! same one that has us take the keys others send along with their invitations.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use futures::Stream;
use futures::task::AtomicWaker;
use matrix_sdk::encryption::identities::{IdentityUpdates, UserIdentity};
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::client::membership::invite_user::v3::{
    InvitationRecipient, InviteUserId, Request as InviteRequest,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::{Client, HttpError, Room, RoomState};
use matrix_sdk_base::crypto::{CryptoStoreError, OlmError, SessionRecipientCollectionError};

use super::answer::caught;
use super::direct::Door;
use super::invited;
use super::manage::{explain, failed, room};
use super::on_server::{self, NoState};
use super::own_lists::{DirectChats, NotChanged};
use crate::rt;

/// How long it may take to find out what a room shows of its past. Everything is in the
/// store, except in a room whose encryption is not known yet: there the server is asked.
/// The server gets as long to say what a person's identity is.
pub const LOOK: Duration = Duration::from_secs(10);

/// Said with an invitation that the server refused after the past was shared. (They cannot
/// get the messages themselves without being in the room.)
const KEYS_OUT: &str = "Their devices may already have the keys to past messages.";

/// The same, where the person's identity changed right before the keys were sent.
const KEYS_OUT_CHANGED: &str = "Their devices may already have the keys to past messages, and \
                                their identity changed while these were sent: ask them whether \
                                they reset it.";

/// The same, where it is not known which of the two failed: the invitation may go through
/// without the past, but that does not take back what is out.
const KEYS_OUT_AGAIN: &str = "Their devices may already have the keys to past messages, which \
                              cannot be taken back. Try again, with sharing or without.";

/// What the user did to have someone invited, for the words about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    /// They invited them.
    Invite,
    /// They accepted their request to join: the same thing for the server.
    Accept,
}

impl Asked {
    /// Names it in "could not ..."; whom it was about is for the user alone, not for a log.
    pub(super) fn what(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Accept => "accept that join request",
        }
    }

    /// It is still to be decided.
    fn not_yet(self, user: &UserId) -> String {
        match self {
            Self::Invite => "Not invited yet.".to_owned(),
            Self::Accept => format!("{} is not let in yet.", named(user)),
        }
    }

    /// It failed: the start of a sentence.
    fn not(self, user: &UserId) -> String {
        match self {
            Self::Invite => "Not invited".to_owned(),
            Self::Accept => format!("{} was not let in", named(user)),
        }
    }

    /// The server did not say whether it was done: the start of a sentence. `past`: and with
    /// it the sharing of past messages.
    fn maybe(self, user: &UserId, past: bool) -> String {
        let done = match self {
            Self::Invite => "the invitation went out".to_owned(),
            Self::Accept => format!("{} was let in", named(user)),
        };
        let past = if past { " with the past messages" } else { "" };
        format!("It is not known whether {done}{past}")
    }
}

/// A person in a text for the user.
fn named(user: &UserId) -> String {
    crate::text::sanitize_line(user.as_str())
}

/// What someone invited to a room can read of what was written before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastMessages {
    /// Encrypted, with a history open to new members: they can read it if they are sent
    /// the keys, which is the user's choice.
    Shareable,
    /// Not encrypted, with a history open to new members: they read it anyway.
    Open,
    /// The room shows them what comes after their invitation.
    FromInvite,
    /// The room shows them what comes after they join.
    FromJoin,
    /// The keys would be the user's to share, but the account has no cross-signing, without
    /// which nobody could tell that they come from the user.
    NoCrossSigning,
    /// The same, but this device is not verified: the SDK shares from verified devices
    /// only, and fails the whole invitation on any other.
    Unverified,
    /// It could not be found out.
    Unknown,
}

/// What became of the past messages with an invitation that went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastShared {
    /// The person's devices were sent the keys.
    Given,
    /// They were to be, but the person has no verified device, and others get none.
    NoVerifiedDevice,
    /// They were sent, but it could not be seen whether the person has such a device.
    Unsure,
    /// They were sent, and the person's identity changed after it was looked at.
    Changed,
    /// Nothing was sent: not wanted, or not possible in this room.
    No,
}

/// Which identity someone has, by its public key: enough to tell it from another one.
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityKey(String);

/// Hand-written: a key says whose it is.
impl std::fmt::Debug for IdentityKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdentityKey")
    }
}

#[cfg(test)]
impl IdentityKey {
    pub fn for_test(key: &str) -> Self {
        Self(key.to_owned())
    }
}

/// Why someone is not sent the keys to past messages before the user has said so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doubt {
    /// They have another identity (this one) than the one known here, and it was neither
    /// accepted nor verified since: what the app marks as changed.
    Changed(IdentityKey),
    /// The user had verified them, and that no longer holds, as either of the two has another
    /// identity now. The SDK sends them no keys, whatever the user says.
    NoLongerVerified,
    /// The server did not say in time which identity they have now, or the store here does
    /// not say whether it is another one than before.
    Unchecked,
}

impl Doubt {
    /// In words for the user, the most important ones first: a small screen may have room
    /// for no more.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Changed(_) => {
                "Identity changed: ask them. Most people reset it themselves. Make sure before you \
                 share past messages."
            }
            // Either will do for it, and which one it was is not known here.
            Self::NoLongerVerified => {
                "No longer verified. Their identity or yours changed: verify them again, or \
                 withdraw the verification in their User info, to share past messages."
            }
            Self::Unchecked => {
                "Identity not checked. Past messages are not shared unless you turn sharing on."
            }
        }
    }

    /// The least of [`Self::reason`] that says what it is about: its first sentence.
    pub fn headline(&self) -> &'static str {
        let reason = self.reason();
        let end = reason.find('.').map_or(reason.len(), |at| at + 1);
        reason.get(..end).unwrap_or(reason)
    }
}

/// Why someone was not invited.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteFailed {
    /// In words for the user. (All of them are [`Self::told`].)
    pub text: String,
    /// Only the room's member list says what became of it.
    pub look: bool,
    /// It was, or may have been, the sharing of past messages that failed: without them
    /// the invitation may go through.
    pub sharing: bool,
    /// It was stopped, because there is this to say first, and the user was not told yet.
    pub doubt: Option<Doubt>,
    /// The user has to decide something, or something may have gone out all the same: that is
    /// too much for a note that is gone after a moment.
    pub to_be_read: bool,
}

/// Hand-written: the text can hold a server's words.
impl std::fmt::Debug for InviteFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "InviteFailed(sharing: {}", self.sharing)?;
        if let Some(doubt) = &self.doubt {
            write!(f, ", {doubt:?}")?;
        }
        f.write_str(")")
    }
}

impl InviteFailed {
    #[cfg(test)]
    pub fn for_test(text: &str) -> Self {
        Self::itself(text.to_owned())
    }

    /// The invitation itself failed, or never got as far as the past messages.
    pub(super) fn itself(text: String) -> Self {
        Self {
            text,
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }
    }

    /// All that there is to say to the user, whose key for the room's info is `key`.
    pub fn told(&self, key: Option<&str>) -> String {
        let text = &self.text;
        match (self.look, key) {
            (false, _) => text.clone(),
            (true, Some(key)) => {
                format!("{text} Open Room info ({key}) and check the member list.")
            }
            (true, None) => format!("{text} Open Room info and check the member list."),
        }
    }

    /// It was stopped: the user has to hear of `doubt` first, and of what became of the
    /// `invitation`.
    fn doubtful(doubt: Doubt, invitation: Invitation, asked: Asked, user: &UserId) -> Self {
        let text = match invitation {
            Invitation::None => format!("{} {}", doubt.reason(), asked.not_yet(user)),
            Invitation::Earlier => doubt.reason().to_owned(),
            Invitation::Unknown => format!("{} {}.", doubt.headline(), asked.maybe(user, true)),
        };
        Self {
            text,
            look: invitation == Invitation::Unknown,
            sharing: true,
            doubt: Some(doubt),
            to_be_read: true,
        }
    }

    /// The server did not say whether it was done, and `why` it did not. `out`: what there is
    /// to say of the keys to past messages.
    fn unknown(asked: Asked, user: &UserId, why: &str, out: Option<&str>) -> Self {
        let maybe = asked.maybe(user, false);
        let mut text = format!("{maybe} ({why}).");
        if let Some(out) = out {
            text = format!("{text} {out}");
        }
        Self {
            look: true,
            to_be_read: true,
            ..Self::itself(text)
        }
    }
}

/// What is known of an invitation that was stopped, or that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invitation {
    /// It did not go out.
    None,
    /// The person was invited before it, or in the room: it changes nothing for them, and
    /// "not invited" would not be true.
    Earlier,
    /// The server did not say whether it went out.
    Unknown,
}

/// What someone invited to `room` now can read of its past. Not known where the server would have
/// to be asked while the write fence of `door` is up.
pub(super) async fn past_messages(room: &Room, door: &Door) -> PastMessages {
    match rt::timeout(LOOK, look(room, door)).await {
        Ok(past) => past,
        Err(_) => {
            tracing::debug!(why = %crate::logsafe::TIMED_OUT, "could not tell what a room shows of its past");
            PastMessages::Unknown
        }
    }
}

async fn look(room: &Room, door: &Door) -> PastMessages {
    // As the SDK decides it: a room that does not say shows its history, by the
    // specification, and so does one with a setting nobody here knows.
    let visibility = room.history_visibility_or_default();
    if visibility == HistoryVisibility::Joined {
        return PastMessages::FromJoin;
    }
    if visibility == HistoryVisibility::Invited {
        return PastMessages::FromInvite;
    }
    match door.encrypted_now(room, LOOK).await {
        Ok(true) => {}
        Ok(false) => return PastMessages::Open,
        Err(_) => return PastMessages::Unknown,
    }
    let encryption = room.client().encryption();
    match encryption.get_user_identity(room.own_user_id()).await {
        Ok(Some(own)) if own.is_verified() => PastMessages::Shareable,
        Ok(Some(_)) => PastMessages::Unverified,
        Ok(None) => PastMessages::NoCrossSigning,
        Err(err) => unknown(&err),
    }
}

fn unknown(err: &(dyn std::error::Error + 'static)) -> PastMessages {
    tracing::debug!(why = %crate::logsafe::kind(err), "could not tell what a room shows of its past");
    PastMessages::Unknown
}

/// What is known here of someone's identity.
#[derive(Default)]
struct Standing {
    /// Which one they have; none if they were never met, or have none.
    key: Option<IdentityKey>,
    doubt: Option<Doubt>,
}

fn key_of(identity: &UserIdentity) -> IdentityKey {
    let key = identity.master_key().get_first_key();
    IdentityKey(key.map_or_else(String::new, |key| key.to_base64()))
}

/// Someone's identity as the store has it, by the same rules as the mark in their details
/// and the warning above a room.
async fn known(room: &Room, user: &UserId) -> Result<Standing, CryptoStoreError> {
    let client = room.client();
    let Some(identity) = client.encryption().get_user_identity(user).await? else {
        return Ok(Standing::default());
    };
    let key = key_of(&identity);
    let doubt = if identity.has_verification_violation() {
        Some(Doubt::NoLongerVerified)
    } else {
        match super::identity::changed_unaccepted(&client, user).await {
            Some(true) => Some(Doubt::Changed(key.clone())),
            Some(false) => None,
            // Nothing here says that it did not change.
            None => Some(Doubt::Unchecked),
        }
    };
    Ok(Standing {
        key: Some(key),
        doubt,
    })
}

/// [`known`], after the server was asked for the identity `user` has now; it gets `limit`
/// to answer. While the write fence of `door` is up nobody asks, and the identity is not checked.
///
/// Somebody never met is not asked about: there is nothing to compare theirs with, and the
/// SDK gets it before it sends them anything.
///
/// A server that answers at once that it cannot reach the person's own server counts as an
/// answer: the SDK keeps that part to itself. Then the identity known here stands, and the
/// keys go to that one's devices, if to any.
async fn standing(room: &Room, door: &Door, user: &UserId, limit: Duration) -> Standing {
    let unchecked = |err: &CryptoStoreError| {
        tracing::debug!(why = %crate::logsafe::kind(err), "could not read a person's identity");
        Standing {
            key: None,
            doubt: Some(Doubt::Unchecked),
        }
    };
    match known(room, user).await {
        Ok(before) if before.key.is_none() => return before,
        Ok(_) => {}
        Err(err) => return unchecked(&err),
    }
    let asked = door.ask_for_identity(&room.client(), user, limit).await;
    let why = asked.err().map(|unsaid| unsaid.why());
    let mut now = match known(room, user).await {
        Ok(now) => now,
        Err(err) => return unchecked(&err),
    };
    if let Some(why) = why {
        tracing::debug!(%why, "could not ask for a person's identity");
        // A change that is known already is the more important thing to say.
        now.doubt.get_or_insert(Doubt::Unchecked);
    }
    now
}

/// What there is to tell the user before `user_id` is sent the keys to the past of `room`.
pub(super) async fn doubt(room: &Room, door: &Door, user_id: &str) -> Option<Doubt> {
    // What is not a user ID is said when it is invited.
    let user = UserId::parse(user_id).ok()?;
    standing(room, door, &user, LOOK).await.doubt
}

/// Invites `user_id`, with the keys to past messages if `share` and if the room is one
/// where they can be shared.
///
/// `despite`: what the user was told about the person and wants to share all the same. Any
/// other doubt there is now stops the invitation before anything is sent.
///
/// `budget` is for an invitation alone. Sharing has none of ours: the invitation is its
/// last step, so giving up on it half-way could leave someone with the keys and no
/// invitation. The SDK bounds each request of it by itself (an upload by its size); in the
/// browser, which bounds none, the user can close the popup and it goes on.
///
/// The server can take an invitation and its answer be lost. So before it is said that
/// nobody was invited, the server is asked whether they are, unless it refused.
#[allow(clippy::too_many_arguments)]
pub(super) async fn invite(
    client: &Client,
    door: &Door,
    room_id: &str,
    user_id: &str,
    asked: Asked,
    share: bool,
    despite: Option<&Doubt>,
    budget: Duration,
) -> Result<PastShared, InviteFailed> {
    let what = asked.what();
    let limit = LOOK.min(budget);
    let room = room(client, room_id).map_err(InviteFailed::itself)?;
    let user = UserId::parse(user_id)
        .map_err(|_| InviteFailed::itself(format!("Could not {what}: that is not a user ID.")))?;
    // Looked at again, whatever the popup said: where nothing can be shared, the SDK's way
    // would still ask the backup, or fail for want of a verified device.
    if share && past_messages(&room, door).await == PastMessages::Shareable {
        // Opened before the person is looked at, so that no change falls in between.
        let updates = match client.encryption().user_identities_stream().await {
            Ok(updates) => updates,
            Err(err) => return Err(not_shared(asked, &user, &err, Invitation::None, None)),
        };
        // Looked at again too: the popup may have said nothing about them yet. Somebody can be
        // invited a second time, to be given the past.
        let (before, was_in) = futures::join!(
            standing(&room, door, &user, limit),
            is_in(&room, &user, limit)
        );
        if let Some(doubt) = before.doubt
            && despite != Some(&doubt)
        {
            let invitation = match was_in {
                Some(true) => Invitation::Earlier,
                // Nothing was sent, whoever is there.
                Some(false) | None => Invitation::None,
            };
            return Err(InviteFailed::doubtful(doubt, invitation, asked, &user));
        }
        let before = before.key;
        let sharing = room.invite_user_by_id(&user);
        let (result, changed) = match watched(sharing, updates, &user, before.as_ref()).await {
            Watched::Done { result, changed } => (result, changed),
            // It may have been at its last step: the server knows whether it was taken.
            Watched::Stopped(doubt) => {
                let invitation = match was_in {
                    // That would be the earlier invitation.
                    Some(true) => Invitation::Earlier,
                    Some(false) | None => match (was_in, is_in_by_now(&room, &user, limit).await) {
                        (Some(false), Some(true)) => {
                            return Ok(given(&room, &user, before.as_ref(), true).await);
                        }
                        (_, Some(false)) => Invitation::None,
                        (_, None | Some(true)) => Invitation::Unknown,
                    },
                };
                return Err(InviteFailed::doubtful(doubt, invitation, asked, &user));
            }
        };
        let Err(err) = result else {
            return Ok(given(&room, &user, before.as_ref(), changed).await);
        };
        let stopped = stopped_at(&err);
        let mut invitation = match was_in {
            Some(true) => Invitation::Earlier,
            Some(false) | None => Invitation::None,
        };
        if matches!(stopped, Stopped::Invitation | Stopped::Somewhere) && may_be_done(&err) {
            invitation = match (is_in_by_now(&room, &user, limit).await, stopped, was_in) {
                // The invitation is the last step: with it, all of it was done.
                (Some(true), Stopped::Invitation, _) | (Some(true), _, Some(false)) => {
                    return Ok(given(&room, &user, before.as_ref(), changed).await);
                }
                // They may be there by an earlier one.
                (Some(true), _, _) => Invitation::Earlier,
                (Some(false), _, _) => Invitation::None,
                (None, _, _) => Invitation::Unknown,
            };
        }
        let shared = match stopped {
            Stopped::Before => None,
            Stopped::Keys | Stopped::Invitation | Stopped::Somewhere => {
                Some(given(&room, &user, before.as_ref(), changed).await)
            }
        };
        return Err(not_shared(asked, &user, &err, invitation, shared));
    }
    let (text, why) = match rt::timeout(budget, invite_alone(&room, &user)).await {
        Ok(Ok(())) => return Ok(PastShared::No),
        Ok(Err(err)) => {
            let text = failed(what, &err).could_not();
            if !may_be_done(&err) {
                return Err(InviteFailed::itself(text));
            }
            (text, explain(&err))
        }
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not {what}");
            let why = super::requests::TOO_SLOW.to_owned();
            (format!("Could not {what}: {why}"), why)
        }
    };
    // Be it by an earlier invitation: then this one had nothing to add.
    match is_in_by_now(&room, &user, limit).await {
        Some(true) => Ok(PastShared::No),
        Some(false) => Err(InviteFailed::itself(text)),
        None => Err(InviteFailed::unknown(
            asked,
            &user,
            without_stop(&why),
            None,
        )),
    }
}

/// Invites `user` and gives them nothing of the past: what the SDK's
/// `invite_user_by_id_without_sharing_history` does, which it keeps to itself.
pub(super) async fn invite_alone(room: &Room, user: &UserId) -> matrix_sdk::Result<()> {
    let recipient = InvitationRecipient::UserId(InviteUserId::new(user.to_owned()));
    let request = InviteRequest::new(room.room_id().to_owned(), recipient);
    room.client().send(request).await?;
    // A message is encrypted for the members known here. One sent before the sync tells of
    // the invitation would be unreadable for the person invited, for good: so the server is
    // asked for the members again before the next message goes out.
    room.mark_members_missing();
    Ok(())
}

/// How sharing the past and inviting went while the person's identity was [`watched`].
enum Watched {
    /// To its end. `changed`: another identity was told of just as it ended.
    Done {
        result: matrix_sdk::Result<()>,
        changed: bool,
    },
    /// Given up on, because of another identity. When the SDK itself was told of it, as it
    /// asked for the person's keys, nothing went out. But something else can have asked, as a
    /// sync does, and then `sharing` may have been anywhere.
    Stopped(Doubt),
}

/// Runs `sharing`, the SDK's invitation with past messages, for as long as the identity of
/// `user` stays the one they had `before`. The first word of another one ends it on the
/// spot.
///
/// The SDK tells of what it has stored about an identity (`updates`) while it takes in the
/// server's answer. From there to the first message to a device it reads its stores
/// several times and writes to them, and asks the server for keys to devices it has not
/// talked to: at each of these it comes back here, where `updates` is looked at first. On a
/// busy machine an answer can be there by the time it is looked for, and nothing waits:
/// [`News`] sees to it that it comes back here all the same.
///
/// Dropping it there is safe: its locks go with it, what it writes it writes in one go, and
/// what stays is an uploaded file whose key nobody has.
async fn watched(
    sharing: impl Future<Output = matrix_sdk::Result<()>>,
    updates: impl Stream<Item = IdentityUpdates>,
    user: &UserId,
    before: Option<&IdentityKey>,
) -> Watched {
    // On the heap, as it is large.
    let mut sharing = Box::pin(sharing);
    let mut updates = std::pin::pin!(updates);
    let news = Arc::new(News::default());
    let news_waker = Waker::from(news.clone());
    std::future::poll_fn(move |cx| {
        news.task.register(cx.waker());
        let mut noted = Context::from_waker(&news_waker);
        if let Some(doubt) = another_identity(updates.as_mut(), &mut noted, user, before) {
            return Poll::Ready(Watched::Stopped(doubt));
        }
        let step = sharing.as_mut().poll(cx);
        let doubt = another_identity(updates.as_mut(), &mut noted, user, before);
        match (step, doubt) {
            (Poll::Ready(result), doubt) => Poll::Ready(Watched::Done {
                result,
                changed: doubt.is_some(),
            }),
            (Poll::Pending, Some(doubt)) => Poll::Ready(Watched::Stopped(doubt)),
            (Poll::Pending, None) => Poll::Pending,
        }
    })
    .await
}

/// Wakes the task that shares the past when there is news of an identity.
///
/// This runs in the middle of the step that brought the news. If that is a step of the
/// sharing itself, it must not go on to the next one: so its turn ends here. Tokio gives a
/// task a budget for each, and with none left the next lock or answer it asks for hands
/// control back, whether there is something to wait for or not.
#[derive(Default)]
struct News {
    task: AtomicWaker,
}

impl Wake for News {
    fn wake(self: Arc<Self>) {
        // In the browser every answer comes in a turn of its own.
        #[cfg(not(target_family = "wasm"))]
        end_turn();
        self.task.wake();
    }
}

/// Uses up what is left of the running task's budget. Somebody else's task, as a sync's, is
/// only put off by a turn.
#[cfg(not(target_family = "wasm"))]
fn end_turn() {
    /// More than Tokio gives (128); where there is no limit, outside a task, this ends too.
    const ENOUGH: usize = 1024;
    #[expect(
        clippy::disallowed_methods,
        reason = "nothing waits for this, and Tokio alone sees it"
    )]
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..ENOUGH {
        let unit = std::pin::pin!(tokio::task::consume_budget());
        if unit.poll(&mut cx).is_pending() {
            return;
        }
    }
}

/// Whether `updates` tell by now of another identity of `user` than the one they had
/// `before`. One that the user has verified is none to stop at, and neither is the first
/// one of somebody never met.
fn another_identity(
    mut updates: Pin<&mut impl Stream<Item = IdentityUpdates>>,
    cx: &mut Context<'_>,
    user: &UserId,
    before: Option<&IdentityKey>,
) -> Option<Doubt> {
    let before = before?;
    while let Poll::Ready(Some(update)) = updates.as_mut().poll_next(cx) {
        let theirs = update.changed.get(user).or_else(|| update.new.get(user));
        let Some(identity) = theirs.filter(|identity| !identity.is_verified()) else {
            continue;
        };
        let key = key_of(identity);
        if key != *before {
            return Some(if identity.has_verification_violation() {
                Doubt::NoLongerVerified
            } else {
                Doubt::Changed(key)
            });
        }
    }
    None
}

/// Whether the server has `user` as invited to the room, or in it; nothing if it gave no
/// answer to that within `limit`.
async fn is_in(room: &Room, user: &UserId, limit: Duration) -> Option<bool> {
    let why = match on_server::member(room, user, limit).await {
        // Their membership alone: whatever else is wrong with the event, they are there.
        Ok(content) => match content.get_field::<MembershipState>("membership") {
            Ok(Some(membership)) => {
                return Some(matches!(
                    membership,
                    MembershipState::Invite | MembershipState::Join
                ));
            }
            Ok(None) | Err(_) => crate::logsafe::Why::Word("no membership in the answer"),
        },
        // They never had anything to do with the room.
        Err(NoState::NotThere(_)) => return Some(false),
        Err(no) => no.why(),
    };
    tracing::debug!(%why, "could not tell whether someone is invited");
    None
}

/// [`is_in`], after an invitation whose end is not known.
///
/// Whatever the server says, it may take the invitation right after: a message sent before
/// the sync tells of it is to be encrypted for them too.
async fn is_in_by_now(room: &Room, user: &UserId, limit: Duration) -> Option<bool> {
    let is_in = is_in(room, user, limit).await;
    room.mark_members_missing();
    is_in
}

/// What became of the keys sent with an invitation: whether they went to anyone, and
/// whether that person still had the identity they had `before`, when it was looked at.
/// `changed`: they are known to have had another one meanwhile. The SDK gets it anew right
/// before it sends, and leaves it in the store.
///
/// They are out by then, and the invitation too, most often: a panic in here must not say that
/// nobody was invited.
async fn given(
    room: &Room,
    user: &UserId,
    before: Option<&IdentityKey>,
    changed: bool,
) -> PastShared {
    if changed {
        return PastShared::Changed;
    }
    let looking = given_unless_changed(room, user, before);
    caught("invite::given", PastShared::Unsure, looking).await
}

async fn given_unless_changed(
    room: &Room,
    user: &UserId,
    before: Option<&IdentityKey>,
) -> PastShared {
    let given = went_to(&room.client(), user).await;
    if given == PastShared::NoVerifiedDevice {
        return given;
    }
    match known(room, user).await {
        // Somebody whose identity was not known before had none that could change.
        Ok(now) if before.is_some() && now.key.as_ref() != before => PastShared::Changed,
        Ok(_) => given,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not look at an invited person's identity");
            given
        }
    }
}

/// What to say of them after the invitation failed, if they went to anyone.
fn keys_out(shared: PastShared) -> Option<&'static str> {
    match shared {
        PastShared::NoVerifiedDevice => None,
        PastShared::Changed => Some(KEYS_OUT_CHANGED),
        PastShared::Given | PastShared::Unsure | PastShared::No => Some(KEYS_OUT),
    }
}

/// Whether the keys sent with an invitation went to anyone: the SDK gives them only to
/// devices that their owner has verified, and does not say when there was none.
async fn went_to(client: &Client, user: &UserId) -> PastShared {
    match client.encryption().get_user_devices(user).await {
        Ok(devices) => {
            let mut given = PastShared::NoVerifiedDevice;
            for device in devices.devices().filter(|d| d.is_cross_signed_by_owner()) {
                if !device.is_dehydrated() {
                    return PastShared::Given;
                }
                // They went to a stored device that waits for its owner's next login
                // (MSC3814). Whether that login makes something of them is up to its app:
                // ours cannot either (matrix-rust-sdk issue 7262).
                given = PastShared::Unsure;
            }
            given
        }
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not look at an invited person's devices");
            PastShared::Unsure
        }
    }
}

/// Which part of an invitation with past messages failed, as far as its error tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// What comes before the keys are sent.
    Before,
    /// Sending them: some may have arrived. The invitation was not sent.
    Keys,
    /// The invitation, after the keys were sent.
    Invitation,
    /// One of these.
    Somewhere,
}

/// The SDK returns one kind of error for all the steps. The invitation is a single
/// request, so an error that is not a request's is of the sharing; one that never got an
/// answer names its address; and of what a server answers, some is said of one step only.
fn stopped_at(err: &matrix_sdk::Error) -> Stopped {
    let matrix_sdk::Error::Http(http) = err else {
        return Stopped::Before;
    };
    if let HttpError::Reqwest(unanswered) = &**http {
        return match unanswered.url() {
            Some(url) if url.path().ends_with("/invite") => Stopped::Invitation,
            Some(url) if url.path().contains("/sendToDevice/") => Stopped::Keys,
            Some(_) => Stopped::Before,
            None => Stopped::Somewhere,
        };
    }
    match err.client_api_error_kind() {
        // What a server says to an invitation it does not allow. (It can say the first to
        // an upload too; its own words, which are shown, tell.)
        Some(
            ErrorKind::Forbidden
            | ErrorKind::InviteBlocked
            | ErrorKind::BadState
            | ErrorKind::UnsupportedRoomVersion
            | ErrorKind::IncompatibleRoomVersion(_),
        ) => Stopped::Invitation,
        // The file with the keys, and the backup they come from.
        Some(ErrorKind::TooLarge | ErrorKind::WrongRoomKeysVersion(_)) => Stopped::Before,
        Some(_) | None => Stopped::Somewhere,
    }
}

/// Whether the server may have done what it was asked for although it ended with `err`: no
/// answer came, or none that can be read, or one that says that something went wrong there.
fn may_be_done(err: &matrix_sdk::Error) -> bool {
    let matrix_sdk::Error::Http(http) = err else {
        return false;
    };
    match &**http {
        HttpError::Reqwest(_) => true,
        HttpError::Api(_) => match http.as_ruma_api_error() {
            Some(_) => http
                .as_client_api_error()
                .is_some_and(|said| said.status_code.is_server_error()),
            None => true,
        },
        HttpError::IntoHttp(_) | HttpError::RefreshToken(_) | HttpError::Cached(_) => false,
    }
}

/// Why something failed, without the full stop that a server's words may bring along.
fn without_stop(why: &str) -> &str {
    why.trim_end_matches('.')
}

/// What the user is told when an invitation with past messages failed with `err`.
/// `invitation`: what is known of it by now. `shared`: what became of the keys, if they were
/// on their way.
fn not_shared(
    asked: Asked,
    user: &UserId,
    err: &matrix_sdk::Error,
    invitation: Invitation,
    shared: Option<PastShared>,
) -> InviteFailed {
    let what = asked.what();
    tracing::warn!(why = %crate::logsafe::kind(err), "could not {what} with past messages");
    let (why, instead) = if is_lapsed_verification(err) {
        (
            "their identity or yours changed since you verified them".to_owned(),
            "Verify them again or withdraw the verification in their User info",
        )
    } else {
        (explain(err), "Try again")
    };
    let why = without_stop(&why);
    let out = shared.and_then(keys_out);
    if invitation == Invitation::Unknown {
        return InviteFailed::unknown(asked, user, why, out);
    }
    // Without the past it would fail in the same way.
    if stopped_at(err) == Stopped::Invitation {
        let text = format!("Could not {what}: {why}");
        return InviteFailed {
            to_be_read: out.is_some(),
            ..InviteFailed::itself(match out {
                Some(out) => format!("{text}. {out}"),
                None => text,
            })
        };
    }
    let not = asked.not(user);
    let text = match (invitation, shared) {
        // They are invited, or in the room: without sharing there is nothing left to do.
        (Invitation::Earlier, _) => match out {
            // The keys were not on their way yet, or there was no device to send them to.
            None => format!("Past messages could not be shared: {why}. {instead}."),
            Some(KEYS_OUT) => {
                format!("It is not known whether past messages were shared: {why}. {instead}.")
            }
            Some(out) => {
                format!("It is not known whether past messages were shared: {why}. {out}")
            }
        },
        (Invitation::None | Invitation::Unknown, None) => format!(
            "{not}. Past messages could not be shared: {why}. {instead}, or turn sharing off."
        ),
        (Invitation::None | Invitation::Unknown, Some(_)) => match out {
            None => format!("{not}: {why}. {instead}, or turn sharing off."),
            Some(KEYS_OUT) => format!("{not}: {why}. {KEYS_OUT_AGAIN}"),
            Some(out) => format!("{not}: {why}. {out}"),
        },
    };
    InviteFailed {
        text,
        look: false,
        sharing: true,
        doubt: None,
        to_be_read: out.is_some(),
    }
}

/// Whether the keys were kept back because the user had verified the invited person and that
/// no longer holds: either of the two has another identity now, and the error does not say
/// which.
fn is_lapsed_verification(err: &matrix_sdk::Error) -> bool {
    matches!(
        err,
        matrix_sdk::Error::OlmError(olm) if matches!(
            &**olm,
            OlmError::SessionRecipientCollectionError(
                SessionRecipientCollectionError::VerifiedUserChangedIdentity(_)
            )
        )
    )
}

/// Joins `room` (accepts its invitation). `Err` if it was not even tried.
pub(super) async fn join(
    room: &Room,
    direct: &DirectChats,
) -> Result<matrix_sdk::Result<()>, NotChanged> {
    invited::readable(room, invited::PATIENCE).await;
    let before = room.state();
    let join = async {
        match room.join().await {
            Err(err) if went_in(before, room, &err) => Ok(()),
            joined => joined,
        }
    };
    direct.joining(&room.client(), room.room_id(), join).await
}

/// Whether a join that failed with `err` put the account into `room` all the same;
/// `before` is the room's state before it (one that was joined already tells nothing).
///
/// Once in, the SDK marks the room as a direct chat if it is one, and takes the keys to
/// past messages that came with the invitation. When one of these fails it returns that
/// error in place of the room it joined.
pub(super) fn went_in(before: RoomState, room: &Room, err: &matrix_sdk::Error) -> bool {
    let joined = before != RoomState::Joined && room.state() == RoomState::Joined;
    if joined {
        tracing::warn!(why = %crate::logsafe::kind(err), "joined a room, but not all that follows was done");
    }
    joined
}

#[cfg(test)]
mod on_a_server;

#[cfg(test)]
pub(in crate::matrix) mod tests;
