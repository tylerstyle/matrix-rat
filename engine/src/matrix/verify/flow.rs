//! One verification from its request to its end, in a task of its own ([`Flow`]).
//! [`Verifier::launch`] starts it, for a request that came or for one of ours. It follows what the
//! SDK says of the request, tells the app each stage, and takes the user's answers.
//!
//! | File | Holds |
//! |---|---|
//! | `flow/asking.rs` | a request of ours: whom it goes to, and somebody who has to join the chat first |
//! | `flow/comparing.rs` | the comparison of the emoji, and what counts once both have confirmed |

pub(super) mod asking;
mod comparing;

use std::future::{Future, pending};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::{StreamExt, pin_mut};
use matrix_sdk::encryption::verification::{
    SasVerification, Verification, VerificationRequest, VerificationRequestState,
};
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId, OwnedUserId, UserId};
use matrix_sdk::{Client, SendOutsideWasm};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::elsewhere::Elsewhere;
use super::hurry::HURRY;
use super::signature::{Signature, needs_verifying, signed_at_last};
#[cfg(not(test))]
use super::signing_keys::KEY_WAIT;
use super::signing_keys::await_signing_keys;
use super::{AbortOnDrop, Answer, Running, Verifier, VerifyStage, VerifyUpdate, could_not};
use crate::matrix::MatrixEvent;
use crate::matrix::answer::{Listener as _, caught};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::own_lists::DirectChats;
use crate::rt::{self, JoinHandle};
use crate::text::sanitize_line;
use asking::{name_of, unless_cancelled};
use comparing::{LOOK_AGAIN, SasStream};

/// The other side of a verification that all of the user's other devices are asked for.
const OTHER_DEVICES: &str = "your other devices";

impl Verifier {
    /// Runs a verification: an incoming `request`, or a new request to whom `target`
    /// says (for an incoming one it says nothing). Only called when no other one runs.
    pub(super) fn launch(&mut self, request: Option<VerificationRequest>, target: Target) {
        let wait_for = if let Some(old) = self.running.take() {
            if old.withdrawing.load(Ordering::SeqCst) {
                // `not_sent` is still withdrawing the previous failed request (bounded by
                // `HURRY`): let the next flow wait for it instead of aborting the cancel.
                Some(AbortOnDrop(old.task))
            } else {
                // Over already; at most still waiting for its signature or keys to show up.
                old.task.abort();
                None
            }
        } else {
            None
        };
        self.next_flow += 1;
        let (answers, answer_rx) = unbounded_channel();
        let finished = Arc::new(AtomicBool::new(false));
        let awaits_keys = Arc::new(AtomicBool::new(false));
        let withdrawing = Arc::new(AtomicBool::new(false));
        let (peer, own, this_device) = match &target {
            Target::User(user_id) => (sanitize_line(user_id.as_str()), false, false),
            // Until the request is made and the device's name is known.
            Target::Device(device) => (sanitize_line(device.as_str()), true, true),
            Target::Own => (OTHER_DEVICES.to_owned(), true, true),
        };
        let flow_id = self.next_flow;
        let peer_fail = peer.clone();
        let flow = Flow {
            id: flow_id,
            events: self.events.clone(),
            refresh: self.refresh.clone(),
            hurry: self.hurry.clone(),
            finished: finished.clone(),
            awaits_keys: awaits_keys.clone(),
            withdrawing: withdrawing.clone(),
            wait_for,
            peer,
            target,
            own,
            this_device,
            peer_verified: false,
            crypto: self.crypto.clone(),
            elsewhere: self.elsewhere.clone(),
            direct_chats: self.direct_chats.clone(),
            door: self.door.clone(),
            early: None,
            begins: false,
            said_no: false,
            last: None,
            #[cfg(test)]
            key_wait: self.key_wait,
        };
        let client = self.client.clone();
        let task = spawn_guarded_flow(
            flow_id,
            peer_fail,
            own,
            this_device,
            self.events.clone(),
            finished.clone(),
            flow.run(client, request, answer_rx),
        );
        self.running = Some(Running {
            flow: flow_id,
            answers,
            finished,
            awaits_keys,
            withdrawing,
            task,
        });
    }

