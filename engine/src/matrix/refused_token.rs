//! What was refused because the session's token was over goes out in the next session.
//!
//! The server can end a session while a message is on its way: that one is refused with
//! everything else (401), before anybody has stopped the queues. The SDK parks it, with the
//! reason as a mark ([`QueueWedgeError::ExpiredAccessToken`]), and what was written after it in
//! the room waits behind it. The SDK takes this mark off itself, but only where the token is
//! renewed. A login with the password renews none, it brings another one, and the queues hear
//! nothing of that. The message would wait for the user to try it again, with nothing wrong
//! with it, and the room with it.
//!
//! So the mark is taken off wherever a session begins ([`take_marks_off`]). Not only after a
//! login: the app may have been closed in between. If the token is still no good, the message is
//! refused once more and has its mark again. Any other mark stays, for there the user has to
//! decide: the server did not want the message, say, or it could not be encrypted.
//!
//! It is done in the store, before a queue runs and before a room is open: the SDK reads the
//! marks there when it first needs them, and has none of its own until then. A file is more than
//! one request, each upload and then the message, and each can have the mark: all are looked at.

use std::time::Duration;

use matrix_sdk::ruma::RoomId;
use matrix_sdk::{Client, QueueWedgeError, StoreError};

use crate::{logsafe, rt};

/// So long the start of a session waits for this. What is left then has its mark until the next
/// start, or until the user tries it again.
const LIMIT: Duration = Duration::from_secs(5);

/// Takes the mark off all that waits in the store of `client`. Once it is `fenced`, nothing is
/// written there any more, nor read.
pub(super) async fn take_marks_off(client: &Client, fenced: &(dyn Fn() -> bool + Sync)) {
    if fenced() {
        return;
    }
    let every_room = async {
        let rooms = client
            .state_store()
            .load_rooms_with_unsent_requests()
            .await?;
        let mut failed = None;
        for room in rooms {
            if fenced() {
                break;
            }
            // (One room that cannot be read does not keep the others back.)
            failed = in_room(client, &room, fenced).await.err().or(failed);
        }
        failed.map_or(Ok(()), Err)
    };
    let why = match rt::timeout(LIMIT, every_room).await {
        Ok(Ok(())) => return,
        Ok(Err(err)) => logsafe::kind(&err),
        Err(_) => logsafe::TIMED_OUT,
    };
    tracing::warn!(%why, "could not free all that was refused with an old token");
}

async fn in_room(
    client: &Client,
    room: &RoomId,
    fenced: &(dyn Fn() -> bool + Sync),
) -> Result<(), StoreError> {
    let store = client.state_store();
    for request in store.load_send_queue_requests(room).await? {
        if !matches!(request.error, Some(QueueWedgeError::ExpiredAccessToken)) {
            continue;
        }
        if fenced() {
            break;
        }
        store
            .update_send_queue_request_status(room, &request.transaction_id, None)
            .await?;
    }
    Ok(())
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedTransactionId, room_id};
    use matrix_sdk_base::store::{QueuedRequestKind, SerializableEventContent};
    use serde_json::json;

    use super::*;
    use crate::matrix::spaces::fake;

    fn text() -> QueuedRequestKind {
        let content = RoomMessageEventContent::text_plain("hello");
        let content = AnyMessageLikeEventContent::RoomMessage(content);
        SerializableEventContent::new(&content).unwrap().into()
    }

    fn upload() -> QueuedRequestKind {
        QueuedRequestKind::MediaUpload {
            content_type: "text/plain".to_owned(),
            cache_key: MediaRequestParameters {
                source: MediaSource::Plain("mxc://localhost/waits".into()),
                format: MediaFormat::File,
            },
            thumbnail_source: None,
            related_to: "the message".into(),
        }
    }

    /// The marks there are in `room`, by the words of the SDK, in the order of its queue.
    async fn marks(client: &Client, room: &RoomId) -> Vec<Option<String>> {
        let store = client.state_store();
        let requests = store.load_send_queue_requests(room).await.unwrap();
        let mark = |error: QueueWedgeError| error.to_string();
        let marks = requests.into_iter().map(|request| request.error.map(mark));
        marks.collect()
    }

    fn rooms() -> [&'static RoomId; 2] {
        [room_id!("!one:localhost"), room_id!("!two:localhost")]
    }

    /// The same waits in each of the [`rooms`]: two with the mark of an old token, then the others.
    async fn waiting() -> (fake::Server, Client) {
        let server = fake::Server::start(json!({})).await;
        let client = fake::client(&server).await;
        let store = client.state_store();
        let old_token = || Some(QueueWedgeError::ExpiredAccessToken);
        let refused = || {
            Some(QueueWedgeError::GenericApiError {
                msg: "no".to_owned(),
            })
        };
        for room in rooms() {
            let queue = [
                (upload(), old_token()),
                (text(), old_token()),
                (text(), refused()),
                (text(), Some(QueueWedgeError::MissingMediaContent)),
                (text(), None),
            ];
            for (at, (kind, mark)) in queue.into_iter().enumerate() {
                let id = OwnedTransactionId::from(format!("request{at}"));
                let now = MilliSecondsSinceUnixEpoch::now();
                let saved = store.save_send_queue_request(room, id.clone(), now, kind, 0);
                saved.await.unwrap();
                let marked = store.update_send_queue_request_status(room, &id, mark);
                marked.await.unwrap();
            }
        }
        (server, client)
    }

    /// In each room, and at an upload as at a message; any other mark stays.
    #[tokio::test]
    async fn only_the_mark_of_an_old_token_is_taken_off() {
        let (_server, client) = waiting().await;
        let mut expected = marks(&client, rooms()[0]).await;
        assert_eq!(expected.iter().flatten().count(), 4);
        take_marks_off(&client, &|| false).await;
        expected[..2].fill(None);
        for room in rooms() {
            assert_eq!(marks(&client, room).await, expected);
        }
    }

    /// It is looked at in the beginning, at each room and before each mark. Of the eight marks
    /// there are, so many are left if it goes up at each of these looks, and if it never does.
    #[tokio::test]
    async fn no_mark_is_taken_off_once_the_fence_is_up() {
        for (goes_up_at, left) in (1..).zip([8, 8, 8, 7, 6, 6, 5, 4]) {
            let (_server, client) = waiting().await;
            let looks = AtomicUsize::new(0);
            let fenced = || looks.fetch_add(1, Ordering::SeqCst) + 1 >= goes_up_at;
            take_marks_off(&client, &fenced).await;
            let mut there = 0;
            for room in rooms() {
                there += marks(&client, room).await.iter().flatten().count();
            }
            assert_eq!(there, left, "up at look {goes_up_at}");
        }
    }
}
