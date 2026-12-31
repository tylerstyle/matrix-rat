//! Messages of a verification in a chat that came before they could be read.
//!
//! The key of a message goes from device to device, by a sync of its own, so it may come
//! after the message. The timeline shows such a message once the key is there, but the SDK
//! (0.21) takes a step of a verification in only at the moment the sync brings it. The
//! first message of a chat is the one this happens to, and in a chat made to verify someone
//! that is the request: its text was there, and no question. The same goes for the answer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures::{StreamExt, pin_mut};
use matrix_sdk::Client;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::{AnyMessageLikeEvent, MessageLikeEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedRoomId, OwnedUserId, RoomId, UserId};
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedSender;

use super::Incoming;
use super::elsewhere::Elsewhere;
use super::incoming::{is_fresh, is_step};
use crate::matrix::crypto_handle::CryptoHandle;

/// How many messages wait for their key at most; the oldest go first.
const AT_MOST: usize = 64;

struct Unread {
    room: OwnedRoomId,
    session: String,
    event: Raw<OriginalSyncRoomEncryptedEvent>,
    sent: MilliSecondsSinceUnixEpoch,
    /// Whether it was tried since it came: its key may have come in between.
    tried: bool,
}

/// New messages the sync brought before their key. In memory only, and none for longer
/// than a request counts.
#[derive(Default)]
pub(super) struct Unreadable {
    waiting: Mutex<VecDeque<Unread>>,
    came: Notify,
}

/// Which of them to look at.
enum Look {
    New,
    /// Those whose key came, by room and session.
    With(Vec<(OwnedRoomId, String)>),
    All,
}

impl Unreadable {
    pub(super) fn add(
        &self,
        room: &RoomId,
        session: &str,
        event: Raw<OriginalSyncRoomEncryptedEvent>,
        sent: MilliSecondsSinceUnixEpoch,
    ) {
        if !is_fresh(sent) {
            return;
        }
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.push_back(Unread {
                room: room.to_owned(),
                session: session.to_owned(),
                event,
                sent,
                tried: false,
            });
            if waiting.len() > AT_MOST {
                waiting.pop_front();
            }
        }
        self.came.notify_one();
    }

    /// Puts those back whose key is still missing. They are older than what came meanwhile,
    /// which has the first claim to a place.
    fn put_back(&self, unreadable: Vec<Unread>) {
        if let Ok(mut waiting) = self.waiting.lock() {
            for mut unread in unreadable.into_iter().rev() {
                if waiting.len() == AT_MOST {
                    break;
                }
                unread.tried = true;
                waiting.push_front(unread);
            }
        }
    }

    /// Takes those out that are to be looked at, in the order they came, and forgets the
    /// ones that are too old by now.
    fn take(&self, look: &Look) -> Vec<Unread> {
        let Ok(mut waiting) = self.waiting.lock() else {
            return Vec::new();
        };
        let (wanted, others) = std::mem::take(&mut *waiting)
            .into_iter()
            .filter(|unread| is_fresh(unread.sent))
            .partition(|unread| match look {
                Look::New => !unread.tried,
                Look::With(keys) => keys
                    .iter()
                    .any(|(room, session)| *room == unread.room && *session == unread.session),
                Look::All => true,
            });
        *waiting = others;
        Vec::from(wanted)
    }
}