    #[cfg(test)]
    pub(super) fn launch_for_test(
        &mut self,
        work: impl std::future::Future<Output = ()> + SendOutsideWasm + 'static,
    ) -> u64 {
        if let Some(old) = self.running.take() {
            old.task.abort();
        }
        self.next_flow += 1;
        let flow_id = self.next_flow;
        let (answers, _answer_rx) = unbounded_channel();
        let finished = Arc::new(AtomicBool::new(false));
        let awaits_keys = Arc::new(AtomicBool::new(false));
        let withdrawing = Arc::new(AtomicBool::new(false));
        let task = spawn_guarded_flow(
            flow_id,
            "peer".to_owned(),
            true,
            true,
            self.events.clone(),
            finished.clone(),
            work,
        );
        self.running = Some(Running {
            flow: flow_id,
            answers,
            finished,
            awaits_keys,
            withdrawing,
            task,
        });
        flow_id
    }
}

/// Runs the verification `flow_id` in a task of its own. It tells its stages itself; if it
/// panics before the last one, that it is over is told here. `finished` says so in every case, also
/// after an abort: with it the next verification may begin ([`Verifier::busy`]).
fn spawn_guarded_flow(
    flow_id: u64,
    peer: String,
    own: bool,
    this_device: bool,
    events: crate::matrix::MatrixEventTx,
    finished: Arc<AtomicBool>,
    work: impl Future<Output = ()> + SendOutsideWasm + 'static,
) -> JoinHandle<()> {
    let finished_drop = Arc::clone(&finished);
    rt::spawn(async move {
        let _mark_done = crate::reply_guard::ReplyOnDrop::new(move || {
            finished_drop.store(true, Ordering::SeqCst);
        });
        let stopped = MatrixEvent::Verification(VerifyUpdate {
            flow: flow_id,
            peer,
            own,
            one_device: false,
            this_device,
            peer_verified: false,
            stage: VerifyStage::Cancelled {
                reason: "Verification failed unexpectedly.".to_owned(),
            },
        });
        let whole = async {
            work.await;
            true
        };
        let ended = caught("verify::flow", false, whole).await;
        // (`finished` already: the last stage was told, and stays the last one.)
        if !ended && !finished.swap(true, Ordering::SeqCst) {
            events.tell(stopped);
        }
    })
}

/// Our device begins the comparison by itself this long after the other one's yes. That one
/// may have begun, too, and then its beginning comes with the same news and counts.
pub(super) const BEGIN_AFTER: Duration = Duration::from_millis(250);

/// Begins the emoji comparison, unless the other side has, or the request is over: the SDK
/// (0.21) takes a second beginning from here for another verification at the same time, and
/// ends both.
pub(super) async fn begin(request: &VerificationRequest) -> matrix_sdk::Result<()> {
    if matches!(request.state(), VerificationRequestState::Ready { .. }) {
        request.start_sas().await?;
    }
    Ok(())
}

/// One verification, from request to result. Runs on its own task.
struct Flow {
    id: u64,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    /// Has the SDK send what it queued; see [`send_queued`](super::hurry::send_queued).
    hurry: Arc<Notify>,
    finished: Arc<AtomicBool>,
    /// While it waits for the signing keys ([`await_signing_keys`]).
    awaits_keys: Arc<AtomicBool>,
    /// While `not_sent` is still sending the withdrawal of a failed request.
    withdrawing: Arc<AtomicBool>,
    /// An earlier flow still withdrawing its failed own-device request.
    wait_for: Option<AbortOnDrop>,
    peer: String,
    target: Target,
    own: bool,
    this_device: bool,
    /// This device trusts the other side's device already.
    peer_verified: bool,
    crypto: CryptoHandle,
    /// The requests that another device of ours has answered.
    elsewhere: Arc<Elsewhere>,
    direct_chats: DirectChats,
    door: Door,
    /// The other side was done before the comparison was over here: how often it was
    /// looked at since our own confirmation.
    early: Option<u32>,
    /// Ours was the request, the other side said yes, and the comparison is to begin.
    begins: bool,
    /// The user ended it here.
    said_no: bool,
    /// The stage last sent to the UI.
    last: Option<VerifyStage>,
    /// Schedule used by [`await_signing_keys`].
    #[cfg(test)]
    key_wait: &'static [(Duration, bool)],
}

/// Whom a request of ours goes to.
pub(super) enum Target {
    /// All of the user's other devices.
    Own,
    /// One of them.
    Device(OwnedDeviceId),
    /// Another person, in a direct chat.
    User(OwnedUserId),
}

/// What became of a verification request.
enum Ended {
    /// Done, cancelled, or abandoned by the worker.
    Over,
    /// The user asked again: here is the new request.
    Replaced(VerificationRequest),
}

