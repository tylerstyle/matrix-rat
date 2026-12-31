//! What another device of the account does with a request of another person.
//!
//! A request in a chat goes to every device of the account, and one of them answers. The SDK
//! (0.21) looks for the verification that a message belongs to by who sent it. It keeps the
//! request under the person who asks, so it finds nothing for the answer, which our own
//! account sent: here the request stays open. So those messages are looked at here.

use std::collections::VecDeque;
use std::sync::Mutex;

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::encrypted::Relation;
use matrix_sdk::ruma::events::{AnyMessageLikeEvent, AnySyncMessageLikeEvent};
use tokio::sync::Notify;

use super::incoming::is_step_kind;

/// How many requests are remembered; the oldest go first.
const AT_MOST: usize = 64;

/// The requests that our own account has taken a step in, by the id of their message. (This
/// device's own steps are among them. They come back only after its SDK has noted them, so
/// they say nothing new of a request it has not answered.)
#[derive(Default)]
pub(super) struct Elsewhere {
    answered: Mutex<VecDeque<String>>,
    news: Notify,
}

impl Elsewhere {
    /// Notes the message `event` of the sync, if it is one of our account (`own`) in a
    /// verification.
    pub(super) fn note(&self, event: &AnySyncMessageLikeEvent, own: Option<&UserId>) {
        if Some(event.sender()) == own && is_step_kind(&event.event_type()) {
            self.add(
                event
                    .original_content()
                    .and_then(|content| content.relation()),
            );
        }
    }

    /// The same for one that was read late.
    pub(super) fn note_late(&self, event: &AnyMessageLikeEvent, own: Option<&UserId>) {
        if Some(event.sender()) == own && is_step_kind(&event.event_type()) {
            self.add(
                event
                    .original_content()
                    .and_then(|content| content.relation()),
            );
        }
    }

    fn add(&self, relation: Option<Relation>) {
        let Some(Relation::Reference(request)) = relation else {
            return;
        };
        if let Ok(mut answered) = self.answered.lock() {
            // (A verification has several steps.)
            if answered
                .iter()
                .any(|known| known == request.event_id.as_str())
            {
                return;
            }
            answered.push_back(request.event_id.to_string());
            if answered.len() > AT_MOST {
                answered.pop_front();
            }
        }
        self.news.notify_waiters();
    }

    /// Whether our account has taken a step in the request `flow`.
    pub(super) fn has(&self, flow: &str) -> bool {
        self.answered
            .lock()
            .is_ok_and(|answered| answered.iter().any(|request| request == flow))
    }

