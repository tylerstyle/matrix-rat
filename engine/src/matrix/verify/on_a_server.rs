//! Verifications between two devices of one account, both of them this app, against a homeserver.
//! In here are the two ([`Pair`]) and how they are taken through a comparison, whichever of them
//! confirms first ([`Order`]).
//!
//! | File | Tests |
//! |---|---|
//! | `without_keys.rs` | a device that is signed but has no keys, and what old messages need |
//! | `people.rs` | other people, in a direct chat |

mod people;
mod without_keys;

use std::future::pending;
use std::time::Duration;

use super::tests::next_update;
use super::{Answer, DeviceTrust, Identity, SasEmoji, Security, VerifyCmd, VerifyStage};
use crate::matrix::testing::{
    first_device, homeserver, new_account, trace, wait_for, worker_paths,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, spawn};

pub(in crate::matrix) use people::verify_each_other;

/// One side of a verification, driven the way the UI does: accept what comes in,
/// confirm the emoji (and remember them).
fn step(handle: &MatrixHandle, event: MatrixEvent, emoji: &mut Vec<SasEmoji>, done: &mut bool) {
    let update = match event {
        MatrixEvent::Verification(update) => update,
        MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
        _ => return,
    };
    let answer = |answer| {
        handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
            flow: update.flow,
            answer,
        }))
    };
    eprintln!(
        "flow {} with {}: {:?}",
        update.flow, update.peer, update.stage
    );
    assert!(update.own, "a verification with someone else");
    match update.stage {
        VerifyStage::Requested => answer(Answer::Accept),
        VerifyStage::Compare { emoji: shown, .. } => {
            *emoji = shown;
            answer(Answer::Match);
        }
        VerifyStage::Done => *done = true,
        VerifyStage::Cancelled { reason } => panic!("verification cancelled: {reason}"),
        _ => {}
    }
}

/// Verified, with the private signing keys: B as it should end up.
fn with_keys(security: &Security) -> bool {
    security.device == DeviceTrust::Verified && security.signing_keys
}

/// matrix-rat workers on one new account: `a` with cross-signing set up (and
/// verified), `b` freshly logged in and unverified, and `a` aware of `b`.
struct Pair {
    /// The account's name.
    name: String,
    root: std::path::PathBuf,
    a: MatrixHandle,
    a_events: crate::matrix::MatrixEventRx,
    b: MatrixHandle,
    b_events: crate::matrix::MatrixEventRx,
}

async fn pair(prefix: &str) -> Pair {
    let (name, password) = new_account(prefix).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (a, mut a_events) = first_device(&root, &name, &password).await;
    // Second device: unverified, with A to verify against.
    let (b, mut b_events) = spawn(worker_paths(&root, "b"));
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.clone(),
        password: password.into(),
    });
    wait_for(&mut b_events, "B unverified with A present", |e| {
        matches!(e, MatrixEvent::Security(s)
            if s.identity == Identity::Present
                && s.device == DeviceTrust::Unverified
                && s.other_devices
                && !s.signing_keys)
    })
    .await;
    // A ignores requests from devices it has not heard of yet.
    wait_for(
        &mut a_events,
        "A to learn about B",
        |e| matches!(e, MatrixEvent::Security(s) if s.devices == 2),
    )
    .await;
    Pair {
        name,
        root,
        a,
        a_events,
        b,
        b_events,
    }
}

/// Which device of a [`Pair`] presses "They match" first.
///
/// The flows start from a request, so the device that confirms second is not done
/// as it confirms: it sends its MAC and its done, and is done only on the other
/// side's done (`matrix-sdk-crypto` `inner_sas.rs:303-308`). It is on being done
/// that B, the device being verified, stores its requests for the signing keys, and
/// A answers them only once it trusts B, which it does on B's done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    /// B first; A once B says Confirmed. B then gets A's MAC and done close
    /// together, often in one sync, and sends its own done and its requests for the
    /// keys at once, side by side (the sync sends up to 20 requests at a time). A
    /// request that reaches A before B's done is refused, for good. A narrow
    /// window: it did not open in 40 runs, but nothing closes it.
    NewFirst,
    /// A first; B a moment later, as a person would, by when A's MAC has reached
    /// it. B's MAC and done are then on their way before B can be done, and A
    /// trusts B before B's requests for the keys exist: the safe order.
    OldFirst,
}

/// One side of a verification, driven the way the UI does: it accepts what comes
/// in and notes the comparison; [`Side::confirm`] presses "They match".
#[derive(Default)]
struct Side {
    /// The verification whose emoji are shown.
    compare: Option<u64>,
    emoji: Vec<SasEmoji>,
    answered: bool,
    /// Our confirmation is out, and the other side's is not in yet.
    confirmed: bool,
    done: bool,
}

