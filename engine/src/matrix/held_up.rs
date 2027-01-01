//! What the app is told of each room from whose send queue nothing goes out: why, and where the
//! message is about which the user has to decide ([`MatrixEvent::QueueWaits`]).
//!
//! The owner of the queues knows the reason for every room ([`super::outbox`]), and an open chat marks
//! what waits in it (`rooms::to_show`). But a chat is one conversation, and a room has one queue for
//! all of them. Something that was refused in a thread also holds up what is written in the room, where
//! nobody sees it. So its place is looked up in the store, and the message box can say it and lead there.

use std::collections::BTreeMap;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedRoomId, RoomId};

#[cfg(test)]
pub(super) use self::refused::UnsentEdit;
pub(super) use self::refused::{
    AllQueues, InQueue, Kind, QueueHere, Refused, RefusedChange, RefusedMessage, change_in,
    in_queue,
};
use super::outbox::{Outbox, Why, WhyNow};
use super::{MatrixEvent, MatrixEventTx};
use crate::model::ItemRef;
use crate::rt;

mod refused;

/// For so long the store may take to say what is in a queue. If it did not say it, it is looked up once more
/// after as long again.
const AGAIN: Duration = Duration::from_secs(5);

/// Why nothing goes out of the send queue of a room now, where the user is told.
#[derive(Clone, PartialEq, Eq)]
pub enum HeldUp {
    NoConnection,
    /// Something could not be sent, and is tried again in a moment.
    TriesAgain,
    /// Before anything goes out it is looked up who is to be able to read it.
    Checking,
    /// Something was refused, and goes out only if the user tries it again. `None`: the store does not
    /// say what. It could not be read, or the user has just decided about it and the owner of the queues
    /// has not looked yet. It is looked up again then.
    NotSent(Option<NotSent>),
}

/// (By hand: no ids.)
impl std::fmt::Debug for HeldUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoConnection => "NoConnection",
            Self::TriesAgain => "TriesAgain",
            Self::Checking => "Checking",
            Self::NotSent(None) => "NotSent",
            Self::NotSent(Some(it)) if it.thread.is_none() => "NotSent(in the room)",
            Self::NotSent(Some(_)) => "NotSent(in a thread)",
        })
    }
}

/// Where the user finds what was not sent.
#[derive(Clone, PartialEq, Eq)]
pub struct NotSent {
    /// The first message of the thread it is in, `None` for the room itself. (Of a change of a message
    /// that is not known here it is not known either, and the room is said.)
    pub thread: Option<String>,
    /// The message. For an edit, a deletion or a reaction the one that it was for: it is marked there.
    pub item: ItemRef,
}

/// (By hand: no ids.)
impl std::fmt::Debug for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotSent")
            .field("in_a_thread", &self.thread.is_some())
            .field("item", &self.item)
            .finish()
    }
}

