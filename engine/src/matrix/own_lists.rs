//! Lists that the account keeps in one event each (`m.ignored_user_list`, `m.direct`),
//! changed one entry at a time.
//!
//! To change one entry all of the event is sent. So a change is made in what the server has at
//! that moment, never in what the store has: that can be behind another device of the user's,
//! and right after a login it has nothing yet, so that sending it would empty the list. It is
//! changed as the JSON it is: what this client does not know stays.
//!
//! Between the answer and what is sent then another device can still change the list, and that
//! is lost: Matrix cannot be told to take an event only in place of a certain other one. So
//! nothing is done in between, and what the server did not take is not sent once more by
//! itself. Changes made here wait for each other: that is up to who asks for them.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::api::client::config::{get_global_account_data, set_global_account_data};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::GlobalAccountDataEventType;
use matrix_sdk::ruma::serde::Raw;
use serde_json::{Map, Value};

use super::manage::{Failed, explain, failed};
use super::requests::TOO_SLOW;
use crate::{logsafe, rt};

/// How long the server gets to say what is on a list.
const ASK: Duration = Duration::from_secs(10);
/// The longest list that is changed here, in bytes. One of thousands of people or chats has a
/// few hundred thousand.
const MAX_JSON: usize = 4 * 1024 * 1024;

/// What such an event holds, as it came.
pub(super) type List = Map<String, Value>;

/// Why a list was not changed.
pub(super) enum NotChanged {
    /// The server did not hand it out: nothing was sent.
    NotHad(matrix_sdk::Error),
    /// The same, since it did not answer within [`ASK`].
    Late,
    /// What the server has is no list that is understood here: it is left alone.
    Unreadable,
    /// The server did not take the change, or did not say so.
    NotTaken(matrix_sdk::Error),
}

impl NotChanged {
    /// For the user, after a "could not …:" of the asker's own. The log gets a line too.
    pub fn told(&self) -> String {
        let (why, said) = match self {
            Self::NotHad(err) | Self::NotTaken(err) => (logsafe::kind(err), explain(err)),
            Self::Late => (logsafe::TIMED_OUT, String::new()),
            Self::Unreadable => {
                tracing::warn!("a list of the account could not be read");
                return "the list on the server could not be read".to_owned();
            }
        };
        tracing::warn!(%why, "could not change a list of the account");
        if why.timed_out() {
            TOO_SLOW.to_owned()
        } else {
            said
        }
    }

    /// "Could not `what`: …".
    pub fn failed(self, what: &'static str) -> Failed {
        match self {
            // Here the server may have taken it all the same.
            Self::NotTaken(err) => failed(what, &err),
            Self::NotHad(_) | Self::Late | Self::Unreadable => {
                format!("Could not {what}: {}", self.told()).into()
            }
        }
    }
}

/// Makes the change `edit` in the list `kind` that the server has, and gives the list as it is
/// then. An `edit` that gives `None` does not understand the list. Nothing is sent where it
/// changes nothing.
pub(super) async fn change(
    client: &Client,
    kind: GlobalAccountDataEventType,
    edit: impl FnOnce(&mut List) -> Option<()>,
) -> Result<List, NotChanged> {
    let own = client.user_id().ok_or(NotChanged::NotHad(
        matrix_sdk::Error::AuthenticationRequired,
    ))?;
    let ask = get_global_account_data::v3::Request::new(own.to_owned(), kind.clone());
    let before = match rt::timeout(ASK, client.send(ask)).await {
        Ok(Ok(answer)) => read(answer.account_data.json().get()).ok_or(NotChanged::Unreadable)?,
        // Nothing was ever kept there.
        Ok(Err(err)) if err.client_api_error_kind() == Some(&ErrorKind::NotFound) => List::new(),
        Ok(Err(err)) => return Err(NotChanged::NotHad(err.into())),
        Err(_) => return Err(NotChanged::Late),
    };
    let mut list = before.clone();
    edit(&mut list).ok_or(NotChanged::Unreadable)?;
    if list != before {
        let content = Raw::new(&list).map_err(|_| NotChanged::Unreadable)?;
        let send = set_global_account_data::v3::Request::new_raw(
            own.to_owned(),
            kind,
            content.cast_unchecked(),
        );
        let once = client.request_config().disable_retry();
        let sent = client.send(send).with_request_config(once).await;
        sent.map_err(|err| NotChanged::NotTaken(err.into()))?;
    }
    Ok(list)
}

fn read(content: &str) -> Option<List> {
    if content.len() > MAX_JSON {
        return None;
    }
    serde_json::from_str(content).ok()
}