impl Side {
    fn see(&mut self, name: &str, handle: &MatrixHandle, event: &MatrixEvent) {
        let update = match event {
            MatrixEvent::Verification(update) => update,
            MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => {
                panic!("{name}: {err}")
            }
            _ => return,
        };
        eprintln!(
            "{name}: flow {} with {}: {:?}",
            update.flow, update.peer, update.stage
        );
        assert!(update.own, "a verification with someone else");
        match &update.stage {
            VerifyStage::Requested => {
                handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Accept,
                }));
            }
            VerifyStage::Compare { emoji, .. } => {
                self.compare = Some(update.flow);
                self.emoji = emoji.clone();
            }
            VerifyStage::Confirmed => self.confirmed = true,
            VerifyStage::Done => self.done = true,
            VerifyStage::Cancelled { reason } => {
                panic!("{name}: verification cancelled: {reason}")
            }
            _ => {}
        }
    }

    /// Presses "They match", once the emoji are shown.
    fn confirm(&mut self, handle: &MatrixHandle) {
        if let Some(flow) = self.compare
            && !self.answered
        {
            self.answered = true;
            handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
                flow,
                answer: Answer::Match,
            }));
        }
    }
}

impl Pair {
    /// Both sides answer and confirm, in `order`, until both are done. Returns the
    /// emoji both showed, and B's last status seen.
    async fn compare(&mut self, order: Order) -> (Vec<SasEmoji>, Option<Security>) {
        let (mut a, mut b) = (Side::default(), Side::default());
        // B gets signed by A and receives the private keys, without a restart. That
        // news comes once (the status is sent when it changes), and nothing holds it
        // back until this loop has seen A's Done: it is looked for from the start,
        // so it cannot go by unseen.
        let mut b_status = None;
        // When the second side presses "They match": see `Order`.
        let delay = match order {
            Order::NewFirst => Duration::ZERO,
            Order::OldFirst => Duration::from_secs(2),
        };
        let mut second_at: Option<tokio::time::Instant> = None;
        let run = async {
            while !(a.done && b.done) {
                // Once the time has come, the second side's own news drives it.
                let wake = second_at.filter(|at| *at > tokio::time::Instant::now());
                tokio::select! {
                    Some(event) = self.a_events.recv() => a.see("A", &self.a, &event),
                    Some(event) = self.b_events.recv() => {
                        if let MatrixEvent::Security(s) = &event {
                            b_status = Some(*s);
                        }
                        b.see("B", &self.b, &event);
                    }
                    () = async {
                        match wake {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => pending().await,
                        }
                    } => {}
                }
                let ((first, first_handle), (second, second_handle)) = match order {
                    Order::NewFirst => ((&mut b, &self.b), (&mut a, &self.a)),
                    Order::OldFirst => ((&mut a, &self.a), (&mut b, &self.b)),
                };
                first.confirm(first_handle);
                if first.confirmed && second_at.is_none() {
                    second_at = Some(tokio::time::Instant::now() + delay);
                }
                if second_at.is_some_and(|at| tokio::time::Instant::now() >= at) {
                    second.confirm(second_handle);
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(90), run)
            .await
            .expect("timed out during the verification");
        assert_eq!(a.emoji.len(), 7);
        assert_eq!(a.emoji, b.emoji, "both devices must show the same emoji");
        (a.emoji, b_status)
    }

    /// [`Pair::compare`], and B must end up verified with the keys passed over.
    async fn finish(&mut self, order: Order) -> Vec<SasEmoji> {
        let (emoji, b_status) = self.compare(order).await;
        if !b_status.as_ref().is_some_and(with_keys) {
            wait_for(
                &mut self.b_events,
                "B verified with the keys",
                |e| matches!(e, MatrixEvent::Security(s) if with_keys(s)),
            )
            .await;
        }
        emoji
    }

    /// After the comparison: whether B gets the keys within `window` of being
    /// verified. `last` is B's status as last seen.
    async fn b_keys_within(&mut self, mut last: Option<Security>, window: Duration) -> bool {
        loop {
            if last.as_ref().is_some_and(with_keys) {
                return true;
            }
            let verified = last.is_some_and(|s| s.device == DeviceTrust::Verified);
            let wait = if verified {
                window
            } else {
                Duration::from_secs(60)
            };
            let next = tokio::time::timeout(wait, async {
                loop {
                    match self.b_events.recv().await.expect("worker stopped") {
                        MatrixEvent::Security(s) => return s,
                        MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => {
                            panic!("B: {err}")
                        }
                        _ => {}
                    }
                }
            })
            .await;
            match next {
                Ok(status) => last = Some(status),
                Err(_) if verified => return false,
                Err(_) => panic!("B was never verified"),
            }
        }
    }

    async fn shut_down(self) {
        for (handle, mut events) in [(self.a, self.a_events), (self.b, self.b_events)] {
            handle.send(MatrixCmd::Shutdown);
            while events.recv().await.is_some() {}
        }
        let _ = std::fs::remove_dir_all(self.root);
    }
}

/// Two devices of one new account: the first sets up cross-signing, the second asks
/// it for verification, both confirm the emoji, and the second ends up verified,
/// with the signing keys passed over. Start the homeserver with
/// `scripts/dev-homeserver.sh`; then
/// `cargo test verify::on_a_server -- --ignored --nocapture --test-threads=1`.
/// `MATRIX_RAT_TEST_HOMESERVER` and `MATRIX_RAT_TEST_REGISTRATION_TOKEN` override the
/// defaults `http://127.0.0.1:6167` and `devtoken`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn two_devices_verify_each_other() {
    trace();
    let mut pair = pair("ratverify").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    pair.finish(Order::OldFirst).await;
    pair.shut_down().await;
}

/// From the list of sessions: the verified device asks one particular session of the
/// account, the two compare emoji, and that session ends up verified (and is shown
/// so in the list). Both sessions are logged out at the end.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_chosen_session_is_verified() {
    use crate::matrix::{DevicesCmd, DevicesEvent, SessionTrust};
    trace();
    let mut pair = pair("ratchosen").await;
    pair.a.send(MatrixCmd::Devices(DevicesCmd::Watch(Some(1))));
    let mut other = None;
    wait_for(&mut pair.a_events, "the other session in the list", |e| {
        if let MatrixEvent::Devices(DevicesEvent::List { list: Ok(list), .. }) = e {
            other = list
                .sessions
                .iter()
                .find(|s| !s.current && s.trust == SessionTrust::Unverified)
                .map(|s| s.device_id.clone());
        }
        other.is_some()
    })
    .await;
    pair.a
        .send(MatrixCmd::Verification(VerifyCmd::RequestDevice {
            device_id: other.unwrap(),
        }));
    pair.finish(Order::OldFirst).await;
    // Asked afresh (the updates so far went by during the verification).
    pair.a.send(MatrixCmd::Devices(DevicesCmd::Watch(Some(1))));
    wait_for(&mut pair.a_events, "both sessions verified", |e| {
        matches!(e, MatrixEvent::Devices(DevicesEvent::List { list: Ok(list), .. })
            if list.sessions.len() == 2
                && list.sessions.iter().all(|s| s.trust == SessionTrust::Verified))
    })
    .await;
    for (handle, mut events) in [(pair.a, pair.a_events), (pair.b, pair.b_events)] {
        handle.send(MatrixCmd::Logout);
        wait_for(&mut events, "the logout", |e| {
            matches!(e, MatrixEvent::NeedLogin { .. })
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
    }
    let _ = std::fs::remove_dir_all(pair.root);
}

/// "Ask again" against the real SDK: the first request is withdrawn before the
/// second is made (otherwise the SDK cancels both), the other device sees the first
/// one cancelled and the second one arrive, and the second one works.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn asking_again_works() {
    trace();
    let mut pair = pair("ratretry").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    let b_flow = next_update(&mut pair.b_events, "B").await;
    assert_eq!(b_flow.stage, VerifyStage::Waiting);
    let first = next_update(&mut pair.a_events, "A").await;
    assert_eq!(first.stage, VerifyStage::Requested);
    // A leaves it unanswered; B asks again.
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Answer {
        flow: b_flow.flow,
        answer: Answer::Retry,
    }));
    let gone = next_update(&mut pair.a_events, "A").await;
    assert_eq!(gone.flow, first.flow);
    assert!(
        matches!(&gone.stage, VerifyStage::Cancelled { reason } if reason.contains("other side")),
        "{gone:?}"
    );
    let second = next_update(&mut pair.a_events, "A").await;
    assert!(second.flow > first.flow);
    assert_eq!(second.stage, VerifyStage::Requested);
    pair.a.send(MatrixCmd::Verification(VerifyCmd::Answer {
        flow: second.flow,
        answer: Answer::Accept,
    }));
    // From here on as usual; B must never see its request cancelled.
    pair.finish(Order::OldFirst).await;
    pair.shut_down().await;
}

/// The order with the window, new device first, between two matrix-rat devices
/// (see `Order::NewFirst`). It cannot be made to hit: B gets the keys all the same,
/// nearly always. When it hits, B stays verified without them; a few seconds tell
/// (the app's `KEYS_GRACE` is for people, not for this), and verifying again fixes
/// it. The test says which case it was, and never fails for the race itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn new_device_first_ends_with_the_keys() {
    trace();
    let mut pair = pair("ratnewfirst").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    let (_, b_status) = pair.compare(Order::NewFirst).await;
    if pair.b_keys_within(b_status, Duration::from_secs(8)).await {
        eprintln!("new device first: B got the signing keys (the race did not hit)");
    } else {
        eprintln!(
            "new device first: B is verified without the signing keys (the race hit); \
             verifying again"
        );
        pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
        pair.finish(Order::OldFirst).await;
    }
    pair.shut_down().await;
}