/// Reads the messages in `unread` as soon as their keys are there, and passes on what they
/// say of a verification: requests to `requests`, steps to the SDK, whose answer `hurry`
/// gets on its way, and what another device of ours has answered to `elsewhere`.
pub(super) async fn watch(
    client: Client,
    crypto: CryptoHandle,
    unread: Arc<Unreadable>,
    requests: UnboundedSender<Incoming>,
    hurry: Arc<Notify>,
    elsewhere: Arc<Elsewhere>,
) {
    let own = client.user_id().map(ToOwned::to_owned);
    // Before the first look, so that no key is missed. (`None`: nobody is signed in.)
    let Some(keys) = client.encryption().room_keys_received_stream().await else {
        return;
    };
    pin_mut!(keys);
    loop {
        let look = tokio::select! {
            came = keys.next() => match came {
                Some(Ok(keys)) => {
                    Look::With(keys.into_iter().map(|key| (key.room_id, key.session_id)).collect())
                }
                // Too many at once to be told of each.
                Some(Err(_)) => Look::All,
                None => return,
            },
            () = unread.came.notified() => Look::New,
        };
        let (mut read, mut unreadable) = (Vec::new(), Vec::new());
        for message in unread.take(&look) {
            match crypto.read(&message.room, &message.event).await {
                Some(event) => read.push(event),
                None => unreadable.push(message),
            }
        }
        unread.put_back(unreadable);
        for event in &read {
            elsewhere.note_late(event, own.as_deref());
        }
        for event in still_open(read, own.as_deref()) {
            if let Some(request) = Incoming::in_chat(&event, own.as_deref()) {
                tracing::info!("a verification request came before its key");
                let _ = requests.send(request);
            } else if is_step(
                &event.event_type(),
                event.sender(),
                event.origin_server_ts(),
                own.as_deref(),
            ) {
                tracing::info!("a step of a verification came before its key");
                crypto.take_in(&event).await;
                hurry.notify_one();
            }
        }
    }
}

/// Leaves out the requests to us (`own`) that were withdrawn, turned down by another device
/// of ours, or followed by another one of the same person: the SDK ends both when it is told
/// of a second one.
fn still_open(events: Vec<AnyMessageLikeEvent>, own: Option<&UserId>) -> Vec<AnyMessageLikeEvent> {
    let to_us = |event: &AnyMessageLikeEvent| own.is_some() && super::incoming::asks(event) == own;
    let over: Vec<bool> = events
        .iter()
        .enumerate()
        .map(|(n, event)| {
            to_us(event)
                && events[n + 1..].iter().any(|later| {
                    (to_us(later) && later.sender() == event.sender()) || ends(later, event, own)
                })
        })
        .collect();
    events
        .into_iter()
        .zip(over)
        .filter_map(|(event, over)| (!over).then_some(event))
        .collect()
}

/// Whether `event` ends what `request` asked for: said by who sent that, or by us.
fn ends(event: &AnyMessageLikeEvent, request: &AnyMessageLikeEvent, own: Option<&UserId>) -> bool {
    matches!(
        event,
        AnyMessageLikeEvent::KeyVerificationCancel(MessageLikeEvent::Original(cancel))
            if cancel.content.relates_to.event_id == request.event_id()
    ) && event.room_id() == request.room_id()
        && (event.sender() == request.sender() || Some(event.sender()) == own)
}

