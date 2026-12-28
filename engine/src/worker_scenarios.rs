//! Scenarios of the Matrix worker, driven by its commands and events, as the app drives it,
//! against a test homeserver. What a server test plays, too, is here; [`browser`] has what is for
//! a real page alone, and plays all of them there, on the browser's own stores: IndexedDB keeps
//! and drops other things than SQLite does.
//!
//! `web/check/scenarios.sh` builds and runs them. The feature `worker-scenarios` is for that
//! alone: no build of the app has this module.
#![cfg_attr(
    not(test),
    expect(
        clippy::wildcard_enum_match_arm,
        reason = "a scenario looks at the few events that it is about"
    )
)]

use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRoom, RoomPreset};
use matrix_sdk::ruma::api::client::state::get_state_event_for_key::v3::Request as StateOf;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::events::{InitialStateEvent, StateEventType};
use matrix_sdk::{Client, Room};

use crate::logsafe::kind;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, RoomCategory, RoomSummary,
};
use crate::rt;
use crate::time::Instant;

#[cfg(target_family = "wasm")]
mod browser;
#[cfg(target_family = "wasm")]
pub use browser::play;
mod sending;
pub(crate) use sending::sends_in_order;

/// How long a scenario waits for one step at most.
const AT_MOST: Duration = Duration::from_secs(40);

/// The worker, as the app has it.
pub(crate) struct App {
    pub(crate) worker: MatrixHandle,
    pub(crate) events: MatrixEventRx,
}

impl App {
    /// Logs in with a password, until the app has caught up.
    pub(crate) async fn log_in(
        &mut self,
        homeserver: &str,
        name: &str,
        password: &str,
    ) -> Result<(), String> {
        self.worker.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.to_owned(),
            username: name.to_owned(),
            password: password.to_owned().into(),
        });
        let caught_up = self.until("the app to catch up", |event| match event {
            MatrixEvent::CaughtUp => Some(Ok(())),
            MatrixEvent::LoginFailed(_) => Some(Err("the login failed".to_owned())),
            _ => None,
        });
        caught_up.await?
    }

    /// Waits for an event of which `look` makes something.
    async fn until<T>(
        &mut self,
        what: &str,
        mut look: impl FnMut(MatrixEvent) -> Option<T>,
    ) -> Result<T, String> {
        let found = async {
            while let Some(event) = self.events.recv().await {
                if let Some(found) = look(event) {
                    return Ok(found);
                }
            }
            Err(format!("the worker stopped before {what}"))
        };
        let ended = rt::timeout(AT_MOST, found).await;
        ended.unwrap_or_else(|_| Err(format!("waited too long for {what}")))
    }

    pub(crate) async fn end(self) {
        self.worker.shut_down();
        let _ = rt::timeout(AT_MOST, self.worker.stopped()).await;
    }
}

/// The room `id` in the room list that `event` brings.
fn listed(event: MatrixEvent, id: &str) -> Option<RoomSummary> {
    match event {
        MatrixEvent::Rooms(rooms) => rooms.into_iter().find(|room| room.id == id),
        _ => None,
    }
}

async fn make_room(client: &Client, request: CreateRoom) -> Result<Room, String> {
    let room = client.create_room(request).await;
    room.map_err(|err| format!("a room: {}", kind(&err)))
}

async fn encrypted_room(client: &Client) -> Result<Room, String> {
    let mut create = CreateRoom::new();
    create.preset = Some(RoomPreset::PrivateChat);
    let encrypted = RoomEncryptionEventContent::with_recommended_defaults();
    create.initial_state = vec![InitialStateEvent::with_empty_state_key(encrypted).to_raw_any()];
    make_room(client, create).await
}

/// Invites ann, until her app has the invitation.
async fn invite(room: &Room, ann: &UserId, app: &mut App) -> Result<(), String> {
    let invited = room.invite_user_by_id(ann).await;
    invited.map_err(|err| format!("the invitation: {}", kind(&err)))?;
    let is_invitation = |event| {
        let room = listed(event, room.room_id().as_str())?;
        (room.category == RoomCategory::Invite).then_some(())
    };
    app.until("the invitation", is_invitation).await
}