/// Puts `room` into the list of direct chats (`m.direct`) as one with each of `people`, or
/// takes it out from everybody's.
pub(super) fn mark_direct(list: &mut List, room: &RoomId, people: Option<&[String]>) -> Option<()> {
    let is_it = |chat: &Value| chat.as_str() == Some(room.as_str());
    let Some(people) = people else {
        list.retain(|_, chats| {
            let Some(chats) = chats.as_array_mut() else {
                return true;
            };
            let before = chats.len();
            chats.retain(|chat| !is_it(chat));
            // Somebody with whom there is no other chat is not kept.
            chats.len() == before || !chats.is_empty()
        });
        return Some(());
    };
    for person in people {
        let chats = list
            .entry(person.as_str())
            .or_insert_with(|| Vec::<Value>::new().into())
            .as_array_mut()?;
        if !chats.iter().any(is_it) {
            chats.push(room.as_str().into());
        }
    }
    Some(())
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod testing {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::matrix::spaces::fake::{Reply, Server};

    /// A server with one list of the account.
    pub struct Account {
        pub server: Server,
    }

    impl Account {
        /// Its sync tells of `rooms`, and of `synced` as the list `kind` if there is one. Asked
        /// for the list it answers `now`, until another is sent. What it has when it is asked
        /// is a moment on its way.
        pub async fn new(kind: &str, rooms: Value, synced: Option<Value>, now: Reply) -> Self {
            let told = synced.map(|content| json!({ "type": kind, "content": content }));
            let sync = json!({
                "next_batch": "s1",
                "rooms": rooms,
                "account_data": { "events": told.into_iter().collect::<Vec<_>>() },
            });
            let (sync, list) = (sync.to_string(), format!("/account_data/{kind}"));
            let now = Arc::new(Mutex::new(now));
            let answer = move |request: &crate::matrix::spaces::fake::Request| {
                if request.path.ends_with("/sync") {
                    return Some(Reply::Json(sync.clone()));
                }
                if request.path.ends_with("/members") {
                    return Some(Reply::Json(r#"{"chunk":[]}"#.to_owned()));
                }
                if !request.path.ends_with(&list) {
                    return None;
                }
                let mut now = now.lock().unwrap();
                if request.method == "PUT" {
                    *now = Reply::Json(request.body.clone());
                    return None;
                }
                Some(match &*now {
                    Reply::Json(list) => Reply::Late(list.clone()),
                    other => other.clone(),
                })
            };
            let server = Server::answering(json!({}), Box::new(answer)).await;
            Self { server }
        }

        /// The lists that were sent, in order.
        pub fn sent(&self) -> Vec<Value> {
            let requests = self.server.requests().into_iter();
            requests
                .filter(|request| {
                    request.method == "PUT" && request.path.contains("/account_data/")
                })
                .map(|request| serde_json::from_str(&request.body).unwrap())
                .collect()
        }
    }

    /// What a server says that has no such list.
    pub fn none_there() -> Reply {
        Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":""}"#.to_owned())
    }

    /// Answers that tell nothing of the list, with what the user is told then.
    pub fn no_list() -> Vec<(Reply, &'static str)> {
        let refused = r#"{"errcode":"M_FORBIDDEN","error":""}"#.to_owned();
        vec![
            (Reply::Status(403, refused), "not allowed"),
            (Reply::Json("[]".to_owned()), "could not be read"),
        ]
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_direct_chat_is_marked_and_unmarked_and_the_rest_of_the_list_stays_as_it_came() {
        let room = room_id!("!new:x");
        let after = |list: Value, people: Option<&[&str]>| {
            let mut list = read(&list.to_string())?;
            let people: Option<Vec<String>> =
                people.map(|people| people.iter().map(|&who| who.to_owned()).collect());
            mark_direct(&mut list, room, people.as_deref())?;
            Some(Value::from(list))
        };
        let list = json!({
            "@bob:x": ["!old:x"], "@carol:x": ["!c:x", 7], "@dave:x": [], "odd": { "a": 1 },
        });
        let marked = json!({
            "@bob:x": ["!old:x", "!new:x"], "@carol:x": ["!c:x", 7], "@dave:x": [],
            "odd": { "a": 1 }, "@erin:x": ["!new:x"],
        });
        let both: &[&str] = &["@bob:x", "@erin:x"];
        assert_eq!(after(list.clone(), Some(both)), Some(marked.clone()));
        assert_eq!(after(marked.clone(), Some(both)), Some(marked.clone()));
        assert_eq!(after(marked, None), Some(list.clone()));
        assert_eq!(after(list.clone(), None), Some(list.clone()));
        // Chats with somebody that are no list cannot get one more.
        assert_eq!(after(list, Some(&["odd"])), None);
    }
}