impl Incoming {
    /// The request in `event`, if it is one to us (`own`).
    pub(super) fn in_chat(event: &AnyMessageLikeEvent, own: Option<&UserId>) -> Option<Self> {
        let to = super::incoming::asks(event)?;
        (Some(to) == own).then(|| Self {
            sender: OwnedUserId::from(event.sender()),
            flow_id: event.event_id().to_string(),
            fresh: is_fresh(event.origin_server_ts()),
            event: Some(Box::new(event.clone())),
            again: false,
        })
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod tests {
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::TransactionId;
    use serde_json::{Value, json};

    use super::super::own::members;
    use super::super::{Verifier, VerifyStage};
    use super::*;
    use crate::matrix::MatrixEvent;
    use crate::matrix::crypto_handle::tests::{FLOW, Side, ours_at, room, them};
    use crate::matrix::direct::Door;
    use crate::matrix::invite::tests::encryption;
    use crate::matrix::spaces::fake::{self, Reply};
    use crate::matrix::verify::incoming::{LOOKS_AT_ONCE, LookAgain};

    /// Our client at a server that hands out `syncs`, one after the other, and knows the
    /// keys of the other person.
    pub(in super::super) struct Chat {
        pub client: Client,
        pub crypto: CryptoHandle,
        pub ours: Side,
        pub theirs: Side,
        syncs: Arc<Mutex<VecDeque<Value>>>,
        server: fake::Server,
    }

    impl Chat {
        pub async fn new() -> Self {
            let theirs = them().await;
            let syncs = Arc::new(Mutex::new(VecDeque::<Value>::new()));
            let (next, keys) = (syncs.clone(), theirs.published());
            let user = theirs.user;
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    let answer = if request.path.ends_with("/sync") {
                        next.lock().unwrap().pop_front()?
                    } else if request.path.ends_with("/keys/query")
                        && request.body.contains(user.as_str())
                    {
                        keys.clone()
                    } else if request.path.ends_with("/members") {
                        json!({ "chunk": members() })
                    } else if request.path.ends_with("/keys/claim") {
                        json!({ "one_time_keys": {}, "failures": {} })
                    } else if is_message(request) {
                        json!({ "event_id": "$sent:localhost" })
                    } else {
                        return None;
                    };
                    Some(Reply::Json(answer.to_string()))
                }),
            )
            .await;
            let (client, crypto, ours) = ours_at(&server.url).await;
            Self {
                client,
                crypto,
                ours,
                theirs,
                syncs,
                server,
            }
        }

        /// How many messages this device has sent to the chat.
        pub fn messages_sent(&self) -> usize {
            let requests = self.server.requests();
            requests
                .iter()
                .filter(|request| is_message(request))
                .count()
        }

        /// The sync brings `to_device` and `messages`.
        pub async fn brings(&self, to_device: &[&Value], messages: &[&Value]) {
            let mut chat = fake::joined(false, vec![encryption()]);
            chat["timeline"]["events"] = json!(messages);
            // (Another name each time: the SDK takes no answer in twice.)
            let answer = json!({
                "next_batch": TransactionId::new(),
                "to_device": { "events": to_device },
                "rooms": { "join": { room(): chat } },
            });
            self.syncs.lock().unwrap().push_back(answer);
            self.client
                .sync_once(SyncSettings::default())
                .await
                .unwrap();
        }

