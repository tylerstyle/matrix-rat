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
pub(in crate::matrix) mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{DeviceId, RoomId};
    use matrix_sdk_base::crypto::OlmMachine;
    use matrix_sdk_base::crypto::store::types::DehydratedDeviceKey;
    use matrix_sdk_base::crypto::types::requests::AnyOutgoingRequest;
    use serde_json::{Value, json};

    use super::*;
    use crate::matrix::spaces::fake::{self, Reply, Request};

    pub(in crate::matrix) const ROOM: &str = "!rats:localhost";
    pub(in crate::matrix) const BOB: &str = "@bob:localhost";
    const BUDGET: Duration = Duration::from_secs(20);

    /// What a server hands out of someone's: their identity with a device it has signed
    /// (`/keys/query`), and a key to start talking to that device (`/keys/claim`).
    pub(in crate::matrix) struct Keys {
        query: Value,
        claim: Value,
    }

    pub(in crate::matrix) async fn keys_of(user: &str, device: &str) -> Keys {
        let user_id = <&UserId>::try_from(user).unwrap();
        let machine = OlmMachine::new(user_id, <&DeviceId>::from(device)).await;
        identity_made_by(&machine).await
    }

    /// The identity that this device makes for its owner: a new one each time.
    async fn identity_made_by(machine: &OlmMachine) -> Keys {
        let (user, device) = (machine.user_id().as_str(), machine.device_id().as_str());
        let made = machine.bootstrap_cross_signing(true).await.unwrap();
        let upload = made.upload_keys_req.as_ref().unwrap();
        let AnyOutgoingRequest::KeysUpload(keys) = upload.request() else {
            panic!("no upload of the device's keys");
        };
        let mut device_keys = serde_json::to_value(keys.device_keys.as_ref().unwrap()).unwrap();
        // The identity's signature of the device goes up by itself; a server adds it.
        let signed = serde_json::to_value(&made.upload_signatures_req.signed_keys).unwrap();
        let signatures = signed[user][device]["signatures"][user]
            .as_object()
            .unwrap();
        for (key, signature) in signatures {
            device_keys["signatures"][user][key] = signature.clone();
        }
        let one_time = serde_json::to_value(&keys.one_time_keys).unwrap();
        let (key_id, key) = one_time.as_object().unwrap().iter().next().unwrap();
        let identity = &made.upload_signing_keys_req;
        let mut query = json!({
            "device_keys": { user: { device: device_keys } },
            "master_keys": { user: identity.master_key },
            "self_signing_keys": { user: identity.self_signing_key },
        });
        // Shown to its owner only, whose identity is incomplete without it.
        if user == fake::ME {
            query["user_signing_keys"] = json!({ user: identity.user_signing_key });
        }
        Keys {
            query,
            claim: json!({ "one_time_keys": { user: { device: { key_id: key } } } }),
        }
    }

    /// The same for someone who is logged in nowhere: what the server has is a stored
    /// device (MSC3814) of theirs.
    async fn stored_keys_of(user: &str) -> Keys {
        let user_id = <&UserId>::try_from(user).unwrap();
        let machine = OlmMachine::new(user_id, <&DeviceId>::from("GONE")).await;
        let made = machine.bootstrap_cross_signing(false).await.unwrap();
        let stored = machine.dehydrated_devices().create().await.unwrap();
        let key = DehydratedDeviceKey::new();
        let upload = stored
            .keys_for_upload("Stored".to_owned(), &key)
            .await
            .unwrap();
        let device = upload.device_id.as_str();
        let one_time = serde_json::to_value(&upload.one_time_keys).unwrap();
        let (key_id, key) = one_time.as_object().unwrap().iter().next().unwrap();
        let identity = &made.upload_signing_keys_req;
        Keys {
            query: json!({
                "device_keys": { user: { device: upload.device_keys } },
                "master_keys": { user: identity.master_key },
                "self_signing_keys": { user: identity.self_signing_key },
            }),
            claim: json!({ "one_time_keys": { user: { device: { key_id: key } } } }),
        }
    }

    pub(in crate::matrix) fn encryption() -> Value {
        fake::state(
            "m.room.encryption",
            "",
            json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
        )
    }

    fn visibility(shown: &str) -> Value {
        fake::state(
            "m.room.history_visibility",
            "",
            json!({ "history_visibility": shown }),
        )
    }

    /// [`super::invite`] while no write fence goes up.
    pub(in crate::matrix) async fn invite(
        client: &Client,
        room_id: &str,
        user_id: &str,
        asked: Asked,
        share: bool,
        despite: Option<&Doubt>,
        budget: Duration,
    ) -> Result<PastShared, InviteFailed> {
        let door = Door::default();
        super::invite(
            client, &door, room_id, user_id, asked, share, despite, budget,
        )
        .await
    }

    fn is_invitation(request: &Request) -> bool {
        request.method == "POST" && request.path.ends_with(&format!("/rooms/{ROOM}/invite"))
    }

    /// The question whether Bob is in the room, or invited.
    fn is_membership(request: &Request) -> bool {
        request
            .path
            .ends_with(&format!("/rooms/{ROOM}/state/m.room.member/{BOB}"))
    }

    fn is_upload(request: &Request) -> bool {
        request.method == "POST" && request.path.ends_with("/upload") && is_media(request)
    }

    fn is_media(request: &Request) -> bool {
        request.path.contains("/media/")
    }

    pub(in crate::matrix) fn is_to_device(request: &Request) -> bool {
        request.path.contains("/sendToDevice/")
    }

    /// The answer to `/members` of [`ROOM`]: these people, with their membership.
    pub(in crate::matrix) fn member_list(people: &[(&str, &str)]) -> Value {
        let events: Vec<Value> = people
            .iter()
            .map(|(user, membership)| {
                let content = json!({ "membership": membership });
                let mut event = fake::state("m.room.member", user, content);
                event["room_id"] = json!(ROOM);
                event
            })
            .collect();
        json!({ "chunk": events })
    }

    pub(in crate::matrix) fn is_members(request: &Request) -> bool {
        request.path.ends_with("/members")
    }

    pub(in crate::matrix) fn count(
        server: &fake::Server,
        which: impl Fn(&Request) -> bool,
    ) -> usize {
        server.requests().iter().filter(|r| which(r)).count()
    }

    fn error(status: u16, errcode: &str) -> Reply {
        let body = json!({ "errcode": errcode, "error": "words of the server" });
        Reply::Status(status, body.to_string())
    }

    /// Alice, signed in to a server where she is in [`ROOM`] with `state`, and where Bob
    /// has `bob`'s keys. `first` has the first say on every request.
    pub(in crate::matrix) async fn alice_in(
        state: Vec<Value>,
        bob: Option<Keys>,
        first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
    ) -> (fake::Server, Client, Room) {
        let server = server_of_alice(state, bob, first).await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        (server, client, room)
    }

    async fn server_of_alice(
        state: Vec<Value>,
        bob: Option<Keys>,
        first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
    ) -> fake::Server {
        let invited = Arc::new(AtomicBool::new(false));
        fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, state) } }),
            Box::new(move |request| {
                if let Some(reply) = first(request) {
                    return Some(reply);
                }
                let path = request.path.as_str();
                let answer = if is_invitation(request) {
                    invited.store(true, Ordering::SeqCst);
                    json!({})
                } else if is_members(request) {
                    let mut members = vec![(fake::ME, "join")];
                    if invited.load(Ordering::SeqCst) {
                        members.push((BOB, "invite"));
                    }
                    member_list(&members)
                } else if is_membership(request) {
                    if !invited.load(Ordering::SeqCst) {
                        return Some(error(404, "M_NOT_FOUND"));
                    }
                    json!({ "membership": "invite" })
                } else if path.ends_with("/keys/query") && request.body.contains(BOB) {
                    match &bob {
                        Some(bob) => bob.query.clone(),
                        None => json!({ "device_keys": {} }),
                    }
                } else if path.ends_with("/keys/claim") {
                    match &bob {
                        Some(bob) => bob.claim.clone(),
                        None => json!({ "one_time_keys": {} }),
                    }
                } else if is_upload(request) {
                    json!({ "content_uri": "mxc://localhost/keys" })
                } else if path.ends_with("/media/config") {
                    json!({ "m.upload.size": 1_000_000 })
                } else if request.method == "PUT" && path.contains("/send/") {
                    json!({ "event_id": "$sent" })
                } else if request.method == "GET"
                    && (path.contains("/account_data/")
                        || path.ends_with("/room_keys/version")
                        || path.contains("/state/m.room.encryption"))
                {
                    return Some(error(404, "M_NOT_FOUND"));
                } else {
                    return None;
                };
                Some(Reply::Json(answer.to_string()))
            }),
        )
        .await
    }

    /// Alice as [`alice_in`], her device verified, in an encrypted room with an open history
    /// that has a message in it.
    async fn alice_with_a_past(
        bob: Option<Keys>,
        first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
    ) -> (fake::Server, Client, Room) {
        let state = vec![encryption(), visibility("shared")];
        let (server, client, room) = alice_in(state, bob, first).await;
        have_a_past(&client, &room).await;
        assert_eq!(count(&server, is_to_device), 0);
        (server, client, room)
    }

    async fn have_a_past(client: &Client, room: &Room) {
        let encryption = client.encryption();
        encryption.bootstrap_cross_signing(None).await.unwrap();
        say(room, "before").await;
        assert_eq!(
            past_messages(room, &Door::default()).await,
            PastMessages::Shareable
        );
    }

    pub(in crate::matrix) async fn say(room: &Room, text: &str) {
        room.send(RoomMessageEventContent::text_plain(text))
            .await
            .unwrap();
    }

    /// A name of theirs that is none does not hide that they are there.
    #[tokio::test]
    async fn whether_someone_is_invited_is_told_by_their_membership_alone() {
        for (answer, expected) in [
            (json!({ "membership": "invite" }), Some(true)),
            (
                json!({ "membership": "join", "displayname": 7 }),
                Some(true),
            ),
            (json!({ "membership": "ban" }), Some(false)),
            (json!({ "membership": 7 }), None),
            (json!({}), None),
        ] {
            let (server, _client, room) = alice_in(Vec::new(), None, move |request| {
                is_membership(request).then(|| Reply::Json(answer.to_string()))
            })
            .await;
            let bob = <&UserId>::try_from(BOB).unwrap();
            assert_eq!(is_in(&room, bob, LOOK).await, expected);
            assert_eq!(count(&server, is_membership), 1);
        }
        for (reply, expected) in [
            (error(404, "M_NOT_FOUND"), Some(false)),
            (error(404, "M_UNRECOGNIZED"), None),
            (error(403, "M_FORBIDDEN"), None),
        ] {
            let (server, _client, room) = alice_in(Vec::new(), None, move |request| {
                is_membership(request).then(|| reply.clone())
            })
            .await;
            let bob = <&UserId>::try_from(BOB).unwrap();
            assert_eq!(is_in(&room, bob, LOOK).await, expected);
            assert_eq!(count(&server, is_membership), 1);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_the_invited_can_read_is_known_for_each_kind_of_room() {
        for (state, expected) in [
            (vec![], PastMessages::Open),
            (vec![visibility("shared")], PastMessages::Open),
            (vec![visibility("joined")], PastMessages::FromJoin),
            (
                vec![encryption(), visibility("joined")],
                PastMessages::FromJoin,
            ),
            (
                vec![encryption(), visibility("invited")],
                PastMessages::FromInvite,
            ),
            // Nothing said is an open history; without cross-signing nothing can be shared.
            (vec![encryption()], PastMessages::NoCrossSigning),
            (
                vec![encryption(), visibility("world_readable")],
                PastMessages::NoCrossSigning,
            ),
        ] {
            let shown = format!("{state:?}");
            let (_server, _client, room) = alice_in(state, None, |_| None).await;
            assert_eq!(
                past_messages(&room, &Door::default()).await,
                expected,
                "{shown}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn past_messages_are_sent_before_the_invitation() {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let (server, client, _room) = alice_with_a_past(Some(bob), |_| None).await;
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
        let at = |which: fn(&Request) -> bool| server.requests().iter().position(which).unwrap();
        assert!(at(is_upload) < at(is_to_device));
        assert!(at(is_to_device) < at(is_invitation));
        // To Bob's device, and to nobody else.
        let told = server.requests().into_iter().find(is_to_device).unwrap();
        let told: Value = serde_json::from_str(&told.body).unwrap();
        let people = told["messages"].as_object().unwrap();
        assert_eq!(people.keys().collect::<Vec<_>>(), [BOB]);
        assert!(told["messages"][BOB]["BOBDEVICE"].is_object());
    }

    /// The SDK says nothing when there was nobody to give the keys to.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_without_a_verified_device_is_invited_and_it_is_said_that_they_got_nothing() {
        let (server, client, _room) = alice_with_a_past(None, |_| None).await;
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::NoVerifiedDevice));
        assert_eq!(count(&server, is_to_device), 0);
        assert_eq!(count(&server, is_invitation), 1);
    }

    /// The keys went out, so neither "they got nothing" nor "they have it" is true.
    #[tokio::test(flavor = "multi_thread")]
    async fn keys_that_went_to_a_stored_device_alone_are_not_said_to_have_arrived() {
        let bob = stored_keys_of(BOB).await;
        let (server, client, _room) = alice_with_a_past(Some(bob), |_| None).await;
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::Unsure));
        assert_eq!(count(&server, is_to_device), 1);
        assert_eq!(count(&server, is_invitation), 1);
    }

    /// Turned off, nothing of the past leaves this device: no file with keys, no word to the
    /// person's devices. What is written next is for them too: the members are asked for
    /// again before it goes out, and its key goes to Bob.
    #[tokio::test(flavor = "multi_thread")]
    async fn without_past_messages_no_key_is_sent_but_the_next_message_is_for_them_too() {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let (server, client, room) = alice_with_a_past(Some(bob), |_| None).await;
        let asked = count(&server, is_members);
        let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::No));
        assert_eq!(count(&server, is_invitation), 1);
        assert_eq!(count(&server, is_media), 0);
        assert_eq!(count(&server, is_to_device), 0);
        say(&room, "after").await;
        assert_eq!(count(&server, is_members), asked + 1);
        assert_eq!(count(&server, is_to_device), 1);
    }

    /// The SDK shares from a verified device only, and would fail the invitation on this one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_that_is_not_verified_still_invites() {
        let elsewhere = keys_of(fake::ME, "ELSEWHERE").await.query;
        let state = vec![encryption(), visibility("shared")];
        let (server, client, room) = alice_in(state, None, move |request| {
            (request.path.ends_with("/keys/query") && request.body.contains(fake::ME))
                .then(|| Reply::Json(elsewhere.to_string()))
        })
        .await;
        let me = <&UserId>::try_from(fake::ME).unwrap();
        crate::matrix::direct::identity_now(&client, me)
            .await
            .unwrap();
        say(&room, "before").await;
        assert_eq!(
            past_messages(&room, &Door::default()).await,
            PastMessages::Unverified
        );
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::No));
        assert_eq!(count(&server, is_invitation), 1);
        assert_eq!(count(&server, is_media), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn when_past_messages_cannot_be_shared_nobody_is_invited_and_that_is_what_is_said() {
        for (status, errcode, start) in [
            (
                413,
                "M_TOO_LARGE",
                "Not invited. Past messages could not be shared: ",
            ),
            // Said of the file or of the invitation: no more is claimed than is known. (Bob
            // was never met, so there is no device yet that could have the keys.)
            (400, "M_UNKNOWN", "Not invited: words of the server"),
        ] {
            let bob = keys_of(BOB, "BOBDEVICE").await;
            let (server, client, _room) = alice_with_a_past(Some(bob), move |request| {
                is_upload(request).then(|| error(status, errcode))
            })
            .await;
            let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
                .await
                .unwrap_err();
            assert!(failed.sharing, "{errcode}");
            assert!(failed.text.starts_with(start), "{}", failed.text);
            assert!(
                failed.text.ends_with(". Try again, or turn sharing off."),
                "{}",
                failed.text
            );
            assert_eq!(count(&server, is_invitation), 0);
            // And without the past it goes through.
            let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
            assert_eq!(result, Ok(PastShared::No));
            assert_eq!(count(&server, is_invitation), 1);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_that_is_refused_is_not_blamed_on_past_messages() {
        let refused = "Could not invite: not allowed (words of the server)";
        // Refused after the keys were sent, which is said; not where none were.
        let with_keys = format!("{refused}. {KEYS_OUT}");
        for (share, device, text) in [
            (true, true, with_keys.as_str()),
            (true, false, refused),
            (false, true, refused),
        ] {
            let bob = if device {
                Some(keys_of(BOB, "BOBDEVICE").await)
            } else {
                None
            };
            let (server, client, _room) = alice_with_a_past(bob, |request| {
                is_invitation(request).then(|| error(403, "M_FORBIDDEN"))
            })
            .await;
            let failed = invite(&client, ROOM, BOB, Asked::Invite, share, None, BUDGET)
                .await
                .unwrap_err();
            assert_eq!(failed.text, text);
            assert!(!failed.sharing);
            assert_eq!(count(&server, is_to_device) > 0, share && device);
            // The server has said it: it is asked no more than before the keys were sent.
            assert_eq!(count(&server, is_membership), usize::from(share));
        }
    }

    /// The server can take an invitation and its answer get lost. Nobody is told then that
    /// someone was not invited who was, whichever way it was asked for.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_whose_answer_is_lost_is_told_as_the_server_has_it() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Lost {
            Cut,
            /// A server in front of it answers. (501, which the SDK does not try again on its
            /// own, as it does others for minutes.)
            Broken,
            /// Not in time. (With past messages it is the SDK that waits, for longer.)
            Silence,
        }
        use Lost::{Broken, Cut, Silence};
        let ways = [
            (Asked::Invite, true, Cut),
            (Asked::Invite, true, Broken),
            (Asked::Invite, false, Cut),
            (Asked::Invite, false, Broken),
            (Asked::Invite, false, Silence),
            (Asked::Accept, true, Cut),
            (Asked::Accept, false, Cut),
        ];
        let mut rows = tokio::task::JoinSet::new();
        for (asked, share, lost) in ways {
            for has in [Some("invite"), Some("join"), Some("leave"), None] {
                rows.spawn(async move {
                    let bob = keys_of(BOB, "BOBDEVICE").await;
                    let out = AtomicBool::new(false);
                    let (server, client, room) = alice_with_a_past(Some(bob), move |request| {
                        if is_invitation(request) {
                            out.store(true, Ordering::SeqCst);
                            return Some(match lost {
                                Cut => Reply::Cut,
                                Broken => error(501, "M_UNKNOWN"),
                                Silence => Reply::Never,
                            });
                        }
                        if !is_membership(request) {
                            return None;
                        }
                        Some(match has {
                            _ if !out.load(Ordering::SeqCst) => error(404, "M_NOT_FOUND"),
                            Some(known) => Reply::Json(json!({ "membership": known }).to_string()),
                            None => error(403, "M_FORBIDDEN"),
                        })
                    })
                    .await;
                    let budget = match lost {
                        Silence => Duration::from_secs(2),
                        Cut | Broken => BUDGET,
                    };
                    let result = invite(&client, ROOM, BOB, asked, share, None, budget).await;
                    let shown = format!("{asked:?}, {share}, {lost:?}, {has:?}");
                    assert_eq!(count(&server, is_to_device), usize::from(share), "{shown}");
                    let members = count(&server, is_members);
                    say(&room, "after").await;
                    // They may be in: the next message is not sent without asking who is.
                    assert_eq!(count(&server, is_members), members + 1, "{shown}");
                    let why = match lost {
                        Cut => "the server could not be reached",
                        Broken => "words of the server",
                        Silence => "the server did not answer in time",
                    };
                    let expected = match (asked, has) {
                        (_, Some("invite" | "join")) => {
                            let past = if share {
                                PastShared::Given
                            } else {
                                PastShared::No
                            };
                            assert_eq!(result, Ok(past), "{shown}");
                            return;
                        }
                        (Asked::Invite, Some(_)) if share && lost == Broken => {
                            format!("Not invited: {why}. {KEYS_OUT_AGAIN}")
                        }
                        (_, Some(_)) => {
                            let text = format!("Could not {}: {why}", asked.what());
                            if share {
                                format!("{text}. {KEYS_OUT}")
                            } else {
                                text
                            }
                        }
                        (_, None) => {
                            let done = match asked {
                                Asked::Invite => "the invitation went out",
                                Asked::Accept => "@bob:localhost was let in",
                            };
                            let text = format!("It is not known whether {done} ({why}).");
                            if share {
                                format!("{text} {KEYS_OUT}")
                            } else {
                                text
                            }
                        }
                    };
                    let failed = result.expect_err(&shown);
                    assert_eq!(failed.text, expected, "{shown}");
                    assert_eq!(failed.to_be_read, share || has.is_none(), "{shown}");
                    assert_eq!(failed.look, has.is_none(), "{shown}");
                });
            }
        }
        while let Some(row) = rows.join_next().await {
            row.unwrap();
        }
    }

    /// Which step failed is not always known. What is said of the keys is true either way,
    /// and turning sharing off is not named as if it took them back.
    #[tokio::test(flavor = "multi_thread")]
    async fn keys_that_may_be_out_are_told_of_whichever_step_failed() {
        let again = "Try again, or turn sharing off.";
        let out = KEYS_OUT_AGAIN;
        let mut rows = tokio::task::JoinSet::new();
        for (step, cut, device, text) in [
            (
                is_upload as fn(&Request) -> bool,
                true,
                true,
                format!(
                    "Not invited. Past messages could not be shared: the server could not be \
                     reached. {again}"
                ),
            ),
            (
                is_to_device,
                true,
                true,
                format!("Not invited: the server could not be reached. {out}"),
            ),
            (
                is_to_device,
                false,
                true,
                format!("Not invited: words of the server. {out}"),
            ),
            (
                is_invitation,
                false,
                true,
                format!("Not invited: words of the server. {out}"),
            ),
            // There was nobody to send them to.
            (
                is_invitation,
                false,
                false,
                format!("Not invited: words of the server. {again}"),
            ),
        ] {
            rows.spawn(async move {
                let bob = keys_of(BOB, "BOBDEVICE").await;
                let bob = device.then_some(bob);
                let (_server, client, _room) = alice_with_a_past(bob, move |request| {
                    step(request).then(|| {
                        if cut {
                            Reply::Cut
                        } else {
                            error(501, "M_UNKNOWN")
                        }
                    })
                })
                .await;
                let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
                    .await
                    .unwrap_err();
                assert_eq!(failed.text, text);
                assert!(failed.sharing, "{text}");
                assert_eq!(failed.to_be_read, text.contains("the keys"), "{text}");
            });
        }
        while let Some(row) = rows.join_next().await {
            row.unwrap();
        }
    }

    /// That somebody is invited says something of this invitation only if they were not
    /// before it; and of the past, only if it was the invitation that failed.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_earlier_invitation_is_not_taken_for_word_of_the_past() {
        let unsure = "It is not known whether past messages were shared: words of the server. \
                      Try again.";
        let before = Reply::Json(json!({ "membership": "invite" }).to_string());
        for (membership, step, reply, expected) in [
            // His devices were not even asked for yet.
            (
                before.clone(),
                is_upload as fn(&Request) -> bool,
                error(501, "M_UNKNOWN"),
                Err("Past messages could not be shared: words of the server. Try again."),
            ),
            (
                before.clone(),
                is_to_device,
                error(501, "M_UNKNOWN"),
                Err(unsure),
            ),
            // What was before is not known.
            (
                error(403, "M_FORBIDDEN"),
                is_invitation,
                error(501, "M_UNKNOWN"),
                Err(unsure),
            ),
            (
                before.clone(),
                is_upload,
                Reply::Cut,
                Err(
                    "Past messages could not be shared: the server could not be reached. Try \
                     again.",
                ),
            ),
            (before, is_invitation, Reply::Cut, Ok(PastShared::Given)),
        ] {
            let bob = keys_of(BOB, "BOBDEVICE").await;
            let failed = AtomicBool::new(false);
            let (_server, client, _room) = alice_with_a_past(Some(bob), move |request| {
                if step(request) {
                    failed.store(true, Ordering::SeqCst);
                    return Some(reply.clone());
                }
                is_membership(request).then(|| {
                    if failed.load(Ordering::SeqCst) {
                        Reply::Json(json!({ "membership": "invite" }).to_string())
                    } else {
                        membership.clone()
                    }
                })
            })
            .await;
            let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
            assert_eq!(
                result.map_err(|failed| failed.text),
                expected.map_err(str::to_owned)
            );
        }
    }

    /// What became of the keys is told of somebody invited before as of anyone else: that
    /// there was no device to send them to, and that the identity changed while they were sent.
    #[test]
    fn what_became_of_the_keys_is_told_of_someone_invited_before_too() {
        let err = matrix_sdk::Error::NoOlmMachine;
        let why = explain(&err);
        let why = without_stop(&why);
        let could_not = format!("Past messages could not be shared: {why}. Try again.");
        let unsure = format!("It is not known whether past messages were shared: {why}.");
        let user = <&UserId>::try_from(BOB).unwrap();
        for (shared, text, to_be_read) in [
            (
                Some(PastShared::Changed),
                format!(
                    "{unsure} Their devices may already have the keys to past messages, and their \
                     identity changed while these were sent: ask them whether they reset it."
                ),
                true,
            ),
            (None, could_not.clone(), false),
            (Some(PastShared::NoVerifiedDevice), could_not, false),
            (
                Some(PastShared::Given),
                format!("{unsure} Try again."),
                true,
            ),
            (
                Some(PastShared::Unsure),
                format!("{unsure} Try again."),
                true,
            ),
        ] {
            for asked in [Asked::Invite, Asked::Accept] {
                let failed = not_shared(asked, user, &err, Invitation::Earlier, shared);
                assert_eq!(failed.text, text, "{asked:?}, {shared:?}");
                assert_eq!(failed.to_be_read, to_be_read, "{asked:?}, {shared:?}");
                assert!(failed.sharing, "{asked:?}, {shared:?}");
            }
        }
    }

    /// Whoever pressed "accept" is not told of an invitation they know nothing of.
    #[tokio::test(flavor = "multi_thread")]
    async fn of_a_join_request_it_is_said_who_was_not_let_in() {
        let bobs = Bobs::new(2).await;
        let answering = bobs.clone();
        let failing = Arc::new(AtomicBool::new(true));
        let fails = failing.clone();
        let (_server, client, _room) = alice_with_a_past(None, move |request| {
            if fails.load(Ordering::SeqCst) && is_upload(request) {
                return Some(error(413, "M_TOO_LARGE"));
            }
            answering.answer(request)
        })
        .await;
        meet_bob(&client).await;
        let accept = || invite(&client, ROOM, BOB, Asked::Accept, true, None, BUDGET);
        assert_eq!(
            accept().await.unwrap_err().text,
            "@bob:localhost was not let in. Past messages could not be shared: words of the \
             server. Try again, or turn sharing off."
        );
        failing.store(false, Ordering::SeqCst);
        bobs.now_has(1);
        let stopped = accept().await.unwrap_err();
        assert!(
            stopped.text.ends_with(" @bob:localhost is not let in yet."),
            "{}",
            stopped.text
        );
        assert!(!stopped.text.contains("invited"), "{}", stopped.text);
        let user = <&UserId>::try_from(BOB).unwrap();
        let doubt = stopped.doubt.unwrap();
        assert_eq!(
            InviteFailed::doubtful(doubt, Invitation::Unknown, Asked::Accept, user).text,
            "Identity changed: ask them. It is not known whether @bob:localhost was let in with \
             the past messages."
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_alone_is_given_up_on_when_the_server_is_silent() {
        let (_server, client, _room) = alice_in(vec![], None, |request| {
            is_invitation(request).then_some(Reply::Never)
        })
        .await;
        let budget = Duration::from_millis(200);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, false, None, budget)
            .await
            .unwrap_err();
        assert!(!failed.sharing);
        assert!(failed.text.contains(crate::matrix::requests::TOO_SLOW));
    }

    /// Bob's side of a server that hands out one identity of his after the other: `at` says
    /// which of `keys`. `quiet`: how many more questions about him it does not answer.
    pub(in crate::matrix) struct Bobs {
        keys: Vec<Keys>,
        at: AtomicUsize,
        quiet: AtomicUsize,
        /// He gets the next one as soon as the file with the keys is uploaded, which is
        /// after he was looked at.
        next_on_upload: AtomicBool,
    }

    impl Bobs {
        pub(in crate::matrix) async fn new(count: usize) -> Arc<Self> {
            let mut keys = Vec::new();
            for n in 0..count {
                keys.push(keys_of(BOB, &format!("BOBDEVICE{n}")).await);
            }
            Self::with(keys)
        }

        /// He resets his identity on the one device he has, which stays the same.
        async fn on_one_device(count: usize) -> Arc<Self> {
            let bob = <&UserId>::try_from(BOB).unwrap();
            let machine = OlmMachine::new(bob, <&DeviceId>::from("BOBDEVICE")).await;
            let mut keys = Vec::new();
            for _ in 0..count {
                keys.push(identity_made_by(&machine).await);
            }
            Self::with(keys)
        }

        fn with(keys: Vec<Keys>) -> Arc<Self> {
            Arc::new(Self {
                keys,
                at: AtomicUsize::new(0),
                quiet: AtomicUsize::new(0),
                next_on_upload: AtomicBool::new(false),
            })
        }

        pub(in crate::matrix) fn now_has(&self, n: usize) {
            self.at.store(n, Ordering::SeqCst);
        }

        pub(in crate::matrix) fn answer(&self, request: &Request) -> Option<Reply> {
            if is_upload(request) && self.next_on_upload.swap(false, Ordering::SeqCst) {
                self.at.fetch_add(1, Ordering::SeqCst);
            }
            let keys = &self.keys[self.at.load(Ordering::SeqCst)];
            if is_asking_for_bob(request) {
                let one_less = |quiet: usize| quiet.checked_sub(1);
                let quiet = self
                    .quiet
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, one_less);
                return Some(if quiet.is_ok() {
                    Reply::Never
                } else {
                    Reply::Json(keys.query.to_string())
                });
            }
            request
                .path
                .ends_with("/keys/claim")
                .then(|| Reply::Json(keys.claim.to_string()))
        }
    }

    /// Waits for something the server sees, for a few seconds at most.
    async fn until(seen: impl Fn() -> bool) {
        for _ in 0..1000 {
            if seen() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the server did not see it");
    }

    fn is_asking_for_bob(request: &Request) -> bool {
        request.path.ends_with("/keys/query") && request.body.contains(BOB)
    }

    pub(in crate::matrix) async fn meet_bob(client: &Client) {
        let bob = <&UserId>::try_from(BOB).unwrap();
        let met = crate::matrix::direct::identity_now(client, bob).await;
        assert!(met.unwrap().is_some());
    }

    /// Alice in a room with a past she can share, and Bob, whom she has met with the first
    /// of his `count` identities.
    async fn alice_who_met_bob(count: usize) -> (fake::Server, Client, Room, Arc<Bobs>) {
        let bobs = Bobs::new(count).await;
        let answering = bobs.clone();
        let (server, client, room) =
            alice_with_a_past(None, move |request| answering.answer(request)).await;
        meet_bob(&client).await;
        assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
        (server, client, room, bobs)
    }

    /// Nothing of the past left this device, and nobody was invited.
    fn assert_nothing_sent(server: &fake::Server) {
        assert_eq!(count(server, is_media), 0);
        assert_eq!(count(server, is_to_device), 0);
        assert_eq!(count(server, is_invitation), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn someone_whose_identity_changed_gets_the_past_only_when_the_user_was_told_and_says_so()
    {
        let (server, client, room, bobs) = alice_who_met_bob(2).await;
        bobs.now_has(1);
        // Whatever the popup knew: here it knew nothing.
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
            .await
            .unwrap_err();
        assert_nothing_sent(&server);
        assert!(failed.sharing);
        assert_eq!(
            failed.text,
            "Identity changed: ask them. Most people reset it themselves. Make sure before you \
             share past messages. Not invited yet."
        );
        let told = failed.doubt.unwrap();
        assert!(matches!(told, Doubt::Changed(_)));
        assert_eq!(
            doubt(&room, &Door::default(), BOB).await,
            Some(told.clone())
        );
        // It could not be checked, or that is all that was said: not the same thing.
        let less = Some(&Doubt::Unchecked);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, less, BUDGET)
            .await
            .unwrap_err();
        assert_eq!(failed.doubt.as_ref(), Some(&told));
        assert_nothing_sent(&server);
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
        assert_eq!(count(&server, is_to_device), 1);
        assert_eq!(count(&server, is_invitation), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn without_the_past_a_changed_identity_holds_up_no_invitation() {
        let (server, client, _room, bobs) = alice_who_met_bob(2).await;
        bobs.now_has(1);
        let asked = count(&server, is_asking_for_bob);
        let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::No));
        assert_eq!(count(&server, is_asking_for_bob), asked);
        assert_eq!(count(&server, is_to_device), 0);
    }

    /// What the user agreed to is the identity they were told about.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_changed_once_more_is_told_once_more() {
        let (server, client, room, bobs) = alice_who_met_bob(3).await;
        bobs.now_has(1);
        let told = doubt(&room, &Door::default(), BOB).await.unwrap();
        bobs.now_has(2);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET)
            .await
            .unwrap_err();
        assert_nothing_sent(&server);
        let now = failed.doubt.unwrap();
        assert!(matches!(now, Doubt::Changed(_)));
        assert_ne!(now, told);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_was_accepted_is_no_news_any_more() {
        let (_server, client, room, bobs) = alice_who_met_bob(2).await;
        bobs.now_has(1);
        assert!(doubt(&room, &Door::default(), BOB).await.is_some());
        let bob = <&UserId>::try_from(BOB).unwrap();
        let identity = client.encryption().get_user_identity(bob).await;
        identity.unwrap().unwrap().pin().await.unwrap();
        assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
    }

    /// Something else, as a sync does, hears of another identity while the invitation itself
    /// is out: it is not said that nobody was invited when they were.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_changes_when_the_past_is_out_is_told_with_the_invitation() {
        for arrived in [true, false] {
            let bobs = Bobs::new(2).await;
            let answering = bobs.clone();
            let out = AtomicBool::new(false);
            let (server, client, _room) = alice_with_a_past(None, move |request| {
                if is_invitation(request) {
                    out.store(true, Ordering::SeqCst);
                    return Some(Reply::Late("{}".into()));
                }
                if is_membership(request) {
                    return Some(if arrived && out.load(Ordering::SeqCst) {
                        Reply::Json(json!({ "membership": "invite" }).to_string())
                    } else {
                        error(404, "M_NOT_FOUND")
                    });
                }
                answering.answer(request)
            })
            .await;
            meet_bob(&client).await;
            let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
            let syncing = async {
                until(|| count(&server, is_invitation) > 0).await;
                bobs.now_has(1);
                meet_bob(&client).await;
            };
            let (result, ()) = tokio::join!(sharing, syncing);
            if arrived {
                assert_eq!(result, Ok(PastShared::Changed));
            } else {
                assert!(matches!(result.unwrap_err().doubt, Some(Doubt::Changed(_))));
            }
            // They were on their way to the identity that was looked at.
            let told = server.requests().into_iter().find(is_to_device).unwrap();
            assert!(told.body.contains("BOBDEVICE0"));
            assert_eq!(count(&server, is_to_device), 1);
        }
    }

    /// Which of the two asked, the SDK or a sync beside it, cannot be told from the news: so
    /// the server is asked each time before it is said that nobody was invited. One that
    /// gives no answer leaves it open.
    #[tokio::test(flavor = "multi_thread")]
    async fn whoever_heard_of_the_change_the_server_says_whether_the_invitation_went_out() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Says {
            Nobody,
            Has(&'static str),
            /// It does not say.
            Nothing,
            /// An answer without what was asked for.
            Blank,
            /// Not in time.
            Silence,
        }
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Told {
            Invited,
            NotInvited,
            /// Invited some time ago: that says nothing of this invitation.
            Earlier,
            Unknown,
        }
        use Says::{Blank, Has, Nobody, Nothing, Silence};
        // Each with a server and an account of its own, so all at once.
        let mut rows = tokio::task::JoinSet::new();
        for (before, after, expected) in [
            (Nobody, Nobody, Told::NotInvited),
            (Nobody, Has("invite"), Told::Invited),
            (Nobody, Has("join"), Told::Invited),
            (Nobody, Has("leave"), Told::NotInvited),
            (Has("leave"), Has("invite"), Told::Invited),
            (Has("invite"), Has("invite"), Told::Earlier),
            (Has("join"), Nothing, Told::Earlier),
            (Nobody, Nothing, Told::Unknown),
            (Nobody, Blank, Told::Unknown),
            (Nobody, Silence, Told::Unknown),
            (Nothing, Nothing, Told::Unknown),
            (Nothing, Has("invite"), Told::Unknown),
            (Nothing, Nobody, Told::NotInvited),
        ] {
            rows.spawn(async move {
                let bobs = Bobs::new(2).await;
                let answering = bobs.clone();
                let uploaded = AtomicBool::new(false);
                let (server, client, _room) = alice_with_a_past(None, move |request| {
                    if is_upload(request) {
                        uploaded.store(true, Ordering::SeqCst);
                    }
                    if is_membership(request) {
                        let now = uploaded.load(Ordering::SeqCst);
                        return Some(match if now { after } else { before } {
                            Has(known) => Reply::Json(json!({ "membership": known }).to_string()),
                            Nobody => error(404, "M_NOT_FOUND"),
                            Nothing => error(403, "M_FORBIDDEN"),
                            Blank => Reply::Json("{}".to_owned()),
                            Silence => Reply::Never,
                        });
                    }
                    answering.answer(request)
                })
                .await;
                meet_bob(&client).await;
                bobs.next_on_upload.store(true, Ordering::SeqCst);
                let budget = match after {
                    Silence => Duration::from_secs(5),
                    Nobody | Has(_) | Nothing | Blank => BUDGET,
                };
                let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, budget).await;
                let shown = format!("{before:?}, {after:?}: {result:?}");
                assert_eq!(
                    result == Ok(PastShared::Changed),
                    expected == Told::Invited,
                    "{shown}"
                );
                if let Err(failed) = result {
                    let text = failed.text;
                    assert!(matches!(failed.doubt, Some(Doubt::Changed(_))), "{shown}");
                    assert!(text.starts_with("Identity changed"), "{shown}: {text}");
                    assert_eq!(
                        text.ends_with("Not invited yet."),
                        expected == Told::NotInvited,
                        "{shown}: {text}"
                    );
                    assert_eq!(
                        text.ends_with(
                            "It is not known whether the invitation went out with the past messages."
                        ),
                        expected == Told::Unknown,
                        "{shown}: {text}"
                    );
                }
                let asked = |which: fn(&Request) -> bool| {
                    let requests = server.requests();
                    let at = requests.iter().position(is_upload).unwrap();
                    requests[at..].iter().filter(|r| which(r)).count()
                };
                assert_eq!(
                    asked(is_membership),
                    usize::from(expected != Told::Earlier),
                    "{shown}"
                );
                assert_eq!(asked(is_to_device), 0, "{shown}");
            });
        }
        while let Some(row) = rows.join_next().await {
            row.unwrap();
        }
    }

    /// Between the news and the message to the device the SDK waits for the server. On a busy
    /// machine that answer can be there by the time it is looked for, and then nothing waits.
    #[tokio::test(flavor = "multi_thread")]
    async fn news_of_another_identity_stops_the_next_step_also_when_nothing_has_to_be_waited_for() {
        let (_server, client, room, bobs) = alice_who_met_bob(2).await;
        let bob = <&UserId>::try_from(BOB).unwrap();
        let before = known(&room, bob).await.unwrap().key;
        let updates = client.encryption().user_identities_stream().await.unwrap();
        bobs.now_has(1);
        let free = tokio::sync::Mutex::new(());
        let sent = AtomicBool::new(false);
        let sharing = async {
            meet_bob(&client).await;
            drop(free.lock().await);
            sent.store(true, Ordering::SeqCst);
            Ok(())
        };
        let ended = watched(sharing, updates, bob, before.as_ref()).await;
        assert!(matches!(ended, Watched::Stopped(Doubt::Changed(_))));
        assert!(!sent.load(Ordering::SeqCst));
    }

    /// Somebody can be invited once more, to be given the past: that they are not invited yet
    /// would not be true of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn of_somebody_invited_before_it_is_not_said_that_they_are_not() {
        for (membership, not_yet) in [("invite", false), ("join", false), ("leave", true)] {
            let bobs = Bobs::new(2).await;
            let answering = bobs.clone();
            let (_server, client, _room) = alice_with_a_past(None, move |request| {
                if is_membership(request) {
                    let known = json!({ "membership": membership });
                    return Some(Reply::Json(known.to_string()));
                }
                answering.answer(request)
            })
            .await;
            meet_bob(&client).await;
            bobs.now_has(1);
            let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
                .await
                .unwrap_err();
            assert!(matches!(failed.doubt, Some(Doubt::Changed(_))));
            assert_eq!(
                failed.text.contains("Not invited yet."),
                not_yet,
                "{membership}: {}",
                failed.text
            );
        }
    }

    /// The same while the file goes up: nothing went to anyone.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_changes_during_the_upload_stops_it_there() {
        let bobs = Bobs::new(2).await;
        let answering = bobs.clone();
        let (server, client, _room) = alice_with_a_past(None, move |request| {
            if is_membership(request) {
                return Some(error(404, "M_NOT_FOUND"));
            }
            is_upload(request)
                .then_some(Reply::Never)
                .or_else(|| answering.answer(request))
        })
        .await;
        meet_bob(&client).await;
        let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
        let syncing = async {
            until(|| count(&server, is_upload) > 0).await;
            bobs.now_has(1);
            meet_bob(&client).await;
        };
        let both = async { tokio::join!(sharing, syncing) };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), both)
            .await
            .expect("it waited for the upload");
        assert!(matches!(result.unwrap_err().doubt, Some(Doubt::Changed(_))));
        assert_eq!(count(&server, is_to_device), 0);
        assert_eq!(count(&server, is_invitation), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn news_of_others_or_of_the_same_identity_stop_no_invitation() {
        const CAROL: &str = "@carol:localhost";
        let bobs = Bobs::new(1).await;
        let answering = bobs.clone();
        let carols = [
            keys_of(CAROL, "FIRST").await.query,
            keys_of(CAROL, "SECOND").await.query,
        ];
        let asked = AtomicUsize::new(0);
        let (server, client, room) = alice_with_a_past(None, move |request| {
            if request.path.ends_with("/keys/query") && request.body.contains(CAROL) {
                let n = asked.fetch_add(1, Ordering::SeqCst);
                return Some(Reply::Json(carols[n.min(1)].to_string()));
            }
            if is_upload(request) {
                let file = json!({ "content_uri": "mxc://localhost/keys" });
                return Some(Reply::Late(file.to_string()));
            }
            answering.answer(request)
        })
        .await;
        meet_bob(&client).await;
        let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
        let syncing = async {
            until(|| count(&server, is_upload) > 0).await;
            let carol = <&UserId>::try_from(CAROL).unwrap();
            for _ in 0..2 {
                let met = crate::matrix::direct::identity_now(&client, carol).await;
                assert!(met.unwrap().is_some());
            }
            let changed = super::super::identity::changed_unaccepted(&client, carol).await;
            assert_eq!(changed, Some(true));
            // Stored anew, which the SDK tells as a change.
            let bob = <&UserId>::try_from(BOB).unwrap();
            let identity = client.encryption().get_user_identity(bob).await;
            identity.unwrap().unwrap().pin().await.unwrap();
        };
        let (result, ()) = tokio::join!(sharing, syncing);
        assert_eq!(result, Ok(PastShared::Given));
        assert_eq!(count(&server, is_to_device), 1);
        assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    }

    /// The store can have an identity and not say whether it changed: that is no word of its
    /// being the same. (Here it is the user's own, which it compares with nothing.)
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_nothing_is_said_of_was_not_checked() {
        let (_server, _client, room, _bobs) = alice_who_met_bob(1).await;
        let own = known(&room, room.own_user_id()).await.unwrap();
        assert!(own.key.is_some());
        assert_eq!(own.doubt, Some(Doubt::Unchecked));
    }

    /// The second net, for a change that nobody told of in time.
    #[tokio::test(flavor = "multi_thread")]
    async fn after_the_invitation_the_identity_is_compared_once_more() {
        let (_server, _client, room, bobs) = alice_who_met_bob(2).await;
        let bob = <&UserId>::try_from(BOB).unwrap();
        let key = known(&room, bob).await.unwrap().key;
        assert_eq!(
            given(&room, bob, key.as_ref(), false).await,
            PastShared::Given
        );
        assert_eq!(
            given(&room, bob, key.as_ref(), true).await,
            PastShared::Changed
        );
        bobs.now_has(1);
        assert!(doubt(&room, &Door::default(), BOB).await.is_some());
        let changed = given(&room, bob, key.as_ref(), false).await;
        assert_eq!(changed, PastShared::Changed);
        assert_eq!(keys_out(changed), Some(KEYS_OUT_CHANGED));
        // Never met before: nothing to compare.
        assert_eq!(given(&room, bob, None, false).await, PastShared::Given);
    }

    /// The SDK asks for the person's keys once more after the file with the keys to the past
    /// went up: what the server says then is what the user has to hear of, and nothing goes
    /// to that identity's devices before.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_changes_while_the_past_is_on_its_way_stops_it() {
        let (server, client, _room, bobs) = alice_who_met_bob(2).await;
        bobs.next_on_upload.store(true, Ordering::SeqCst);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
            .await
            .unwrap_err();
        assert_eq!(count(&server, is_upload), 1);
        assert_eq!(count(&server, is_to_device), 0);
        assert_eq!(count(&server, is_invitation), 0);
        assert!(failed.sharing);
        let told = failed.doubt.unwrap();
        assert!(matches!(told, Doubt::Changed(_)));
        // Dropped half-way, it left nothing behind that stands in the way of the next one.
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
        assert_eq!(count(&server, is_to_device), 1);
        assert_eq!(count(&server, is_invitation), 1);
    }

    /// The identity that was looked at is back in the store by the time the invitation is
    /// through, and nothing there tells of the other one.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_changes_and_changes_back_is_not_passed_over() {
        let bobs = Bobs::new(2).await;
        let answering = bobs.clone();
        let (server, client, _room) = alice_with_a_past(None, move |request| {
            let reply = answering.answer(request);
            // Told of the second one once, after the upload.
            if is_asking_for_bob(request) {
                answering.now_has(0);
            }
            if is_invitation(request) {
                return Some(Reply::Late("{}".into()));
            }
            reply
        })
        .await;
        meet_bob(&client).await;
        bobs.next_on_upload.store(true, Ordering::SeqCst);
        // What a sync would do that says Bob's keys are to be asked for.
        let asking = async {
            for _ in 0..200 {
                if count(&server, is_invitation) > 0 {
                    meet_bob(&client).await;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
        let (result, ()) = tokio::join!(sharing, asking);
        assert!(
            matches!(&result, Err(failed) if matches!(failed.doubt, Some(Doubt::Changed(_)))),
            "{result:?}"
        );
        assert_eq!(count(&server, is_to_device), 0);
    }

    /// With the stores the app has, and with a device that Alice talks to already: then
    /// the SDK has no key to ask the server for between the new identity and the sending.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_identity_on_a_known_device_stops_the_past_too() {
        let bobs = Bobs::on_one_device(2).await;
        let answering = bobs.clone();
        let state = vec![encryption(), visibility("shared")];
        let server = server_of_alice(state, None, move |request| answering.answer(request)).await;
        let (paths, client, _crypto) =
            crate::matrix::session::test_profile(&server.url, "invite-known-device").await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        have_a_past(&client, &room).await;
        meet_bob(&client).await;
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
        let is_claim = |request: &Request| request.path.ends_with("/keys/claim");
        assert_eq!(count(&server, is_claim), 1);
        assert_eq!(count(&server, is_to_device), 1);
        bobs.next_on_upload.store(true, Ordering::SeqCst);
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert!(
            matches!(&result, Err(failed) if matches!(failed.doubt, Some(Doubt::Changed(_)))),
            "{result:?}"
        );
        assert_eq!(count(&server, is_to_device), 1);
        let told = result.unwrap_err().doubt;
        let result = invite(
            &client,
            ROOM,
            BOB,
            Asked::Invite,
            true,
            told.as_ref(),
            BUDGET,
        )
        .await;
        assert_eq!(result, Ok(PastShared::Given));
        assert_eq!(count(&server, is_to_device), 2);
        assert_eq!(count(&server, is_claim), 1);
        drop(room);
        assert!(crate::matrix::session::test_profile_closes(client, &paths).await);
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_identity_that_cannot_be_checked_in_time_is_told_as_that_and_not_as_a_change() {
        let (server, client, room, bobs) = alice_who_met_bob(2).await;
        bobs.quiet.store(usize::MAX, Ordering::SeqCst);
        let short = Duration::from_millis(300);
        let failed = tokio::time::timeout(
            Duration::from_secs(5),
            invite(&client, ROOM, BOB, Asked::Invite, true, None, short),
        )
        .await
        .expect("it waited on")
        .unwrap_err();
        assert_eq!(failed.doubt, Some(Doubt::Unchecked));
        assert_eq!(
            failed.text,
            "Identity not checked. Past messages are not shared unless you turn sharing on. Not \
             invited yet."
        );
        assert_nothing_sent(&server);
        // The user said to go on, and by now the server tells of a change: that is more than
        // they were told.
        bobs.quiet.store(0, Ordering::SeqCst);
        bobs.now_has(1);
        let told = Some(&Doubt::Unchecked);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, told, BUDGET)
            .await
            .unwrap_err();
        assert!(matches!(failed.doubt, Some(Doubt::Changed(_))));
        assert_nothing_sent(&server);
        // Known now, a server that goes quiet does not make it less.
        bobs.quiet.store(usize::MAX, Ordering::SeqCst);
        let bob = <&UserId>::try_from(BOB).unwrap();
        assert_eq!(
            standing(&room, &Door::default(), bob, short).await.doubt,
            failed.doubt
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sharing_goes_on_with_someone_who_could_not_be_checked_if_the_user_says_so() {
        let (server, client, _room, bobs) = alice_who_met_bob(1).await;
        let short = Duration::from_millis(300);
        // The worker's own question gets no answer, whichever way it goes on; the SDK's does.
        bobs.quiet.store(1, Ordering::SeqCst);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, short)
            .await
            .unwrap_err();
        assert_eq!(failed.doubt, Some(Doubt::Unchecked));
        assert_nothing_sent(&server);
        bobs.quiet.store(1, Ordering::SeqCst);
        let told = failed.doubt.as_ref();
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, told, short).await;
        assert_eq!(result, Ok(PastShared::Given));
        assert_eq!(bobs.quiet.load(Ordering::SeqCst), 0);
        assert_eq!(count(&server, is_to_device), 1);
    }

    /// There is nothing to compare: no question to the server, and none to the user.
    #[tokio::test(flavor = "multi_thread")]
    async fn somebody_never_met_is_invited_with_the_past_as_ever() {
        let bobs = Bobs::new(1).await;
        let answering = bobs.clone();
        let (server, client, room) =
            alice_with_a_past(None, move |request| answering.answer(request)).await;
        assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
        assert_eq!(count(&server, is_asking_for_bob), 0);
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
        assert_eq!(count(&server, is_to_device), 1);
    }

    /// The SDK would send them nothing, and say so only after the file went up.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_who_was_verified_and_is_no_longer_gets_nothing_whatever_the_user_says() {
        let bobs = Bobs::new(2).await;
        let signed = Arc::new(std::sync::Mutex::new(None::<Value>));
        let (answering, signing) = (bobs.clone(), signed.clone());
        let (server, client, room) = alice_with_a_past(None, move |request| {
            if request.path.ends_with("/keys/signatures/upload") && request.body.contains(BOB) {
                let body: Value = serde_json::from_str(&request.body).unwrap();
                let key = body[BOB].as_object().unwrap().values().next().unwrap();
                *signing.lock().unwrap() = Some(key["signatures"][fake::ME].clone());
                return Some(Reply::Json("{}".into()));
            }
            // The first identity comes with Alice's signature, once she has given it.
            if is_asking_for_bob(request) && answering.at.load(Ordering::SeqCst) == 0 {
                let mut query = answering.keys[0].query.clone();
                if let Some(signature) = &*signing.lock().unwrap() {
                    query["master_keys"][BOB]["signatures"][fake::ME] = signature.clone();
                }
                return Some(Reply::Json(query.to_string()));
            }
            answering.answer(request)
        })
        .await;
        meet_bob(&client).await;
        let bob = <&UserId>::try_from(BOB).unwrap();
        let encryption = client.encryption();
        let identity = encryption.get_user_identity(bob).await.unwrap().unwrap();
        identity.verify().await.unwrap();
        let identity = crate::matrix::direct::identity_now(&client, bob)
            .await
            .unwrap();
        assert!(identity.unwrap().is_verified());
        assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
        bobs.now_has(1);
        assert_eq!(
            doubt(&room, &Door::default(), BOB).await,
            Some(Doubt::NoLongerVerified)
        );
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
            .await
            .unwrap_err();
        assert_eq!(failed.doubt, Some(Doubt::NoLongerVerified));
        assert_eq!(
            failed.text,
            "No longer verified. Their identity or yours changed: verify them again, or withdraw \
             the verification in their User info, to share past messages. Not invited yet."
        );
        assert_nothing_sent(&server);
        // Why the popup offers no switch for them.
        let told = Some(&Doubt::NoLongerVerified);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, told, BUDGET)
            .await
            .unwrap_err();
        assert!(failed.text.contains("Verify them again"), "{}", failed.text);
        assert_eq!(count(&server, is_to_device), 0);
        assert_eq!(count(&server, is_invitation), 0);
        // One of the two ways out that are named: the identity they have now is taken as it
        // is, without being verified.
        let identity = encryption.get_user_identity(bob).await.unwrap().unwrap();
        identity.withdraw_verification().await.unwrap();
        assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::Given));
    }

    #[test]
    fn an_error_that_no_request_made_is_of_the_sharing() {
        let olm = |err| matrix_sdk::Error::OlmError(Box::new(err));
        let changed = olm(OlmError::SessionRecipientCollectionError(
            SessionRecipientCollectionError::VerifiedUserChangedIdentity(vec![
                BOB.try_into().unwrap(),
            ]),
        ));
        let user = <&UserId>::try_from(BOB).unwrap();
        let told = |err| not_shared(Asked::Invite, user, err, Invitation::None, None);
        for err in [&changed, &matrix_sdk::Error::NoOlmMachine] {
            assert_eq!(stopped_at(err), Stopped::Before);
            assert!(!may_be_done(err));
            assert!(told(err).sharing);
        }
        assert_eq!(
            told(&changed).text,
            "Not invited. Past messages could not be shared: their identity or yours changed since \
             you verified them. Verify them again or withdraw the verification in their User info, \
             or turn sharing off."
        );
    }

    #[test]
    fn the_debug_output_of_a_failed_invitation_holds_no_text() {
        let failed = InviteFailed {
            text: "Not invited. words of the server".into(),
            look: false,
            sharing: true,
            doubt: None,
            to_be_read: false,
        };
        assert_eq!(format!("{failed:?}"), "InviteFailed(sharing: true)");
        // Nor the key that tells one identity from another.
        let failed = InviteFailed::doubtful(
            Doubt::Changed(IdentityKey("bobs key".into())),
            Invitation::Unknown,
            Asked::Accept,
            <&UserId>::try_from(BOB).unwrap(),
        );
        assert_eq!(
            format!("{failed:?}"),
            "InviteFailed(sharing: true, Changed(IdentityKey))"
        );
    }

    /// An invitation to a direct chat, on a server that lets us in and then refuses the note
    /// that it is one.
    async fn invited_to_a_chat(join: Option<(u16, &'static str)>) -> (fake::Server, Client, Room) {
        let stripped = |kind: &str, key: &str, content: Value| json!({ "type": kind, "state_key": key, "sender": BOB, "content": content });
        let server = fake::Server::answering(
            json!({ "invite": { ROOM: { "invite_state": { "events": [
                stripped("m.room.create", "", json!({ "creator": BOB, "room_version": "10" })),
                stripped("m.room.member", BOB, json!({ "membership": "join" })),
                stripped(
                    "m.room.member",
                    fake::ME,
                    json!({ "membership": "invite", "is_direct": true }),
                ),
            ] } } } }),
            Box::new(move |request| {
                if request.method == "PUT" && request.path.contains("/account_data/") {
                    return Some(error(400, "M_UNKNOWN"));
                }
                if is_members(request) {
                    return Some(Reply::Json(json!({ "chunk": [] }).to_string()));
                }
                (request.method == "POST" && request.path.contains("/join")).then(|| match join {
                    Some((status, errcode)) => error(status, errcode),
                    None => Reply::Json(json!({ "room_id": ROOM }).to_string()),
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        assert_eq!(room.state(), RoomState::Invited);
        (server, client, room)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_accepted_is_no_failure_when_only_what_follows_fails() {
        let (server, _client, room) = invited_to_a_chat(None).await;
        let direct = DirectChats::default();
        assert!(matches!(join(&room, &direct).await, Ok(Ok(()))));
        assert_eq!(room.state(), RoomState::Joined);
        // What followed did fail: else this test shows nothing.
        assert!(
            count(&server, |r| r.method == "PUT"
                && r.path.contains("/account_data/"))
                > 0
        );
        // The same by the room's address.
        let (_server, client, _room) = invited_to_a_chat(None).await;
        let left = crate::matrix::left::LeftRooms::default();
        assert_eq!(
            crate::matrix::manage::join(&client, &left, &direct, ROOM, &[])
                .await
                .map_err(crate::matrix::manage::Failed::could_not),
            Ok(ROOM.to_owned())
        );
        // One that is refused is a failure as before.
        let (_server, _client, room) = invited_to_a_chat(Some((403, "M_FORBIDDEN"))).await;
        assert!(matches!(join(&room, &direct).await, Ok(Err(_))));
    }

    /// The SDK has a room among the invitations before it can say who invited. Nobody gets in in
    /// between, by the invitation or by the room's address: the keys to past messages are taken from
    /// whoever invited, if that is known by then.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_is_accepted_once_it_says_who_it_is_from() {
        for by_address in [false, true] {
            let syncs = AtomicUsize::new(0);
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    if request.path.ends_with("/sync") {
                        let sync = syncs.fetch_add(1, Ordering::SeqCst);
                        let mut invited = fake::invited(false);
                        let events = invited["invite_state"]["events"].as_array_mut().unwrap();
                        events.push(json!({
                            "type": "m.room.member", "state_key": BOB, "sender": BOB,
                            "content": { "membership": "join" },
                        }));
                        if sync == 0 {
                            events.retain(|event| event["state_key"] != fake::ME);
                        }
                        let rooms = json!({ "invite": { ROOM: invited } });
                        let news = json!({ "next_batch": format!("s{sync}"), "rooms": rooms });
                        return Some(Reply::Json(news.to_string()));
                    }
                    (request.method == "POST" && request.path.contains("/join"))
                        .then(|| Reply::Json(json!({ "room_id": ROOM }).to_string()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
            assert_eq!(room.state(), RoomState::Invited);
            assert!(invited::read_one(&room).await.is_none());

            let direct = DirectChats::default();
            let accept = async {
                if by_address {
                    let left = crate::matrix::left::LeftRooms::default();
                    let joined = crate::matrix::manage::join(&client, &left, &direct, ROOM, &[]);
                    assert!(joined.await.is_ok());
                } else {
                    assert!(matches!(join(&room, &direct).await, Ok(Ok(()))));
                }
            };
            let hear = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let asked = count(&server, |r| r.path.contains("/join"));
                assert_eq!(asked, 0, "by address: {by_address}");
                client.sync_once(Default::default()).await.unwrap();
            };
            tokio::join!(accept, hear);
            assert_eq!(room.state(), RoomState::Joined);
            let from = client.get_pending_key_bundle_details_for_room(room.room_id());
            assert!(from.await.unwrap().is_some(), "by address: {by_address}");
        }
    }

    /// An invitation that never says who it is from is waited for only so long.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_that_cannot_be_read_holds_nobody_up_for_long() {
        let mut nameless = fake::invited(false);
        let events = nameless["invite_state"]["events"].as_array_mut().unwrap();
        events.retain(|event| event["state_key"] != fake::ME);
        let server = fake::Server::start(json!({ "invite": { ROOM: nameless } })).await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        assert!(invited::read_one(&room).await.is_none());
        let wait = invited::readable(&room, Duration::from_millis(50));
        let long = Duration::from_secs(20);
        assert!(tokio::time::timeout(long, wait).await.is_ok());
    }
}