impl Flow {
    fn show(&mut self, stage: VerifyStage) {
        if self.last.as_ref() == Some(&stage) {
            return;
        }
        if stage.is_final() {
            self.finished.store(true, Ordering::SeqCst);
            // Signatures and secrets change the status; look again.
            self.refresh.notify_one();
        }
        let _ = self.events.send(MatrixEvent::Verification(VerifyUpdate {
            flow: self.id,
            peer: self.peer.clone(),
            own: self.own,
            one_device: matches!(self.target, Target::Device(_)),
            this_device: self.this_device,
            peer_verified: self.peer_verified,
            stage: stage.clone(),
        }));
        self.last = Some(stage);
    }

    fn done(&self) -> bool {
        self.last.as_ref().is_some_and(VerifyStage::is_final)
    }

    fn fail(&mut self, what: &'static str, err: impl std::error::Error + 'static) {
        let told = could_not(what, &err);
        let _ = self.events.send(MatrixEvent::ActionFailed(told));
    }

    fn set_peer(
        &mut self,
        user_id: &UserId,
        own_user: &UserId,
        name: Option<&str>,
        device: &DeviceId,
    ) {
        self.own = user_id == own_user;
        self.peer = if self.own {
            device_label(name, device)
        } else {
            sanitize_line(user_id.as_str())
        };
    }

    async fn run(
        mut self,
        client: Client,
        request: Option<VerificationRequest>,
        mut answers: UnboundedReceiver<Answer>,
    ) {
        let mut request = match request {
            Some(request) => request,
            None => {
                // Who verifies whom, and whose name to say: before the first word is said.
                if !matches!(self.target, Target::User(_)) {
                    self.this_device = needs_verifying(&client).await;
                }
                if let Target::Device(device) = &self.target
                    && let Some(name) = name_of(&client, device).await
                {
                    self.peer = name;
                }
                self.show(match &self.target {
                    Target::User(user_id) if client.get_dm_room(user_id).is_none() => {
                        VerifyStage::Invited
                    }
                    Target::User(_) | Target::Device(_) | Target::Own => VerifyStage::Waiting,
                });
                if !matches!(self.target, Target::User(_))
                    && let Some(mut old) = self.wait_for.take()
                {
                    let waiting = rt::timeout(HURRY, &mut old.0);
                    if let Err(reason) = unless_cancelled(&mut answers, waiting).await {
                        // Keep the first request's withdrawal alive while this flow ends: if
                        // a third verification starts right after, `launch` hands this task
                        // on to wait for it instead of aborting the cancel mid-flight.
                        self.withdrawing.store(true, Ordering::SeqCst);
                        self.show(VerifyStage::Cancelled { reason });
                        let _ = rt::timeout(HURRY, &mut old.0).await;
                        self.withdrawing.store(false, Ordering::SeqCst);
                        return;
                    }
                }
                match self.request(&client, &mut answers).await {
                    Ok(request) => request,
                    Err(reason) => return self.not_sent(&client, reason).await,
                }
            }
        };
        if !request.is_self_verification() {
            self.own = false;
            self.peer = sanitize_line(request.other_user_id().as_str());
        }
        self.this_device = request.is_self_verification() && needs_verifying(&client).await;
        while let Ended::Replaced(new) = self.follow(&client, &request, &mut answers).await {
            request = new;
        }
        if self.last == Some(VerifyStage::Unsigned) {
            match signed_at_last(&client, &self.door).await {
                Signature::There => self.show(VerifyStage::Done),
                Signature::Unconfirmed => self.show(VerifyStage::Unconfirmed),
                Signature::Missing => {}
            }
        }
        if self.this_device && self.last == Some(VerifyStage::Done) {
            self.awaits_keys.store(true, Ordering::SeqCst);
            // (Also when a new verification or the end of the session stops this one.)
            let awaits_keys = self.awaits_keys.clone();
            let _over = crate::reply_guard::ReplyOnDrop::new(move || {
                awaits_keys.store(false, Ordering::SeqCst);
            });
            #[cfg(test)]
            let key_wait = self.key_wait;
            #[cfg(not(test))]
            let key_wait = &KEY_WAIT;
            await_signing_keys(
                &client,
                &self.crypto,
                &self.refresh,
                &self.hurry,
                &self.awaits_keys,
                key_wait,
            )
            .await;
        }
    }