        /// Their request, encrypted: its key and the message.
        async fn their_request(&self) -> (Value, Value) {
            let asked = self.theirs.asks(&self.ours).await;
            self.theirs
                .writes_first(&self.ours, FLOW, "m.room.message", asked)
                .await
        }
    }

    fn is_message(request: &fake::Request) -> bool {
        request.method == "PUT" && request.path.contains("/send/")
    }

    /// Whether the user is asked about a request in the next seconds.
    pub(in super::super) async fn is_asked(
        verifier: &mut Verifier,
        events: &mut crate::matrix::MatrixEventRx,
        within: Duration,
    ) -> bool {
        tokio::time::timeout(within, async {
            loop {
                tokio::select! {
                    incoming = verifier.next_incoming() => verifier.on_incoming(incoming).await,
                    event = events.recv() => match event.expect("no more events") {
                        MatrixEvent::Verification(update) => {
                            assert_eq!(update.stage, VerifyStage::Requested);
                            return;
                        }
                        MatrixEvent::ActionFailed(why) => panic!("{why}"),
                        _ => {}
                    },
                }
            }
        })
        .await
        .is_ok()
    }

    /// The first message of a chat, before its key: the phone showed the text only.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_came_before_its_key_is_asked_about() {
        let chat = Chat::new().await;
        chat.ours.meets(&chat.theirs).await;
        let (key, request) = chat.their_request().await;
        let (tx, mut events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&chat.client, &chat.crypto, tx, Door::default());
        chat.brings(&[], &[&request]).await;
        let early = is_asked(&mut verifier, &mut events, Duration::from_millis(500)).await;
        assert!(!early, "read without its key");
        chat.brings(&[&key], &[]).await;
        assert!(is_asked(&mut verifier, &mut events, Duration::from_secs(20)).await);
        verifier.abandon().await;
    }

    /// Someone whose devices were never looked up: the SDK leaves the request alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_from_a_device_not_known_yet_is_asked_about() {
        let chat = Chat::new().await;
        let (key, request) = chat.their_request().await;
        let (tx, mut events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&chat.client, &chat.crypto, tx, Door::default());
        chat.brings(&[&key], &[&request]).await;
        assert!(is_asked(&mut verifier, &mut events, Duration::from_secs(20)).await);
        verifier.abandon().await;
    }

    /// They ask again while their keys are fetched: the last request counts, and the SDK is
    /// not told of both, which would end both. And no more are looked at than a few.
    #[tokio::test(flavor = "multi_thread")]
    async fn of_two_requests_the_last_counts() {
        let chat = Chat::new().await;
        let asked = chat.theirs.asks(&chat.ours).await;
        let user = chat.theirs.user;
        let request = |sender: &str, id: &str| {
            let event = message("m.room.message", sender, id, asked.clone());
            Incoming::in_chat(&event, Some(chat.ours.user)).expect("one to us")
        };
        let (tx, mut events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&chat.client, &chat.crypto, tx, Door::default());
        // The first look is on its way: it goes by the second request in the end.
        let look = LookAgain::begin(&verifier.looks, request(user.as_str(), "$1")).unwrap();
        verifier.look_again(request(user.as_str(), "$2"), false);
        assert_eq!(look.last().unwrap().0, "$2");
        // Others have their own, up to a limit.
        let mut others = Vec::new();
        for n in 0..2 * LOOKS_AT_ONCE {
            let other = request(&format!("@u{n}:localhost"), "$3");
            others.extend(LookAgain::begin(&verifier.looks, other));
        }
        assert_eq!(others.len(), LOOKS_AT_ONCE - 1);
        drop((look, others));
        assert!(verifier.looks.lock().unwrap().is_empty(), "a place is kept");

        verifier.look_again(request(user.as_str(), "$1"), false);
        verifier.look_again(request(user.as_str(), "$2"), false);
        assert!(is_asked(&mut verifier, &mut events, Duration::from_secs(20)).await);
        let encryption = chat.client.encryption();
        let last = encryption.get_verification_request(user, "$2").await;
        assert!(last.is_some_and(|last| !last.is_cancelled()));
        verifier.abandon().await;
    }

    /// Their answer to our request, the first message they write: we waited for good.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_that_came_before_its_key_counts() {
        let chat = Chat::new().await;
        chat.ours.meets(&chat.theirs).await;
        let (request, asked) = chat.ours.asks_for_real(&chat.theirs).await;
        let (kind, ready) = chat.theirs.accepts(&chat.ours, &asked).await;
        let (key, ready) = chat
            .theirs
            .writes_first(&chat.ours, "$ready:localhost", &kind, ready)
            .await;
        let (tx, _events) = crate::matrix::matrix_event_channel();
        let verifier = Verifier::start(&chat.client, &chat.crypto, tx, Door::default());
        chat.brings(&[], &[&ready]).await;
        assert!(!request.is_ready());
        chat.brings(&[&key], &[]).await;
        tokio::time::timeout(Duration::from_secs(20), async {
            while !request.is_ready() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the answer never counted");
        verifier.abandon().await;
    }

    pub(in super::super) fn message(
        kind: &str,
        sender: &str,
        id: &str,
        content: Value,
    ) -> AnyMessageLikeEvent {
        serde_json::from_value(said(kind, sender, id, content)).unwrap()
    }

    /// The same, as a sync brings it.
    pub(in super::super) fn said(kind: &str, sender: &str, id: &str, content: Value) -> Value {
        json!({
            "type": kind, "sender": sender, "event_id": id, "room_id": room(),
            "origin_server_ts": MilliSecondsSinceUnixEpoch::now(), "content": content,
        })
    }

    #[test]
    fn a_request_that_is_over_by_then_is_left_out() {
        let own = <&UserId>::try_from("@me:localhost").unwrap();
        let request_to = |to: &str, sender: &str, id: &str| {
            let content = json!({
                "msgtype": "m.key.verification.request", "body": "", "from_device": "THEIRS",
                "methods": ["m.sas.v1"], "to": to,
            });
            message("m.room.message", sender, id, content)
        };
        let request = |sender: &str, id: &str| request_to("@me:localhost", sender, id);
        let cancel_by = |sender: &str, of: &str| {
            let relates = json!({ "rel_type": "m.reference", "event_id": of });
            let content = json!({ "code": "m.user", "reason": "", "m.relates_to": relates });
            message("m.key.verification.cancel", sender, "$no", content)
        };
        let cancel = |of: &str| cancel_by("@a:localhost", of);
        let left = |events: Vec<AnyMessageLikeEvent>| -> Vec<String> {
            still_open(events, Some(own))
                .iter()
                .map(|event| event.event_id().to_string())
                .collect()
        };
        // Asked again; and someone else, who has nothing to do with it.
        let (first, second) = (request("@a:localhost", "$1"), request("@a:localhost", "$2"));
        let other = request("@b:localhost", "$3");
        assert_eq!(left(vec![first.clone(), other, second]), ["$3", "$2"]);
        // Withdrawn; and another one withdrawn.
        assert_eq!(left(vec![first.clone(), cancel("$1")]), ["$no"]);
        assert_eq!(left(vec![first.clone(), cancel("$0")]), ["$1", "$no"]);
        // Another device of ours turned it down; a third person cannot.
        let by = |sender: &str| left(vec![first.clone(), cancel_by(sender, "$1")]);
        assert_eq!(by("@me:localhost"), ["$no"]);
        assert_eq!(by("@b:localhost"), ["$1", "$no"]);
        // They asked someone else as well, in a room we are in, too.
        let elsewhere = request_to("@b:localhost", "@a:localhost", "$4");
        assert_eq!(left(vec![first, elsewhere]), ["$1", "$4"]);
    }

    #[test]
    fn only_a_few_new_messages_wait() {
        let unread = Unreadable::default();
        let add = |n: usize, sent| {
            let event = Raw::from_json_string("{}".to_owned()).unwrap();
            unread.add(room(), &format!("s{n}"), event, sent);
        };
        let now = MilliSecondsSinceUnixEpoch::now();
        add(1000, MilliSecondsSinceUnixEpoch(matrix_sdk::ruma::uint!(1)));
        assert!(unread.take(&Look::All).is_empty(), "history waits");
        for n in 0..AT_MOST + 5 {
            add(n, now);
        }
        let key = |session: &str| Look::With(vec![(room().to_owned(), session.to_owned())]);
        assert!(
            unread.take(&key("s4")).is_empty(),
            "the oldest is still there"
        );
        assert_eq!(unread.take(&key("s5")).len(), 1);
        let tried = unread.take(&Look::New);
        assert_eq!(tried.len(), AT_MOST - 1);
        // One comes while they are looked at, and then many: these have the first claim.
        add(100, now);
        unread.put_back(tried);
        assert_eq!(unread.take(&Look::New).len(), 1, "looked at twice");
        let tried = unread.take(&Look::All);
        assert_eq!(tried.len(), AT_MOST - 1);
        assert_eq!(tried[0].session, "s6", "in another order");
        for n in 200..200 + AT_MOST - 1 {
            add(n, now);
        }
        unread.put_back(tried);
        assert_eq!(unread.take(&Look::New).len(), AT_MOST - 1);
        let last = format!("s{}", AT_MOST + 4);
        let elsewhere = RoomId::parse("!other:localhost").unwrap();
        assert!(
            unread
                .take(&Look::With(vec![(elsewhere, last.clone())]))
                .is_empty()
        );
        assert_eq!(unread.take(&key(&last)).len(), 1);
    }
}