async fn joins(app: &mut App, id: &str) -> Result<(), String> {
    app.worker.send(MatrixCmd::Join {
        room_id: id.to_owned(),
    });
    let is_joined = |event| {
        let room = listed(event, id)?;
        (room.category != RoomCategory::Invite).then_some(())
    };
    app.until("the join", is_joined).await
}

/// Opens a room that the app is in.
async fn open(app: &mut App, id: &str) -> Result<(), String> {
    app.worker.send(MatrixCmd::OpenRoom {
        room_id: id.to_owned(),
        generation: 1,
    });
    let is_open = |event| matches!(event, MatrixEvent::Timeline { .. }).then_some(());
    app.until("the open room", is_open).await
}

/// Whether `who` is in the room, as the server has it.
async fn is_in(client: &Client, room: &Room, who: &UserId) -> bool {
    let member = StateEventType::RoomMember;
    let member = StateOf::new(room.room_id().to_owned(), member, who.to_string());
    let Ok(answer) = client.send(member).await else {
        return false;
    };
    let member = serde_json::from_str(answer.event_or_content.get());
    // (A server may answer with the whole event.)
    member.is_ok_and(|member: serde_json::Value| {
        let content = member.get("content").unwrap_or(&member);
        content.get("membership").is_some_and(|is| is == "join")
    })
}

/// Bob writes in a new room, one message after the other, and ann, who has the app, joins it
/// meanwhile, on his invitation. She is told of what he writes from then on, and counts that.
/// (What he wrote since the invitation comes with the join.)
///
/// Played natively, too: `what_was_written_before_we_joined_is_not_told_on_a_server`.
pub(crate) async fn joins_a_lively_room(
    app: &mut App,
    ann: &UserId,
    bob: &Client,
) -> Result<String, String> {
    const BEFORE: usize = 12;
    const AFTER: [&str; 3] = ["after 0", "after 1", "after 2"];
    let mut create = CreateRoom::new();
    create.name = Some("Lively".to_owned());
    // (Who comes later sees what was written before.)
    create.preset = Some(RoomPreset::PrivateChat);
    let room = make_room(bob, create).await?;
    let id = room.room_id().to_string();
    let say = async |body: String| {
        let sent = room.send(RoomMessageEventContent::text_plain(body)).await;
        sent.map(drop)
            .map_err(|err| format!("a message: {}", kind(&err)))
    };
    invite(&room, ann, app).await?;
    for n in 0..BEFORE {
        say(format!("before {n}")).await?;
    }
    app.worker.send(MatrixCmd::Join {
        room_id: id.clone(),
    });
    // Bob goes on as soon as she is in, as the server has it. (His client would ask it once only.)
    let joined = async {
        while !is_in(bob, &room, ann).await {
            rt::sleep(Duration::from_millis(50)).await;
        }
    };
    let ended = rt::timeout(AT_MOST, joined).await;
    ended.map_err(|_| "waited too long for the join".to_owned())?;
    for body in AFTER {
        say(body.to_owned()).await?;
    }

    let (mut told, mut counted) = (Vec::new(), 0);
    let mut end = Instant::now() + Duration::from_secs(20);
    let mut done = false;
    while let Ok(event) = rt::timeout_at(end, app.events.recv()).await {
        match event.ok_or("the worker stopped")? {
            MatrixEvent::Notice(notice) | MatrixEvent::LateNotice(notice)
                if notice.room_id == id =>
            {
                // (The invitation has nobody's words.)
                told.extend((!notice.sender.is_empty()).then_some(notice.body));
            }
            event => counted = listed(event, &id).map_or(counted, |room| room.notifications),
        }
        // Then a moment longer: that was all.
        if !done && told.len() >= AFTER.len() && counted >= 3 {
            done = true;
            end = Instant::now() + Duration::from_secs(2);
        }
    }
    let seen = format!("told {told:?}, counted {counted}");
    if told == AFTER && counted == 3 {
        Ok(seen)
    } else {
        Err(seen)
    }
}