    /// Follows one request until it ends, or the user replaces it.
    async fn follow(
        &mut self,
        client: &Client,
        request: &VerificationRequest,
        answers: &mut UnboundedReceiver<Answer>,
    ) -> Ended {
        let elsewhere = self.elsewhere.clone();
        // Subscribe before reading the current state, so no change is missed.
        let changes = request.changes();
        pin_mut!(changes);
        let mut sas: Option<SasVerification> = None;
        let mut sas_changes: Option<SasStream> = None;
        self.on_request(client, request, request.state(), &mut sas, &mut sas_changes)
            .await;

        while !self.done() {
            tokio::select! {
                state = changes.next() => match state {
                    Some(state) => self.on_request(client, request, state, &mut sas, &mut sas_changes).await,
                    None => break,
                },
                Some(state) = async {
                    match sas_changes.as_mut() {
                        Some(stream) => stream.next().await,
                        None => pending().await,
                    }
                } => {
                    if let Some(current) = sas.clone() {
                        self.on_sas(client, &current, state).await;
                    }
                }
                answer = answers.recv() => match answer {
                    Some(Answer::Retry) => {
                        if let Some(new) = self.retry(client, request, answers).await {
                            return Ended::Replaced(new);
                        }
                    }
                    Some(Answer::Leave) => {
                        if unanswered(request) {
                            self.crypto.leave(request.other_user_id(), request.flow_id()).await;
                        } else if !request.is_done() && !request.is_cancelled() {
                            self.answer(request, sas.as_ref(), Answer::Cancel).await;
                        }
                        break;
                    }
                    // The worker let go of this verification.
                    None => break,
                    Some(answer) => self.answer(request, sas.as_ref(), answer).await,
                },
                () = elsewhere.answered(request.flow_id()), if unanswered(request) => {
                    // First: what comes next may be another request of theirs.
                    self.crypto.leave(request.other_user_id(), request.flow_id()).await;
                    self.show(VerifyStage::Cancelled {
                        reason: ANSWERED_ELSEWHERE.to_owned(),
                    });
                }
                () = rt::sleep(BEGIN_AFTER), if self.begins => {
                    self.begins = false;
                    if let Err(err) = begin(request).await {
                        self.fail("start the emoji comparison", err);
                    }
                }
                () = rt::sleep(LOOK_AGAIN), if self.early.is_some() => {
                    if let Some(sas) = &sas {
                        self.catch_up(request, sas).await;
                    }
                }
            }
        }
        Ended::Over
    }

    async fn on_request(
        &mut self,
        client: &Client,
        request: &VerificationRequest,
        state: VerificationRequestState,
        sas: &mut Option<SasVerification>,
        sas_changes: &mut Option<SasStream>,
    ) {
        let own_user = request.own_user_id().to_owned();
        match state {
            VerificationRequestState::Created { .. } => self.show(VerifyStage::Waiting),
            VerificationRequestState::Requested {
                other_device_data, ..
            } => {
                self.set_peer(
                    other_device_data.user_id(),
                    &own_user,
                    other_device_data.display_name(),
                    other_device_data.device_id(),
                );
                self.show(VerifyStage::Requested);
            }
            VerificationRequestState::Ready {
                other_device_data, ..
            } => {
                self.set_peer(
                    other_device_data.user_id(),
                    &own_user,
                    other_device_data.display_name(),
                    other_device_data.device_id(),
                );
                if request.we_started() {
                    // Whoever asked begins the comparison, like Element X does.
                    self.show(VerifyStage::Starting);
                    self.begins = true;
                } else {
                    self.show(VerifyStage::Ready);
                }
            }
            VerificationRequestState::Transitioned { verification } => {
                if let Verification::SasV1(new) = verification {
                    self.compare(client, new, sas, sas_changes).await;
                } else {
                    // Only emoji comparison is offered, so this does not happen.
                    let _ = request.cancel().await;
                    self.show(VerifyStage::Cancelled {
                        reason: "The other device chose a method matrix-rat does not support"
                            .to_owned(),
                    });
                }
            }
            // Only the other side said so. Whether anything was verified, the comparison
            // knows: its news end this, and mostly come a moment later.
            VerificationRequestState::Done => {
                self.early = Some(0);
                if let Some(sas) = sas.as_ref() {
                    // `done` and `mac` may arrive in the same sync with `done` first:
                    // feed `done` back right away instead of waiting 250 ms so the verified
                    // device marks the new one trusted and hurries its signature upload.
                    self.catch_up(request, sas).await;
                    return;
                }
                // Of steps that come together only the last is told: the comparison may
                // have begun unseen.
                let begun = client
                    .encryption()
                    .get_verification(request.other_user_id(), request.flow_id())
                    .await;
                if let Some(Verification::SasV1(new)) = begun {
                    self.compare(client, new, sas, sas_changes).await;
                } else {
                    self.show(VerifyStage::Cancelled {
                        reason: "It ended without a comparison on this device, so nothing was \
                                 verified here"
                            .to_owned(),
                    });
                }
            }
            VerificationRequestState::Cancelled(info) => self.show(VerifyStage::Cancelled {
                reason: cancel_reason(info.cancel_code(), info.cancelled_by_us(), self.said_no),
            }),
        }
    }

