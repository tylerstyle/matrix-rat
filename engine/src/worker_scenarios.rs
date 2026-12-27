//! Scenarios of the Matrix worker in a real page: driven by its commands and events, as the app
//! drives it, on the browser's own stores, against a test homeserver. The server tests drive the
//! same worker natively, on SQLite, which keeps and drops other things than IndexedDB does.
//!
//! `web/check/scenarios.sh` builds and runs them. The feature `worker-scenarios` is for that
//! alone: no build of the app has this module.
#![expect(
    clippy::wildcard_enum_match_arm,
    reason = "a scenario looks at the few events that it is about"
)]

use std::path::PathBuf;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRoom, RoomPreset};
use matrix_sdk::ruma::api::client::state::get_state_event_for_key::v3::Request as StateOf;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::{OwnedUserId, UserId};

use crate::logsafe::kind;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, RoomCategory, RoomSummary,
    SecretStoreMode, WorkerOptions, spawn_with,
};
use crate::paths::Paths;
use crate::rt;
use crate::time::Instant;

/// How long a scenario waits for one step at most.
const AT_MOST: Duration = Duration::from_secs(40);

/// Whom a scenario is played with: two accounts of the test homeserver, made for this run.
#[derive(serde::Deserialize)]
struct Cast {
    homeserver: String,
    /// The user of the app.
    ann: Account,
    /// Somebody else, with a plain client of the SDK's.
    bob: Account,
}

#[derive(serde::Deserialize)]
struct Account {
    id: OwnedUserId,
    password: String,
}

/// Plays the scenario `name` with `cast` (a [`Cast`] in JSON). `Ok` if it went as it should; both
/// say what was seen, in words of the scenario's own.
pub async fn play(name: &str, cast: &str) -> Result<String, String> {
    let cast: Cast = serde_json::from_str(cast).map_err(|_| "the cast cannot be read")?;
    let mut app = App::start();
    let went = match name {
        "joins-a-lively-room" => joins_a_lively_room(&cast, &mut app).await,
        _ => Err("there is no scenario of this name".to_owned()),
    };
    // Also when it went wrong: what the worker still did would stand in the console, too.
    app.end().await;
    went
}

/// The worker as the page's shell starts it.
struct App {
    worker: MatrixHandle,
    events: MatrixEventRx,
}

impl App {
    fn start() -> Self {
        let paths = Paths {
            config_dir: PathBuf::new(),
            data_dir: PathBuf::new(),
            log_dir: PathBuf::new(),
            runtime_dir: PathBuf::new(),
            profile: "browser".to_owned(),
        };
        let options = WorkerOptions::app(SecretStoreMode::default(), false);
        let (worker, events) = spawn_with(paths, options);
        Self { worker, events }
    }

    async fn log_in(&mut self, homeserver: &str, account: &Account) -> Result<(), String> {
        self.worker.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.to_owned(),
            username: account.id.localpart().to_owned(),
            password: account.password.clone().into(),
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

    async fn end(self) {
        self.worker.shut_down();
        let _ = rt::timeout(AT_MOST, self.worker.stopped()).await;
    }
}

async fn log_in_elsewhere(homeserver: &str, account: &Account) -> Result<Client, String> {
    let client = Client::builder().homeserver_url(homeserver).build().await;
    let client = client.map_err(|err| format!("a client: {}", kind(&err)))?;
    let auth = client.matrix_auth();
    let login = auth.login_username(&account.id, &account.password);
    let login = login.send().await;
    login.map_err(|err| format!("a login elsewhere: {}", kind(&err)))?;
    let synced = client.sync_once(Default::default()).await;
    synced.map_err(|err| format!("a sync elsewhere: {}", kind(&err)))?;
    Ok(client)
}

/// The room `id` in the room list that `event` brings.
fn listed(event: MatrixEvent, id: &str) -> Option<RoomSummary> {
    match event {
        MatrixEvent::Rooms(rooms) => rooms.into_iter().find(|room| room.id == id),
        _ => None,
    }
}

/// Whether `who` is in the room, as the server has it.
async fn is_in(client: &Client, room: &matrix_sdk::Room, who: &UserId) -> bool {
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

/// Bob writes in a room, one message after the other, and ann joins it meanwhile, on his
/// invitation. The first she is told of is the first one he wrote after that, and nothing of what
/// he wrote since the invitation, which comes with the join.
///
/// (Natively: `what_was_written_before_we_joined_is_not_told_on_a_server`.)
async fn joins_a_lively_room(cast: &Cast, app: &mut App) -> Result<String, String> {
    const BEFORE: usize = 12;
    const AFTER: [&str; 3] = ["after 0", "after 1", "after 2"];
    let bob = log_in_elsewhere(&cast.homeserver, &cast.bob).await?;
    app.log_in(&cast.homeserver, &cast.ann).await?;

    let mut create = CreateRoom::new();
    create.name = Some("Lively".to_owned());
    // (Who comes later sees what was written before.)
    create.preset = Some(RoomPreset::PrivateChat);
    let room = bob.create_room(create).await;
    let room = room.map_err(|err| format!("a room: {}", kind(&err)))?;
    let id = room.room_id().to_string();
    let say = async |body: String| {
        let sent = room.send(RoomMessageEventContent::text_plain(body)).await;
        sent.map(drop)
            .map_err(|err| format!("a message: {}", kind(&err)))
    };
    let invited = room.invite_user_by_id(&cast.ann.id).await;
    invited.map_err(|err| format!("the invitation: {}", kind(&err)))?;
    let is_invitation = |event| {
        let room = listed(event, &id)?;
        (room.category == RoomCategory::Invite).then_some(())
    };
    app.until("the invitation", is_invitation).await?;
    for n in 0..BEFORE {
        say(format!("before {n}")).await?;
    }
    app.worker.send(MatrixCmd::Join {
        room_id: id.clone(),
    });
    let joined = async {
        while !is_in(&bob, &room, &cast.ann.id).await {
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
