//! A request of ours: to all other devices of the account, to one of them, or to another person.
//! Nobody is asked in a chat that they have not joined, since the request would be read by no one;
//! they are invited (once more, if they left) and waited for, and the wait can be cancelled. A
//! request that could not be sent can be tried again.

use std::future::{Future, pending};
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::pin_mut;
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::encryption::verification::{VerificationRequest, VerificationRequestState};
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::{DeviceId, UserId};
use matrix_sdk::{Client, Room};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::hurry::HURRY;
use super::super::own_identity::own_identity_verified;
use super::super::status::{own_devices, recovery_here};
use super::super::{Answer, VerifyStage, could_not};
use super::{Flow, Target, device_label};
use crate::logsafe::Why;
use crate::matrix::direct::{Door, Unsaid};
use crate::matrix::on_server::{self, NoState};
use crate::matrix::own_lists::NotChanged;
use crate::matrix::{RecoveryStatus, requests};
use crate::rt;
use crate::time::Instant;

/// Shown where another person was to be verified by a device that is not verified itself:
/// they are verified by the account's identity, which this device has to know for sure.
pub const THIS_DEVICE_FIRST: &str = "This device is not verified, so it cannot verify other \
                                     people yet. Verify it first (Settings → Encryption).";

impl Flow {
    /// Sends our request: to the one device this verification is meant for, to all of the
    /// user's other devices, or to another person.
    pub(super) async fn request(
        &mut self,
        client: &Client,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Result<VerificationRequest, String> {
        match &self.target {
            Target::Device(device) => {
                let (request, label) = request_device(client, device).await?;
                self.peer = label;
                Ok(request)
            }
            Target::User(user_id) => {
                let user_id = user_id.clone();
                self.request_user(client, &user_id, answers).await
            }
            Target::Own => request_own(client).await,
        }
    }

    /// Sends a verification request to another person, in the direct chat with them.
    ///
    /// Only once they are in it. The SDK would ask in the very moment it made the chat, and
    /// a request from before someone joined is history to them: no client answers it.
    async fn request_user(
        &mut self,
        client: &Client,
        user_id: &UserId,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Result<VerificationRequest, String> {
        // Only where that is known: while the store does not say, it may be all right.
        if own_identity_verified(client).await == Some(false) {
            return Err(THIS_DEVICE_FIRST.to_owned());
        }
        // Before anybody is invited: whether there is something to verify at all.
        let mut identity =
            unless_cancelled(answers, identity_of(client, &self.door, user_id)).await??;
        let (chat, made) = match client.get_dm_room(user_id) {
            Some(chat) => (chat, false),
            // Encrypted, marked as direct, and the other person is invited. Not given up
            // halfway when the user cancels: the chat would be there without its mark. The
            // popup is closed by then, and nothing more is done.
            None => {
                let start = self.direct_chats.start(client, user_id);
                match rt::timeout(crate::matrix::manage::STEPS, start).await {
                    Ok(Ok(chat)) => (chat, true),
                    Ok(Err(NotChanged::NotTaken(err))) => {
                        return Err(could_not("start a chat with them", &err));
                    }
                    Ok(Err(not)) => return Err(not.failed("start a chat with them").could_not()),
                    Err(_) => return Err("Starting a chat with them timed out".to_owned()),
                }
            }
        };
        if self
            .wait_for_join(client, &chat, user_id, made, answers)
            .await?
        {
            // Some time went by: they may have logged in only now.
            identity =
                unless_cancelled(answers, identity_of(client, &self.door, user_id)).await??;
        }
        unless_cancelled(answers, know_member(&chat, user_id, &self.door)).await?;
        self.show(VerifyStage::Waiting);
        // (If the chat was forgotten or unmarked meanwhile, the SDK starts another, without its
        // turn in `direct_chats`, but in the list that the server has.)
        self.door
            .check_live(&chat)
            .map_err(|blocked| format!("Could not {ASK}: {blocked}"))?;
        let methods = vec![VerificationMethod::SasV1];
        // (The SDK looks once more who is in the chat, and loads the list if it is not whole.)
        let asking = identity.request_verification_with_methods(methods);
        let asking = self.door.send(crate::matrix::manage::STEPS, asking);
        match self.door.while_a_list_comes(&chat, asking).await {
            Ok(asked) => asked.map_err(|err| could_not(ASK, &err)),
            Err(given_up) => Err(given_up.in_words("the verification request was sent")),
        }
    }

    /// Waits until `user_id` is in `chat`, inviting them if they are not (`invited`: they
    /// have just been). Whether there was anything to wait for.
    async fn wait_for_join(
        &mut self,
        client: &Client,
        chat: &Room,
        user_id: &UserId,
        mut invited: bool,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Result<bool, String> {
        // Before the first look, so no news is missed.
        let mut news = chat.subscribe_to_updates();
        let began = Instant::now();
        let mut waited = false;
        while began.elapsed() < JOIN_WITHIN {
            // What is known of up to here is not news after the question.
            while news.try_recv().is_ok() {}
            match unless_cancelled(answers, membership(chat, user_id)).await? {
                // (The SDK has to know the chat as the one with them, which the sync tells
                // it: it would make a second one.)
                Ok(Some(MembershipState::Join)) => {
                    if client.get_dm_room(user_id).is_some() {
                        return Ok(waited);
                    }
                }
                Ok(Some(MembershipState::Invite)) => invited = true,
                Ok(Some(_)) if invited => {
                    return Err(format!(
                        "{} did not accept the invitation to your chat",
                        self.peer
                    ));
                }
                // The server does not show the invitation yet: a second one would be refused.
                Ok(None) if invited => {}
                // They left the chat, or it is an old one they never were in.
                Ok(_) => {
                    unless_cancelled(answers, crate::matrix::invite::invite_alone(chat, user_id))
                        .await?
                        .map_err(|err| could_not("invite them to your chat", &err))?;
                    invited = true;
                }
                // It may answer the next time.
                Err(why) => tracing::debug!(
                    %why,
                    "could not tell whether someone to verify is in the chat"
                ),
            }
            waited = true;
            self.show(VerifyStage::Invited);
            // Until something happens in the chat, and now and then without that. Never
            // more than one question a second.
            let told = async {
                if matches!(news.recv().await, Err(RecvError::Closed)) {
                    pending::<()>().await;
                }
            };
            let pause = async {
                rt::sleep(JOIN_AT_MOST_EVERY).await;
                tokio::select! {
                    () = told => {}
                    () = rt::sleep(JOIN_LOOK_AGAIN) => {}
                }
            };
            unless_cancelled(answers, pause).await?;
        }
        Err(format!(
            "{} has not accepted the invitation to your chat yet. Verify them once they are in it.",
            self.peer
        ))
    }

    /// Withdraws our unanswered request and sends a new one. The SDK cancels both
    /// requests if a new one starts while the old one is still open, so the old one is
    /// cancelled (which the SDK records at once, before sending) before asking again.
    pub(super) async fn retry(
        &mut self,
        client: &Client,
        request: &VerificationRequest,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Option<VerificationRequest> {
        let unanswered = request.we_started()
            && matches!(request.state(), VerificationRequestState::Created { .. });
        if !unanswered {
            return None;
        }
        if let Err(err) = request.cancel().await {
            // The SDK has marked it cancelled all the same; only the other devices may
            // keep showing it until it times out.
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not withdraw a verification request");
        }
        debug_assert!(request.is_cancelled());
        match self.request(client, answers).await {
            Ok(new) => Some(new),
            Err(reason) => {
                self.not_sent(client, reason).await;
                None
            }
        }
    }

    /// Our request did not come about, for `reason`. One to our own devices that could not be
    /// sent is open in the SDK (0.21) all the same, which would take the next one for a second
    /// one at the same time and end both. So it is cancelled before this is over, and the
    /// other devices are told as far as that is possible: it may have reached them, and only
    /// the server's answer was lost.
    pub(super) async fn not_sent(&mut self, client: &Client, reason: String) {
        let mut open = Vec::new();
        if let (Some(own), Target::Own | Target::Device(_)) = (client.user_id(), &self.target) {
            let encryption = client.encryption();
            for flow in self.crypto.asked(own).await {
                open.extend(encryption.get_verification_request(own, &flow).await);
            }
        }
        let cancelling = open.iter().map(VerificationRequest::cancel);
        let telling = rt::timeout(HURRY, futures::future::join_all(cancelling));
        pin_mut!(telling);
        // The SDK marks them as cancelled at the first step, before it sends anything.
        let told = tokio::select! {
            biased;
            _ = &mut telling => true,
            () = std::future::ready(()) => false,
        };
        if !told {
            self.withdrawing.store(true, Ordering::SeqCst);
        }
        self.show(VerifyStage::Cancelled { reason });
        if !told {
            let _ = telling.await;
            self.withdrawing.store(false, Ordering::SeqCst);
        }
    }
}

/// Sends a verification request to all of the user's other devices.
async fn request_own(client: &Client) -> Result<VerificationRequest, String> {
    let encryption = client.encryption();
    let user_id = client
        .user_id()
        .ok_or_else(|| "Not logged in".to_owned())?
        .to_owned();
    let identity = encryption
        .get_user_identity(&user_id)
        .await
        .map_err(|err| could_not("read the encryption store", &err))?
        .ok_or_else(|| {
            "Your account has no cross-signing keys yet, so there is nothing to verify against"
                .to_owned()
        })?;
    if !own_devices(client).await.1 {
        let recovery = recovery_here(client).await;
        return Err(if recovery == RecoveryStatus::NeedsKey {
            "None of your other devices can verify this one. Use your recovery key instead."
        } else {
            "None of your other devices can verify this one, and there is no recovery key \
             to enter."
        }
        .to_owned());
    }
    identity
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .map_err(|err| could_not("send the request", &err))
}

/// What another device of the user's is called, as far as this one knows it.
pub(super) async fn name_of(client: &Client, device_id: &DeviceId) -> Option<String> {
    let encryption = client.encryption();
    let device = encryption.get_device(client.user_id()?, device_id).await;
    let device = device.ok()??;
    Some(device_label(device.display_name(), device_id))
}

/// Sends a verification request to one of the user's devices. Returns it with a name
/// for that device.
async fn request_device(
    client: &Client,
    device_id: &DeviceId,
) -> Result<(VerificationRequest, String), String> {
    let user_id = client
        .user_id()
        .ok_or_else(|| "Not logged in".to_owned())?
        .to_owned();
    if client.device_id() == Some(device_id) {
        return Err("That is this device".to_owned());
    }
    let device = client
        .encryption()
        .get_device(&user_id, device_id)
        .await
        .map_err(|err| could_not("read the encryption store", &err))?
        .ok_or_else(|| {
            "That session has no encryption keys (or they are not known here yet), so it \
             cannot be verified"
                .to_owned()
        })?;
    let label = device_label(device.display_name(), device_id);
    let request = device
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .map_err(|err| could_not("send the request", &err))?;
    Ok((request, label))
}

/// How long someone has to accept the invitation to the chat they are to be verified in: as
/// long as the SDK waits for the answer to a request.
const JOIN_WITHIN: Duration = Duration::from_secs(10 * 60);
/// How often the server is asked whether they did while there is no news of the chat, and
/// how often at most when there is.
const JOIN_LOOK_AGAIN: Duration = Duration::from_secs(10);
const JOIN_AT_MOST_EVERY: Duration = Duration::from_secs(1);
/// Before each look at who is in a chat ([`know_member`]): a server may take a moment to
/// list somebody it was just told to invite.
const KNOW_MEMBER_PAUSES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_secs(1),
];

/// `work`'s output, or the reason to end as soon as the user cancels: `work` does not even
/// begin if they already have. (No other answer means anything before the request is out.)
pub(super) async fn unless_cancelled<T>(
    answers: &mut UnboundedReceiver<Answer>,
    work: impl Future<Output = T>,
) -> Result<T, String> {
    pin_mut!(work);
    loop {
        tokio::select! {
            biased;
            answer = answers.recv() => {
                if matches!(answer, None | Some(Answer::Cancel | Answer::Leave)) {
                    return Err("You cancelled the verification".to_owned());
                }
            }
            done = &mut work => return Ok(done),
        }
    }
}

/// What the user wanted, for the words of why it came to nothing.
const ASK: &str = "send the verification request";

/// The cryptographic identity of another person as their server has it now, and with it
/// their devices: the SDK drops the answer of a device it does not know without a word.
pub(in crate::matrix) async fn identity_of(
    client: &Client,
    door: &Door,
    user_id: &UserId,
) -> Result<UserIdentity, String> {
    let asking = door.ask_for_identity(client, user_id, Duration::from_secs(15));
    let identity = asking.await.map_err(|unsaid| match unsaid {
        Unsaid::Blocked(blocked) => format!("Could not {ASK}: {blocked}"),
        Unsaid::Late => "Looking up that user's encryption keys timed out.".to_owned(),
        Unsaid::Failed(err) => could_not("fetch that user's encryption keys", &err),
    })?;
    identity.ok_or_else(|| {
        "That user has no encryption keys yet, so there is nothing to verify.".to_owned()
    })
}

/// How `user_id` stands to `room`, as the server has it now; `None` if they never had to do
/// with it.
async fn membership(room: &Room, user_id: &UserId) -> Result<Option<MembershipState>, Why> {
    match on_server::member(room, user_id, requests::STEP).await {
        Ok(content) => match content.deserialize() {
            Ok(content) => Ok(Some(content.membership)),
            Err(err) => Err(crate::logsafe::kind(&err)),
        },
        Err(NoState::NotThere(_)) => Ok(None),
        Err(no) => Err(no.why()),
    }
}

/// Has the SDK fetch who is in `room` until it knows `user_id` to be.
///
/// It gives the key of a message to the members it knows. Of a room just made it may know
/// too few and take them for all: the server tells of the room before everybody is invited,
/// and a list fetched in that moment counts as the whole one. The person missing in it could
/// read nothing sent there, and would be invited a second time, which the server refuses.
pub(in crate::matrix) async fn know_member(room: &Room, user_id: &UserId, door: &Door) {
    let known = rt::timeout(requests::STEP, async {
        for pause in KNOW_MEMBER_PAUSES {
            rt::sleep(pause).await;
            room.mark_members_missing();
            if let Err(unsaid) = door.load_members(room, requests::STEP).await {
                tracing::warn!(
                    why = %unsaid.why(),
                    "could not fetch the members of a direct chat"
                );
                // Nobody asks behind the write fence, however long this would wait.
                if matches!(unsaid, Unsaid::Blocked(_)) {
                    return false;
                }
            }
            if let Ok(Some(member)) = room.get_member_no_sync(user_id).await
                && matches!(
                    member.membership(),
                    MembershipState::Join | MembershipState::Invite
                )
            {
                return true;
            }
        }
        false
    })
    .await;
    if known.is_err() {
        tracing::warn!(
            why = %crate::logsafe::TIMED_OUT,
            "could not fetch the members of a direct chat"
        );
    }
    if !matches!(known, Ok(true)) {
        // Whoever sends next asks once more.
        room.mark_members_missing();
    }
}

#[cfg(test)]
mod tests;