    async fn answer(
        &mut self,
        request: &VerificationRequest,
        sas: Option<&SasVerification>,
        answer: Answer,
    ) {
        self.said_no |= matches!(answer, Answer::Cancel | Answer::Mismatch);
        let result = match (answer, sas) {
            (Answer::Accept, _) => request
                .accept_with_methods(vec![VerificationMethod::SasV1])
                .await
                .map_err(|e| ("accept the request", e)),
            (Answer::Start, None) => begin(request)
                .await
                .map_err(|e| ("start the emoji comparison", e)),
            (Answer::Start, Some(_)) => Ok(()),
            (Answer::Match, Some(sas)) => {
                let result = sas.confirm().await.map_err(|e| ("confirm", e));
                // Our confirmation has reached the server; now the other side's MAC
                // (if it has not confirmed yet) and its done are awaited. Only a flow
                // without a request is done as it confirms second; Done follows then.
                if result.is_ok() && !self.done() && !sas.is_done() && !sas.is_cancelled() {
                    self.show(VerifyStage::Confirmed);
                }
                result
            }
            (Answer::Mismatch, Some(sas)) => sas.mismatch().await.map_err(|e| ("cancel", e)),
            (Answer::Match | Answer::Mismatch, None) => Ok(()),
            // Handled by `follow`.
            (Answer::Retry | Answer::Leave, _) => Ok(()),
            (Answer::Cancel, sas) => {
                let result = match sas {
                    Some(sas) if !sas.is_done() => sas.cancel().await,
                    _ => request.cancel().await,
                };
                // The user has moved on: a failure to tell the other side is only
                // logged, not shown.
                if let Err(err) = result {
                    tracing::warn!(flow = self.id, why = %crate::logsafe::kind(&err), "could not send the cancellation");
                }
                Ok(())
            }
        };
        if let Err((what, err)) = result {
            self.fail(what, err);
        }
    }
}

fn device_label(name: Option<&str>, device: &DeviceId) -> String {
    // The id is the other side's to choose too: any string the server passes on.
    let device = sanitize_line(device.as_str());
    match name.map(sanitize_line).filter(|n| !n.trim().is_empty()) {
        Some(name) => format!("{name} ({device})"),
        None => device,
    }
}

/// Shown when a request is over here because it was answered on another device.
pub(super) const ANSWERED_ELSEWHERE: &str = "Another of your devices answered the request";

/// The request came from the other side, and this device has not answered it: it takes no part
/// in the verification.
fn unanswered(request: &VerificationRequest) -> bool {
    !request.we_started() && matches!(request.state(), VerificationRequestState::Requested { .. })
}

/// Shown when the SDK ended a request because there was another one with the same person or
/// between the same devices.
pub(super) const TWO_AT_ONCE: &str = "There were two requests at the same time, and they ended each other. \
                                      Ask again, on one side only.";

/// `said_no`: the user ended it here. If it was ended here and not by them, the SDK (0.21) did
/// that, as it does with two requests at once.
fn cancel_reason(code: &CancelCode, by_us: bool, said_no: bool) -> String {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma CancelCode")]
    match code {
        CancelCode::Timeout => "Timed out: nobody answered in time".to_owned(),
        CancelCode::User if !by_us => "The other side cancelled the verification".to_owned(),
        CancelCode::User if said_no => "You cancelled the verification".to_owned(),
        CancelCode::User => TWO_AT_ONCE.to_owned(),
        CancelCode::MismatchedSas => {
            "The emoji did not match. Nothing was verified; if this keeps happening, \
             someone may be interfering."
                .to_owned()
        }
        CancelCode::Accepted => ANSWERED_ELSEWHERE.to_owned(),
        CancelCode::KeyMismatch | CancelCode::UserMismatch | CancelCode::MismatchedCommitment => {
            "The keys of the two sides did not fit together. Nothing was verified; if this \
             keeps happening, someone may be interfering."
                .to_owned()
        }
        CancelCode::UnknownMethod => {
            "The other app cannot compare emoji. Nothing was verified.".to_owned()
        }
        CancelCode::UnknownTransaction => {
            "The other side does not know of this verification any more. Verify again.".to_owned()
        }
        // What the other app wrote about it, or the SDK, is for programmers.
        _ => "The two apps did not understand each other. Nothing was verified; verify again."
            .to_owned(),
    }
}

#[cfg(test)]
mod tests;