/// Tells the app of each room why nothing goes out of it, and the `chats` what is in its queue, for as long
/// as it is let.
///
/// A queue is looked up by `look`, and only after something has happened to it. That may take as long as the
/// store takes: so what is known without it is said first, and nobody else waits for it. (It is a parameter
/// so that a test can count the looks and hold one up.)
pub(super) async fn tells<Look>(
    client: Client,
    outbox: Outbox,
    events: MatrixEventTx,
    chats: AllQueues,
    look: impl Fn(Client, OwnedRoomId) -> Look,
) where
    Look: Future<Output = Option<InQueue>>,
{
    let mut reasons = outbox.all_reasons();
    let mut told: BTreeMap<OwnedRoomId, HeldUp> = BTreeMap::new();
    // For which reason a room was last looked at, and whether the store said all.
    let mut looked: BTreeMap<OwnedRoomId, (WhyNow, bool)> = BTreeMap::new();
    let tell = |room: &OwnedRoomId, held_up| {
        let _ = events.send(MatrixEvent::QueueWaits {
            room_id: room.to_string(),
            held_up,
        });
    };
    let say = |told: &mut BTreeMap<_, _>, room: &OwnedRoomId, held_up: HeldUp| {
        if told.get(room) != Some(&held_up) {
            tell(room, Some(held_up.clone()));
            told.insert(room.clone(), held_up);
        }
    };
    loop {
        let now = reasons.now();
        looked.retain(|room, _| now.contains_key(room));
        told.retain(|room, _| {
            let still = now.contains_key(room);
            if !still {
                tell(room, None);
                chats.tell(room, InQueue::default());
            }
            still
        });
        for (room, reason) in &now {
            // (Behind something refused it is always `Earlier`, also without a connection.)
            let held_up = match reason.why {
                Why::NoConnection => HeldUp::NoConnection,
                Why::Again { .. } => HeldUp::TriesAgain,
                Why::Checking => HeldUp::Checking,
                Why::Earlier => continue,
            };
            say(&mut told, room, held_up);
        }
        let is_news = |(room, reason): &(&OwnedRoomId, &WhyNow)| {
            looked
                .get(*room)
                .is_none_or(|(before, _)| before != *reason)
        };
        // One at a time: the reasons may be others by the time it is known.
        let Some((room, reason)) = now.iter().find(is_news) else {
            tokio::select! {
                () = reasons.changed() => {}
                () = rt::sleep(AGAIN), if looked.values().any(|(_, is_known)| !is_known) => {}
            }
            looked.retain(|_, (_, is_known)| *is_known);
            continue;
        };
        let looks = async {
            let queue = look(client.clone(), room.clone()).await?;
            let place = place_of(&client, room, &queue.refused).await;
            Some((queue, place))
        };
        let (queue, place) = rt::timeout(AGAIN, looks).await.ok().flatten().unzip();
        let (place, is_earlier) = (place.flatten(), reason.why == Why::Earlier);
        let is_known = queue.is_some() && (place.is_some() || !is_earlier);
        // (If the store could not be read, what the chats know stays until it can.)
        if let Some(queue) = queue {
            chats.tell(room, queue);
        }
        if is_earlier {
            say(&mut told, room, HeldUp::NotSent(place));
        }
        looked.insert(room.clone(), (*reason, is_known));
    }
}

/// The first of what was `refused` in `room`: nothing goes out before the user has decided about it.
async fn place_of(client: &Client, room: &RoomId, refused: &[Refused]) -> Option<NotSent> {
    Some(match refused.first()? {
        Refused::Message(RefusedMessage { number, thread, .. }) => NotSent {
            thread: thread.as_ref().map(ToString::to_string),
            item: ItemRef::Transaction(number.to_string()),
        },
        Refused::Change(RefusedChange { event, .. }) => NotSent {
            thread: thread_of(client, room, event).await,
            item: ItemRef::Event(event.to_string()),
        },
    })
}