    /// Ends once it has.
    pub(super) async fn answered(&self, flow: &str) {
        loop {
            // Before the look, so that no news is missed.
            let news = self.news.notified();
            if self.has(flow) {
                return;
            }
            news.await;
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::time::Duration;

    use matrix_sdk::ruma::TransactionId;
    use serde_json::{Value, json};

    use super::super::late::tests::{Chat, is_asked, message, said};
    use super::super::{Answer, Verifier, VerifyCmd, VerifyStage};
    use super::*;
    use crate::matrix::crypto_handle::tests::FLOW;
    use crate::matrix::direct::Door;
    use crate::matrix::verify::flow::ANSWERED_ELSEWHERE;
    use crate::matrix::{MatrixEvent, MatrixEventRx};

    /// A step that another device of ours took in the request `flow`.
    fn our_step(kind: &str, flow: &str) -> Value {
        let mut content = match kind {
            "ready" => json!({ "from_device": "OTHER", "methods": ["m.sas.v1"] }),
            "start" => json!({
                "from_device": "OTHER", "method": "m.sas.v1",
                "key_agreement_protocols": ["curve25519-hkdf-sha256"], "hashes": ["sha256"],
                "message_authentication_codes": ["hkdf-hmac-sha256.v2"],
                "short_authentication_string": ["decimal", "emoji"],
            }),
            _ => json!({ "code": "m.user", "reason": "" }),
        };
        content["m.relates_to"] = json!({ "rel_type": "m.reference", "event_id": flow });
        let kind = format!("m.key.verification.{kind}");
        let id = format!("$ours{}", TransactionId::new());
        said(&kind, "@me:localhost", &id, content)
    }

    /// Their request with the id `flow`.
    async fn request(chat: &Chat, flow: &str) -> Value {
        let asked = chat.theirs.asks(&chat.ours).await;
        said("m.room.message", chat.theirs.user.as_str(), flow, asked)
    }

    const SOON: Duration = Duration::from_secs(20);

    struct Asked {
        chat: Chat,
        verifier: Verifier,
        events: MatrixEventRx,
    }

    impl Asked {
        /// The other person asks, and this device shows it.
        async fn new() -> Self {
            let chat = Chat::new().await;
            chat.ours.meets(&chat.theirs).await;
            let (tx, events) = crate::matrix::matrix_event_channel();
            let verifier = Verifier::start(&chat.client, &chat.crypto, tx, Door::default());
            let mut asked = Self {
                chat,
                verifier,
                events,
            };
            asked.is_asked_by(FLOW).await;
            asked
        }

        async fn is_asked_by(&mut self, flow: &str) {
            let request = request(&self.chat, flow).await;
            self.chat.brings(&[], &[&request]).await;
            assert!(is_asked(&mut self.verifier, &mut self.events, SOON).await);
        }

        async fn answers(&mut self, answer: Answer) {
            let flow = self.verifier.running.as_ref().unwrap().flow;
            self.verifier
                .handle(VerifyCmd::Answer { flow, answer })
                .await;
        }

        /// Until the verification here is over: the last stage the app was told.
        async fn is_over(&mut self) -> Option<VerifyStage> {
            let over = async {
                while self.verifier.busy() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(SOON, over).await.expect("it goes on");
            let mut last = None;
            while let Ok(event) = self.events.try_recv() {
                if let MatrixEvent::Verification(update) = event {
                    last = Some(update.stage);
                }
            }
            last
        }

        /// Whether the other person was told anything, now or with the next syncs (which send
        /// what the SDK has queued).
        async fn told(&self) -> bool {
            for _ in 0..3 {
                self.chat.brings(&[], &[]).await;
            }
            self.chat.messages_sent() > 0
        }
    }

    /// The window goes away by itself and says why. Nobody is told that it was cancelled: the
    /// other device is in the middle of it. And the person can ask again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_another_of_our_devices_answered_is_over_here() {
        for step in ["ready", "start", "cancel"] {
            let mut asked = Asked::new().await;
            asked.chat.brings(&[], &[&our_step(step, "$other")]).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(asked.verifier.busy(), "{step}: that was another request");
            asked.chat.brings(&[], &[&our_step(step, FLOW)]).await;
            let reason = ANSWERED_ELSEWHERE.to_owned();
            let over = Some(VerifyStage::Cancelled { reason });
            assert!(asked.is_over().await == over, "{step}");
            // (A button pressed just before it went away.)
            asked.answers(Answer::Cancel).await;
            assert!(!asked.told().await, "{step}");
            asked.is_asked_by("$again").await;
            assert!(!asked.told().await, "{step}: the next request");
            asked.verifier.abandon().await;
        }
    }

    /// The other device was faster than the sync: there is nothing to ask here any more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_answered_before_it_came_here_is_not_asked_about() {
        let chat = Chat::new().await;
        chat.ours.meets(&chat.theirs).await;
        let (tx, mut events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&chat.client, &chat.crypto, tx, Door::default());
        let request = request(&chat, FLOW).await;
        chat.brings(&[], &[&request, &our_step("ready", FLOW)])
            .await;
        assert!(!is_asked(&mut verifier, &mut events, Duration::from_millis(500)).await);
        assert!(!chat.crypto.verifies(chat.theirs.user).await);
        verifier.abandon().await;
    }

    /// Closed without an answer, it stays open for the account's other devices.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_is_only_closed_is_not_cancelled() {
        let mut asked = Asked::new().await;
        asked.answers(Answer::Leave).await;
        assert!(asked.is_over().await.is_none());
        assert!(!asked.told().await);
        // Nor is it when they ask again, or when the app ends.
        asked.is_asked_by("$again").await;
        assert!(!asked.told().await);
        let Asked { chat, verifier, .. } = asked;
        verifier.stop().await;
        chat.brings(&[], &[]).await;
        assert_eq!(chat.messages_sent(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_is_declined_is_cancelled() {
        let mut asked = Asked::new().await;
        asked.answers(Answer::Cancel).await;
        asked.is_over().await;
        assert!(asked.told().await);
        asked.verifier.abandon().await;
    }

    /// Once this device has answered, to close it is to cancel it: nobody else can go on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_verification_that_runs_here_is_cancelled_when_it_is_closed() {
        let mut asked = Asked::new().await;
        for (answer, messages) in [(Answer::Accept, 1), (Answer::Leave, 2)] {
            asked.answers(answer).await;
            let sent = async {
                while asked.chat.messages_sent() < messages {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let sent = tokio::time::timeout(SOON, sent).await;
            assert!(sent.is_ok(), "{answer:?}: they were not told");
        }
        asked.verifier.abandon().await;
    }

    #[test]
    fn only_a_few_requests_are_remembered() {
        let own = <&UserId>::try_from("@me:localhost").unwrap();
        let elsewhere = Elsewhere::default();
        let step = |sender: &str, kind: &str, n: usize| {
            let relates = json!({ "rel_type": "m.reference", "event_id": format!("$r{n}") });
            message(kind, sender, "$s", json!({ "m.relates_to": relates }))
        };
        let done = "m.key.verification.done";
        elsewhere.note_late(&step("@them:localhost", done, 0), Some(own));
        elsewhere.note_late(&step("@me:localhost", "m.other", 0), Some(own));
        assert!(!elsewhere.has("$r0"));
        for n in 0..=AT_MOST {
            elsewhere.note_late(&step("@me:localhost", done, n), Some(own));
        }
        assert!(!elsewhere.has("$r0") && elsewhere.has("$r1"));
        assert_eq!(elsewhere.answered.lock().unwrap().len(), AT_MOST);
        // The next steps of one take no other's place.
        for _ in 0..AT_MOST {
            elsewhere.note_late(&step("@me:localhost", done, AT_MOST), Some(own));
        }
        assert!(elsewhere.has("$r1"));
    }
}
