//! A room's state as the server has it now, asked for one event at a time: for what the
//! store does not have, or may have too old.
//!
//! Each question is one request, with the client's own retry ([`super::requests`]) and a
//! limit for all of it. What an answer means, and what is done without one, is up to who
//! asks.

use std::fmt;
use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::client::state::get_state_event_for_key::v3::{
    Request, Response, StateEventFormat,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::member::RoomMemberEventContent;
use matrix_sdk::ruma::events::{AnyStateEvent, AnyStateEventContent, StateEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::{HttpError, Room};

use super::manage::failed;
use super::requests;
use crate::logsafe::{self, Why};
use crate::rt;

/// Why there is no event to give.
pub(super) enum NoState {
    /// The server says that the room has none (`M_NOT_FOUND`), in these words.
    NotThere(HttpError),
    /// It refused, could not be reached, or sent what is no answer.
    Failed(HttpError),
    /// It did not answer within the limit.
    Late,
}

impl NoState {
    /// For the log.
    pub fn why(&self) -> Why {
        match self {
            Self::NotThere(err) | Self::Failed(err) => logsafe::kind(err),
            Self::Late => logsafe::TIMED_OUT,
        }
    }

    /// For the user: could not `what`, and why. The log gets a line too.
    pub fn told(self, what: &'static str) -> String {
        match self {
            Self::NotThere(err) | Self::Failed(err) => failed(what, &err.into()).could_not(),
            Self::Late => requests::late(what),
        }
    }
}

/// Hand-written: the server's words stay out of logs.
impl fmt::Debug for NoState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NoState({})", self.why())
    }
}

/// How long the server gets to say whether a room is encrypted: windows and files wait for it.
pub(super) const ENCRYPTED: Duration = Duration::from_secs(5);

/// Whether `room` is encrypted, or `None` where nobody says. The server is only asked about
/// a room of which the store does not know it, as just after joining.
pub(super) async fn encrypted(room: &Room) -> Option<bool> {
    let why = match rt::timeout(ENCRYPTED, room.latest_encryption_state()).await {
        Ok(Ok(state)) => return (!state.is_unknown()).then(|| state.is_encrypted()),
        Ok(Err(err)) => logsafe::kind(&err),
        Err(_) => logsafe::TIMED_OUT,
    };
    tracing::debug!(%why, "could not tell whether a room is encrypted");
    None
}

/// The content of the state event `kind` with the state key `key` in `room`.
pub(super) async fn state(
    room: &Room,
    kind: StateEventType,
    key: &str,
    limit: Duration,
) -> Result<Raw<AnyStateEventContent>, NoState> {
    let request = Request::new(room.room_id().to_owned(), kind, key.to_owned());
    Ok(answer(room, request, limit).await?.into_content())
}

/// The state event `kind` with the state key `key` in `room`, whole: who sent it is not in its
/// content.
pub(super) async fn event(
    room: &Room,
    kind: StateEventType,
    key: &str,
    limit: Duration,
) -> Result<Raw<AnyStateEvent>, NoState> {
    let mut request = Request::new(room.room_id().to_owned(), kind, key.to_owned());
    request.format = StateEventFormat::Event;
    Ok(answer(room, request, limit).await?.into_event())
}

async fn answer(room: &Room, request: Request, limit: Duration) -> Result<Response, NoState> {
    match rt::timeout(limit, room.client().send(request)).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(err)) if err.client_api_error_kind() == Some(&ErrorKind::NotFound) => {
            Err(NoState::NotThere(err))
        }
        Ok(Err(err)) => Err(NoState::Failed(err)),
        Err(_) => Err(NoState::Late),
    }
}

/// The content of `user`'s member event in `room`; [`NoState::NotThere`] if they never had
/// to do with it.
pub(super) async fn member(
    room: &Room,
    user: &UserId,
    limit: Duration,
) -> Result<Raw<RoomMemberEventContent>, NoState> {
    let content = state(room, StateEventType::RoomMember, user.as_str(), limit).await?;
    Ok(content.cast_unchecked())
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::matrix::requests::TOO_SLOW;
    use crate::matrix::spaces::fake::{self, Reply};

    const ROOM: &str = "!room:localhost";
    const LIMIT: Duration = Duration::from_secs(7);

    async fn room_on(answer: Reply) -> (fake::Server, Room) {
        let server = fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, Vec::new()) } }),
            Box::new(move |request| request.path.contains("/state/").then(|| answer.clone())),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let room = client.get_room(ROOM.try_into().unwrap()).unwrap();
        (server, room)
    }

    /// The questions `server` was asked about the room's state.
    fn asked(server: &fake::Server) -> Vec<String> {
        let requests = server.requests().into_iter();
        requests
            .filter(|request| request.method == "GET")
            .filter_map(|request| Some(request.path.split_once("/state/")?.1.to_owned()))
            .collect()
    }

    #[tokio::test]
    async fn an_event_is_asked_for_once_by_its_kind_and_key() {
        let (server, room) = room_on(Reply::Json(r#"{"membership":"ban","x":7}"#.into())).await;
        let content = state(&room, "org.example.kind".into(), "a key", LIMIT).await;
        assert_eq!(
            content.unwrap().json().get(),
            r#"{"membership":"ban","x":7}"#
        );
        let bob = <&UserId>::try_from("@bob:localhost").unwrap();
        let content = member(&room, bob, LIMIT).await.unwrap();
        assert_eq!(content.deserialize().unwrap().membership.as_str(), "ban");
        assert_eq!(
            asked(&server),
            ["org.example.kind/a key", "m.room.member/@bob:localhost"]
        );
    }

    #[tokio::test]
    async fn an_event_that_is_not_there_is_told_from_an_answer_that_did_not_come() {
        let error = |status: u16, code: &str| {
            let body = json!({ "errcode": code, "error": "Secret words." });
            Reply::Status(status, body.to_string())
        };
        for (answer, there_is_none, log, said) in [
            (
                error(404, "M_NOT_FOUND"),
                true,
                "HTTP 404 M_NOT_FOUND",
                "Could not look: not found (Secret words.)",
            ),
            (
                error(404, "M_UNRECOGNIZED"),
                false,
                "HTTP 404 M_UNRECOGNIZED",
                "Could not look: Secret words.",
            ),
            (
                error(403, "M_FORBIDDEN"),
                false,
                "HTTP 403 M_FORBIDDEN",
                "Could not look: not allowed (Secret words.)",
            ),
        ] {
            let (server, room) = room_on(answer).await;
            let no = state(&room, StateEventType::RoomTopic, "", LIMIT)
                .await
                .unwrap_err();
            assert_eq!(matches!(no, NoState::NotThere(_)), there_is_none, "{no:?}");
            assert_eq!(no.why().to_string(), log);
            assert_eq!(format!("{no:?}"), format!("NoState({log})"));
            assert_eq!(no.told("look"), said);
            assert_eq!(asked(&server).len(), 1);
        }
    }

    #[tokio::test]
    async fn a_server_that_does_not_answer_is_given_up_after_the_limit() {
        let (_server, room) = room_on(Reply::Never).await;
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let began = tokio::time::Instant::now();
        let asking = state(&room, StateEventType::RoomTopic, "", LIMIT);
        let no = tokio::time::timeout(LIMIT * 10, asking)
            .await
            .expect("waited for ever")
            .unwrap_err();
        assert!(matches!(no, NoState::Late), "{no:?}");
        assert!(began.elapsed() < LIMIT + Duration::from_secs(1));
        assert_eq!(no.told("look"), format!("Could not look: {TOO_SLOW}"));
    }
}