/// The thread that `event` is in, if that is known without asking the server.
async fn thread_of(client: &Client, room: &RoomId, event: &EventId) -> Option<String> {
    let (cache, _drop_handles) = client.event_cache()?.room(room).await.ok()?;
    let event = cache.find_event(event).await.ok()??;
    let content = event.raw().get_field::<Raw<_>>("content").ok()??;
    refused::relation_of(&content)?.thread().map(Into::into)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    use futures::FutureExt;
    use futures::future::BoxFuture;
    use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
    use matrix_sdk::ruma::events::room::message::{ReplacementMetadata, RoomMessageEventContent};
    use matrix_sdk_base::store::{QueueWedgeError, SerializableEventContent};
    use tokio::sync::watch;
    use tokio::time::Instant;

    use super::*;
    use crate::matrix::matrix_event_channel;
    use crate::matrix::outbox::{ByHand, Input};
    use crate::time::given::GivenClock;

    const ROOM: &str = "!room:localhost";

    /// Puts `content` into the queue of `room`, as something that the server refused.
    async fn has_refused(client: &Client, room: &RoomId, content: AnyMessageLikeEventContent) {
        let content = SerializableEventContent::new(&content).unwrap();
        let store = client.state_store();
        let now = matrix_sdk::ruma::MilliSecondsSinceUnixEpoch::now();
        let writes = store.save_send_queue_request(room, "1".into(), now, content.into(), 0);
        writes.await.unwrap();
        let wrong = QueueWedgeError::GenericApiError { msg: String::new() };
        let marks = store.update_send_queue_request_status(room, "1".into(), Some(wrong));
        marks.await.unwrap();
    }

    /// The store did not say it at first, as if it could not be read. Nothing else happens in the room
    /// that would have anybody look again.
    #[tokio::test(start_paused = true)]
    async fn what_was_refused_is_looked_up_again_if_the_store_did_not_say_it() {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let session = ByHand::quick();
        session.comes_back();
        let room: OwnedRoomId = ROOM.try_into().unwrap();
        session.hears(Input::Refused(room.clone()));
        let (tells, mut told) = matrix_event_channel();
        let telling = super::tells(
            client.clone(),
            session.outbox(),
            tells,
            Default::default(),
            in_queue,
        );
        let telling = rt::spawn(telling);
        let mut next = async || match told.recv().await.unwrap() {
            MatrixEvent::QueueWaits { held_up, .. } => held_up,
            other => panic!("{other:?}"),
        };
        assert_eq!(next().await, Some(HeldUp::NotSent(None)));

        let words = RoomMessageEventContent::text_plain("hello");
        has_refused(&client, &room, words.into()).await;
        let there = NotSent {
            thread: None,
            item: ItemRef::Transaction("1".to_owned()),
        };
        let found = rt::timeout(Duration::from_secs(60), next()).await;
        assert_eq!(found.unwrap(), Some(HeldUp::NotSent(Some(there))));
        telling.abort();
    }

    /// Something has happened in the room, and just then the store cannot be read: what the chats show as
    /// refused stays.
    #[tokio::test]
    async fn no_mark_goes_as_the_store_cannot_be_read() {
        let folder = crate::matrix::test_folder("no-store");
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.sqlite_store(&folder, None).build().await.unwrap();
        let room: OwnedRoomId = ROOM.try_into().unwrap();
        let content = RoomMessageEventContent::text_plain("better");
        let of = matrix_sdk::ruma::owned_event_id!("$e:localhost");
        let edit = ReplacementMetadata::new(of, None);
        has_refused(&client, &room, content.make_replacement(edit).into()).await;

        let session = ByHand::quick();
        session.comes_back();
        session.hears(Input::Refused(room.clone()));
        let (tells, mut told) = matrix_event_channel();
        let chats = AllQueues::default();
        let telling = super::tells(
            client.clone(),
            session.outbox(),
            tells,
            chats.clone(),
            in_queue,
        );
        let telling = rt::spawn(telling);
        let mut next = async || match rt::timeout(Duration::from_secs(15), told.recv()).await {
            Ok(Some(MatrixEvent::QueueWaits { held_up, .. })) => held_up,
            _ => panic!("nothing is said"),
        };
        assert!(matches!(next().await, Some(HeldUp::NotSent(Some(_)))));
        let mut here = chats.in_room(&room);
        assert_eq!(here.now().refused.len(), 1);

        client.state_store().close().await.unwrap();
        session.hears(Input::Changed(room.clone()));
        assert_eq!(next().await, Some(HeldUp::NotSent(None)));
        assert_eq!(here.now().refused.len(), 1);
        telling.abort();
        drop(client);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// The user tried it again, and it was refused again with the same words before anybody here looked. A
    /// chat may have looked in between.
    #[tokio::test]
    async fn what_was_tried_again_and_refused_again_in_one_go_is_told_to_the_chats_again() {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let room: OwnedRoomId = ROOM.try_into().unwrap();
        let words = RoomMessageEventContent::text_plain("hello");
        has_refused(&client, &room, words.into()).await;
        let session = ByHand::quick();
        session.comes_back();
        session.hears(Input::Refused(room.clone()));
        let (tells, _told) = matrix_event_channel();
        let chats = AllQueues::default();
        let mut here = chats.in_room(&room);
        let telling = super::tells(
            client.clone(),
            session.outbox(),
            tells,
            chats.clone(),
            in_queue,
        );
        let telling = rt::spawn(telling);
        for _ in 0..3 {
            let news = rt::timeout(Duration::from_secs(15), here.changed()).await;
            news.expect("the chats are told");
            assert!(here.changed().now_or_never().is_none());
            // (Nobody else runs until the next wait.)
            session.hears(Input::TryAgain(room.clone()));
            session.hears(Input::Refused(room.clone()));
        }
        telling.abort();
    }

    /// The looks at the queues, by the room, and how long each of them takes.
    #[derive(Clone, Default)]
    struct Looks(Arc<Mutex<Vec<OwnedRoomId>>>);

    impl Looks {
        fn taking(
            &self,
            long: Duration,
        ) -> impl Fn(Client, OwnedRoomId) -> BoxFuture<'static, Option<InQueue>> + use<> {
            let all = self.0.clone();
            move |client, room| {
                all.lock().unwrap().push(room.clone());
                let looks = async move {
                    rt::sleep(long).await;
                    in_queue(client, room).await
                };
                looks.boxed()
            }
        }

        fn so_far(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    /// For a while already, so that the user is told. Nothing goes out of a room all the same.
    fn without_a_connection() -> (ByHand, GivenClock) {
        let clock = GivenClock::start();
        let session = ByHand::new(&watch::Sender::new(false), Duration::from_secs(3600));
        session.comes_back();
        session.hears(Input::NetworkGone);
        clock.pass(Duration::from_secs(60));
        (session, clock)
    }

    /// What waits in both rooms is said at once, and the chats know what they knew before.
    #[tokio::test(start_paused = true)]
    async fn nobody_waits_for_a_store_that_does_not_answer() {
        const NEVER: Duration = Duration::from_secs(1_000_000);
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let rooms = [ROOM, "!second:localhost"].map(|room| OwnedRoomId::try_from(room).unwrap());
        let (session, _clock) = without_a_connection();
        for room in &rooms {
            session.hears(Input::Wrote(room.clone()));
        }
        let (tells, mut told) = matrix_event_channel();
        let (chats, looks) = (AllQueues::default(), Looks::default());
        let votes = HashSet::from(["$poll:localhost".to_owned()]);
        let refused = Vec::new();
        chats.tell(&rooms[0], InQueue { refused, votes });
        let mut here = chats.in_room(&rooms[0]);
        let look = looks.taking(NEVER);
        let telling = super::tells(client, session.outbox(), tells, chats.clone(), look);
        let telling = rt::spawn(telling);

        let began = Instant::now();
        for _ in &rooms {
            match rt::timeout(AGAIN, told.recv()).await {
                Ok(Some(MatrixEvent::QueueWaits { held_up, .. })) => {
                    assert_eq!(held_up, Some(HeldUp::NoConnection));
                }
                _ => panic!("nothing is said"),
            }
        }
        assert!(began.elapsed().is_zero());
        assert_eq!(here.now().votes.len(), 1);
        rt::sleep(AGAIN * 5 / 2).await;
        assert_eq!(*looks.0.lock().unwrap(), rooms, "one after the other");
        rt::sleep(AGAIN).await;
        assert!(looks.so_far() > 2, "it is tried once more");
        assert_eq!(here.now().votes.len(), 1);
        telling.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_queue_is_looked_up_once_for_each_thing_that_happens_to_it() {
        let nowhere = Client::builder().homeserver_url("http://127.0.0.1:1");
        let client = nowhere.build().await.unwrap();
        let [room, other] =
            [ROOM, "!second:localhost"].map(|room| OwnedRoomId::try_from(room).unwrap());
        let (session, _clock) = without_a_connection();
        let (tells, _told) = matrix_event_channel();
        let looks = Looks::default();
        let look = looks.taking(Duration::ZERO);
        let telling = super::tells(client, session.outbox(), tells, AllQueues::default(), look);
        let telling = rt::spawn(telling);
        for n in 1..4 {
            session.hears(Input::Wrote(room.clone()));
            rt::sleep(AGAIN * 10).await;
            assert_eq!(looks.so_far(), n);
        }
        session.hears(Input::Wrote(other.clone()));
        rt::sleep(AGAIN * 10).await;
        assert_eq!(*looks.0.lock().unwrap(), [&*room, &*room, &*room, &*other]);
        telling.abort();
    }
}
