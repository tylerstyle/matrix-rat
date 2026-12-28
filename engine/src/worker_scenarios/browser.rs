//! The scenarios in a real page, whose driver (`web/check/scenarios.mjs`) has the browser and the
//! way to the homeserver in its hands.

use std::collections::BTreeSet;
use std::path::PathBuf;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::api::client::uiaa::{
    AuthData, MatrixUserIdentifier, Password, UserIdentifier,
};
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::{OwnedDeviceId, OwnedUserId, RoomId};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use super::*;
use crate::matrix::{
    LastDraft, OwnKeys, Queued, SecretStoreMode, Waited, WorkerOptions, spawn_with,
};
use crate::model::{ItemRef, Message, MsgKind};
use crate::paths::Paths;

/// Whom a scenario is played with: two accounts of the test homeserver, made for this run.
#[derive(serde::Deserialize)]
struct Cast {
    /// The homeserver's address for the app: the driver can cut this way (see [`stage`]).
    homeserver: String,
    /// Its address for everybody else.
    elsewhere: String,
    /// The user of the app.
    ann: Account,
    /// Somebody else.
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
    let mut app = start();
    let went = match name {
        "joins-a-lively-room" => lively_room(&cast, &mut app).await,
        "written-while-offline" => written_while_offline(&cast, &mut app).await,
        "logs-out" => logs_out(&cast, &mut app).await,
        "logs-in-after" => logs_in_after(&cast, &mut app).await,
        "ends-as-two-wait" => ends_as_two_wait(&cast, &mut app).await,
        "another-in-between" => another_in_between(&cast, &mut app).await,
        "logs-in-again" => logs_in_again(&cast, &mut app).await,
        "starts-once-more" => starts_once_more(&cast, &mut app).await,
        "begins-three" => begins_three(&cast, &mut app).await,
        "ends-unopened" => ends_unopened(&cast, &mut app).await,
        "finds-all-three" => finds_all_three(&cast, &mut app).await,
        "starts-with-all-three" => starts_with_all_three(&cast, &mut app).await,
        "expires-as-two-wait" => expires_as_two_wait(&cast, &mut app).await,
        "says-so-and-sends" => says_so_and_sends(&cast, &mut app).await,
        "forgotten-and-kept" => forgotten_and_kept(&cast, &mut app).await,
        "starts-with-its-keys" => starts_with_its_keys(&cast, &mut app).await,
        _ => Err("there is no scenario of this name".to_owned()),
    };
    // Also when it went wrong: what the worker still did would stand in the console, too.
    app.end().await;
    went
}

/// Asks the driver for what the page cannot do: to `cut` the app's way to the homeserver, to
/// `mend` it, to `look` at what the browser keeps, to answer the app as a server that made it
/// `forget` its session, though not its device, or to wait until it has `looked` for its keys.
async fn stage(what: &str) -> Result<(), String> {
    let window = web_sys::window().ok_or("there is no window")?;
    let said = JsFuture::from(window.fetch_with_str(&format!("/stage/{what}"))).await;
    let said = said.ok().and_then(|said| said.dyn_into().ok());
    let done = said.is_some_and(|said: web_sys::Response| said.ok());
    done.then_some(())
        .ok_or_else(|| format!("the driver did not {what}"))
}

/// The worker as the page's shell starts it.
fn start() -> App {
    let paths = Paths {
        config_dir: PathBuf::new(),
        data_dir: PathBuf::new(),
        log_dir: PathBuf::new(),
        runtime_dir: PathBuf::new(),
        profile: "browser".to_owned(),
    };
    let options = WorkerOptions::app(SecretStoreMode::default(), false);
    let (worker, events) = spawn_with(paths, options);
    App { worker, events }
}

async fn log_in(app: &mut App, cast: &Cast, account: &Account) -> Result<(), String> {
    let name = account.id.localpart();
    app.log_in(&cast.homeserver, name, &account.password).await
}

/// The account on one more device, with a plain client of the SDK's that has synced once.
async fn log_in_elsewhere(cast: &Cast, account: &Account) -> Result<Client, String> {
    let client = Client::builder().homeserver_url(&cast.elsewhere).build();
    let client = client.await;
    let client = client.map_err(|err| format!("a client: {}", kind(&err)))?;
    let auth = client.matrix_auth();
    let login = auth.login_username(&account.id, &account.password);
    let login = login.send().await;
    login.map_err(|err| format!("a login elsewhere: {}", kind(&err)))?;
    let synced = client.sync_once(Default::default()).await;
    synced.map_err(|err| format!("a sync elsewhere: {}", kind(&err)))?;
    Ok(client)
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

/// Writes in a room, until the app has the message on its way.
async fn write(app: &mut App, id: &str, text: &str) -> Result<(), String> {
    app.worker.send(MatrixCmd::Send {
        send: 1,
        room_id: id.to_owned(),
        message: crate::format::parse_with_mentions(text, &[], false),
        reply_to: None,
    });
    let queued = app.until("the message on its way", |event| match event {
        MatrixEvent::TextQueued(_) => Some(Ok(())),
        MatrixEvent::TextNotSent { .. } => Some(Err("the message was refused".to_owned())),
        _ => None,
    });
    queued.await?
}

/// Whether `client` can read the message `text` once it comes in a room. (Any that it cannot read
/// is that one.)
async fn reads(client: &Client, room: &RoomId, text: &str) -> Result<bool, String> {
    let next = async {
        loop {
            let came = client.sync_once(Default::default()).await;
            let came = came.map_err(|err| format!("a sync elsewhere: {}", kind(&err)))?;
            let Some(update) = came.rooms.joined.get(room) else {
                continue;
            };
            for event in &update.timeline.events {
                let event = serde_json::from_str(event.raw().json().get());
                let event: serde_json::Value = event.unwrap_or_default();
                match event["type"].as_str() {
                    Some("m.room.message") if event["content"]["body"] == text => return Ok(true),
                    Some("m.room.encrypted") => return Ok(false),
                    _ => {}
                }
            }
        }
    };
    let ended = rt::timeout(AT_MOST, next).await;
    ended.unwrap_or_else(|_| Err("waited too long for a message elsewhere".to_owned()))
}

/// Writes in a room with a connection, until `reader` has read it.
async fn says(app: &mut App, room: &Room, reader: &Client, text: &str) -> Result<(), String> {
    write(app, room.room_id().as_str(), text).await?;
    let can = reads(reader, room.room_id(), text).await?;
    can.then_some(())
        .ok_or_else(|| format!("{text:?} cannot be read, and there was a connection"))
}

async fn encrypted_room(client: &Client) -> Result<Room, String> {
    let mut create = CreateRoom::new();
    create.preset = Some(RoomPreset::PrivateChat);
    let encrypted = RoomEncryptionEventContent::with_recommended_defaults();
    create.initial_state = vec![InitialStateEvent::with_empty_state_key(encrypted).to_raw_any()];
    make_room(client, create).await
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

async fn lively_room(cast: &Cast, app: &mut App) -> Result<String, String> {
    let bob = log_in_elsewhere(cast, &cast.bob).await?;
    log_in(app, cast, &cast.ann).await?;
    joins_a_lively_room(app, &cast.ann.id, &bob).await
}

/// Ann writes without a connection in an encrypted room, and bob logs in on one more device
/// meanwhile. With the connection back the message goes out, and that device can read it: where
/// the app notices by itself, and where the page was asleep.
///
/// Natively there is a test of its own, with more rounds:
/// `a_device_that_is_new_since_an_outage_can_read_what_waited_in_it`.
async fn written_while_offline(cast: &Cast, app: &mut App) -> Result<String, String> {
    let bob = log_in_elsewhere(cast, &cast.bob).await?;
    log_in(app, cast, &cast.ann).await?;
    let room = encrypted_room(&bob).await?;
    let id = room.room_id().to_string();
    invite(&room, &cast.ann.id, app).await?;
    joins(app, &id).await?;
    open(app, &id).await?;
    says(app, &room, &bob, "hello").await?;

    let (mut seen, mut all) = (Vec::new(), true);
    for (asleep, how, asks, answer) in [
        (false, "by itself", "are you there", "yes"),
        (true, "after a sleep", "and now", "still"),
    ] {
        // Bob asks and ann answers. With the key of his message the app has all that the server
        // had to say of anybody's devices, and with hers it has asked for those. Otherwise news
        // from before the outage could have it ask for bob's after it.
        room.send(RoomMessageEventContent::text_plain(asks))
            .await
            .map_err(|err| format!("a message: {}", kind(&err)))?;
        let is_read = |event| match event {
            MatrixEvent::Timeline { messages, .. } => {
                let asked = messages.iter().any(|message| message.body == asks);
                asked.then_some(())
            }
            _ => None,
        };
        app.until("bob's question", is_read).await?;
        says(app, &room, &bob, answer).await?;

        stage("cut").await?;
        write(app, &id, how).await?;
        // (The SDK encrypts it once, and tries to send it three times, over two seconds. With the
        // connection back in the middle of that it goes as it is.)
        let has_failed = |event| match event {
            MatrixEvent::Timeline { messages, .. } => {
                let mut ours = messages.iter().filter(|message| message.body == how);
                ours.any(|message| message.send_error.is_some())
                    .then_some(())
            }
            _ => None,
        };
        app.until("the tries to be over", has_failed).await?;
        if asleep {
            app.worker.send(MatrixCmd::PauseSync);
        }
        let device = log_in_elsewhere(cast, &cast.bob).await?;
        stage("mend").await?;
        if asleep {
            app.worker.send(MatrixCmd::ResumeSync);
        }
        let can = reads(&device, room.room_id(), how).await?;
        all &= can;
        seen.push(format!("{how}: {}", if can { "read" } else { "NOT read" }));
    }
    let seen = seen.join(", ");
    if all { Ok(seen) } else { Err(seen) }
}

/// Ann, who has a room with a message in it, logs out. (The page is loaded anew then, and
/// [`logs_in_after`] goes on.)
async fn logs_out(cast: &Cast, app: &mut App) -> Result<String, String> {
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    log_in(app, cast, &cast.ann).await?;
    let room = make_room(&elsewhere, CreateRoom::new()).await?;
    let id = room.room_id().to_string();
    app.until("ann's room", |event| listed(event, &id)).await?;
    open(app, &id).await?;
    says(app, &room, &elsewhere, "hers").await?;
    stage("look").await?;
    app.worker.send(MatrixCmd::Logout);
    let is_out = |event| matches!(event, MatrixEvent::LoggedOut).then_some(());
    app.until("the logout", is_out).await?;
    Ok("logged out".to_owned())
}

/// The page starts after a logout, and somebody else logs in: no room of ann's is in the list at
/// any time. What the browser keeps is the driver's to compare, which looks before the login and
/// at the end.
async fn logs_in_after(cast: &Cast, app: &mut App) -> Result<String, String> {
    let mut rooms = BTreeSet::new();
    let mut note = |event| {
        if let MatrixEvent::Rooms(listed) = event {
            rooms.extend(listed.into_iter().map(|room| room.id));
        }
    };
    let asks = app.until("the login screen", |event| match event {
        MatrixEvent::NeedLogin { reason } => Some(reason.is_none()),
        event => {
            note(event);
            None
        }
    });
    if !asks.await? {
        return Err("the login screen has a reason to give".to_owned());
    }
    stage("look").await?;
    let bob = log_in_elsewhere(cast, &cast.bob).await?;
    let room = make_room(&bob, CreateRoom::new()).await?;
    let id = room.room_id().as_str();
    app.worker.send(MatrixCmd::LoginPassword {
        homeserver: cast.homeserver.clone(),
        username: cast.bob.id.localpart().to_owned(),
        password: cast.bob.password.clone().into(),
    });
    let (mut caught_up, mut has_his) = (false, false);
    let is_there = |event: MatrixEvent| {
        caught_up |= matches!(event, MatrixEvent::CaughtUp);
        if let MatrixEvent::Rooms(listed) = &event {
            has_his |= listed.iter().any(|room| room.id == id);
        }
        note(event);
        (caught_up && has_his).then_some(())
    };
    app.until("bob's room", is_there).await?;
    let others = rooms.iter().filter(|room| *room != id).count();
    let seen = format!("{others} rooms that are not his");
    if others == 0 { Ok(seen) } else { Err(seen) }
}

async fn devices_of(client: &Client) -> Result<Vec<OwnedDeviceId>, String> {
    let all = client.devices().await;
    let all = all.map_err(|err| format!("the devices: {}", kind(&err)))?;
    Ok(all.devices.into_iter().map(|one| one.device_id).collect())
}

/// Signs the devices of ann's that came after `others` out, as she does `elsewhere` with her
/// password.
async fn forget_the_app(
    cast: &Cast,
    elsewhere: &Client,
    others: &[OwnedDeviceId],
) -> Result<(), String> {
    let mut apps = devices_of(elsewhere).await?;
    apps.retain(|id| !others.contains(id));
    if apps.is_empty() {
        return Err("the app's device is not in the list".to_owned());
    }
    let Err(asks) = elsewhere.delete_devices(&apps, None).await else {
        return Ok(());
    };
    let asks = asks.as_uiaa_response().ok_or("no password is asked for")?;
    let who = MatrixUserIdentifier::new(cast.ann.id.to_string());
    let mut proof = Password::new(UserIdentifier::Matrix(who), cast.ann.password.clone());
    proof.session.clone_from(&asks.session);
    let proof = Some(AuthData::Password(proof));
    let gone = elsewhere.delete_devices(&apps, proof).await;
    gone.map(drop)
        .map_err(|err| format!("the sign-out: {}", kind(&err)))
}

/// The room where ann's messages wait, and what they say.
const WAITS: &str = "where it waits";
const WAITED: [&str; 2] = ["the first", "the second"];

async fn login_screen(app: &mut App) -> Result<(), String> {
    let asks = |event| matches!(event, MatrixEvent::NeedLogin { .. }).then_some(());
    app.until("the login screen", asks).await
}

/// Goes on until the app has caught up and lists the room `name`, and has said what waited, if
/// it is to say that. The room, and what was said.
async fn shows(
    app: &mut App,
    name: &str,
    says_it: bool,
) -> Result<(String, Option<Waited>), String> {
    let (mut caught_up, mut id, mut waited) = (false, None, None);
    let seen = |event| {
        match event {
            MatrixEvent::CaughtUp => caught_up = true,
            MatrixEvent::Waited(said) => waited = Some(said),
            MatrixEvent::Rooms(listed) => {
                let named = listed.into_iter().find(|room| room.name == name);
                id = named.map(|room| room.id).or(id.take());
            }
            _ => {}
        }
        let all = caught_up && id.is_some() && (waited.is_some() || !says_it);
        all.then(|| id.take().map(|id| (id, waited.take())))?
    };
    app.until("the app with its rooms", seen).await
}

/// Opens a room, and gives the draft that is stored for it.
async fn draft(app: &mut App, id: &str) -> Result<String, String> {
    draft_in(app, id, None).await
}

/// The same, also for the thread that starts at `root`.
async fn draft_in(app: &mut App, id: &str, root: Option<&str>) -> Result<String, String> {
    let room_id = id.to_owned();
    app.worker.send(match root {
        None => MatrixCmd::OpenRoom {
            room_id,
            generation: 1,
        },
        Some(root) => MatrixCmd::OpenThread {
            room_id,
            root: root.to_owned(),
            generation: 1,
        },
    });
    let stored = |event| match event {
        MatrixEvent::Draft {
            room_id,
            thread,
            text,
        } if room_id == id && thread.as_deref() == root => Some(Ok(text)),
        MatrixEvent::Waited(waited) if !waited.is_empty() => {
            Some(Err("it was said again".to_owned()))
        }
        _ => None,
    };
    app.until("the draft", stored).await?
}

/// How many of the messages that waited the server has in the room `id`.
async fn on_the_server(cast: &Cast, id: &str) -> Result<usize, String> {
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    let room = RoomId::parse(id)
        .ok()
        .and_then(|id| elsewhere.get_room(&id));
    let room = room.ok_or("the room is not there")?;
    let sent = room.messages(MessagesOptions::backward()).await;
    let sent = sent.map_err(|err| format!("the messages: {}", kind(&err)))?;
    let is_one = |event: &&TimelineEvent| {
        let event = event.raw().json().get();
        WAITED.iter().any(|text| event.contains(text))
    };
    Ok(sent.chunk.iter().filter(is_one).count())
}

/// What the app says before a logout: whether something waits to be sent.
async fn queued(app: &mut App) -> Result<Queued, String> {
    let (queued, _) = queued_and_drafts(app).await?;
    Ok(queued)
}

/// The same, and how many rooms and threads have a draft.
async fn queued_and_drafts(app: &mut App) -> Result<(Queued, usize), String> {
    app.worker.send(MatrixCmd::AskQueued { request: 1 });
    let said = |event| match event {
        MatrixEvent::Queued {
            request: Some(1),
            queued,
            drafts,
        } => Some((queued, drafts.len())),
        _ => None,
    };
    app.until("whether something waits", said).await
}

/// A logout would drop the three that ann began, and nothing else.
async fn three_are_counted(app: &mut App) -> Result<(), String> {
    match queued_and_drafts(app).await? {
        (Queued::Nothing, 3) => Ok(()),
        (queued, n) => Err(format!("a logout would drop: {queued:?}, and {n} drafts")),
    }
}

/// Ann writes two messages without a connection, and her session is signed out meanwhile, from
/// another device of hers, which ends it for good (on Tuwunel, too: see `/refresh` in
/// web/check/scenarios.mjs). The page is loaded anew after each of the four parts.
async fn ends_as_two_wait(cast: &Cast, app: &mut App) -> Result<String, String> {
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    // (The driver has one, too, with which it gives the account back in the end.)
    let others = devices_of(&elsewhere).await?;
    log_in(app, cast, &cast.ann).await?;
    let mut create = CreateRoom::new();
    create.name = Some(WAITS.to_owned());
    let room = make_room(&elsewhere, create).await?;
    let id = room.room_id().to_string();
    app.until("ann's room", |event| listed(event, &id)).await?;
    open(app, &id).await?;
    if queued(app).await? != Queued::Nothing {
        return Err("something was said to wait before anything did".to_owned());
    }
    stage("cut").await?;
    for text in WAITED {
        write(app, &id, text).await?;
    }
    if queued(app).await? != Queued::Something(WAITED.len()) {
        return Err("a logout would not say how many wait".to_owned());
    }
    forget_the_app(cast, &elsewhere, &others).await?;
    stage("mend").await?;
    app.worker.send(MatrixCmd::NudgeSync);
    login_screen(app).await?;
    Ok("signed out".to_owned())
}

/// Bob logs in at the same browser: he hears nothing of what waits. He logs out again.
async fn another_in_between(cast: &Cast, app: &mut App) -> Result<String, String> {
    login_screen(app).await?;
    let bob = log_in_elsewhere(cast, &cast.bob).await?;
    let mut create = CreateRoom::new();
    create.name = Some("bob's own".to_owned());
    make_room(&bob, create).await?;
    app.worker.send(MatrixCmd::LoginPassword {
        homeserver: cast.homeserver.clone(),
        username: cast.bob.id.localpart().to_owned(),
        password: cast.bob.password.clone().into(),
    });
    let (id, waited) = shows(app, "bob's own", false).await?;
    if waited.is_some() || !draft(app, &id).await?.is_empty() {
        return Err("bob was told what waits".to_owned());
    }
    app.worker.send(MatrixCmd::Logout);
    let is_out = |event| match event {
        MatrixEvent::LoggedOut => Some(Ok(())),
        // (It can come late: the server may have to be asked.)
        MatrixEvent::Waited(_) => Some(Err("bob was told what waits".to_owned())),
        _ => None,
    };
    app.until("the logout", is_out).await??;
    Ok("bob was here".to_owned())
}

/// Ann logs in again: both messages are the draft of their room, and she is told.
async fn logs_in_again(cast: &Cast, app: &mut App) -> Result<String, String> {
    login_screen(app).await?;
    app.worker.send(MatrixCmd::LoginPassword {
        homeserver: cast.homeserver.clone(),
        username: cast.ann.id.localpart().to_owned(),
        password: cast.ann.password.clone().into(),
    });
    let (id, waited) = shows(app, WAITS, true).await?;
    let expected = Waited {
        rooms: vec![(id.clone(), WAITED.len())],
        ..Waited::default()
    };
    if waited != Some(expected) {
        return Err("something else was said of what waited".to_owned());
    }
    let there = draft(app, &id).await?;
    if there != WAITED.join("\n\n") {
        return Err(format!("the draft is {there:?}"));
    }
    // They are a draft now, and wait no more.
    if queued(app).await? != Queued::Nothing {
        return Err("a logout would say that something waits".to_owned());
    }
    app.worker.send(MatrixCmd::WaitedTold);
    Ok(there)
}

/// The page starts with that session: the draft is there, nothing is said any more, and neither
/// message went out by itself.
async fn starts_once_more(cast: &Cast, app: &mut App) -> Result<String, String> {
    let (id, waited) = shows(app, WAITS, false).await?;
    if waited.is_some() {
        return Err("it was said again".to_owned());
    }
    let there = draft(app, &id).await?;
    if there != WAITED.join("\n\n") {
        return Err(format!("the draft is {there:?}"));
    }
    if on_the_server(cast, &id).await? > 0 {
        return Err("a message went out by itself".to_owned());
    }
    // (It could have come late: the server was asked twice since.)
    while let Ok(event) = app.events.try_recv() {
        if matches!(event, MatrixEvent::Waited(_)) {
            return Err("it was said again".to_owned());
        }
    }
    Ok(format!("{WAITED:?} are one draft"))
}

/// The rooms where ann begins a message, the first of them also in a thread.
const BEGUN_IN: [&str; 2] = ["where she begins", "the other one"];
/// What the thread starts with.
const ASKED: &str = "shall we meet";
/// What she begins in the first room, in its thread and in the other room.
const BEGUN: [&str; 3] = ["half a sentence", "half an answer", "a word"];
/// And what the last of them is as the session ends.
const CHANGED: &str = "a word, and one more";
/// What the app's device is called, so that a later part finds it.
const THE_APP: &str = "ann's app";

/// The first room, the event its thread starts with, and the other room.
type Three = [String; 3];

/// The three places, by what the app lists once it has caught up. Nothing is said of a draft
/// that comes back.
async fn three_places(app: &mut App, elsewhere: &Client) -> Result<Three, String> {
    let (mut caught_up, mut ids) = (false, [None, None]);
    let there = |event| {
        match event {
            MatrixEvent::CaughtUp => caught_up = true,
            MatrixEvent::Waited(waited) if !waited.is_empty() => {
                return Some(Err("it was said that something waited"));
            }
            MatrixEvent::Rooms(listed) => {
                for room in listed {
                    if let Some(at) = BEGUN_IN.iter().position(|name| *name == room.name) {
                        ids[at] = Some(room.id);
                    }
                }
            }
            _ => {}
        }
        let [Some(room), Some(other)] = &ids else {
            return None;
        };
        caught_up.then(|| Ok((room.clone(), other.clone())))
    };
    let (room, other) = app.until("the app with its rooms", there).await??;
    let first = RoomId::parse(&room)
        .ok()
        .and_then(|id| elsewhere.get_room(&id));
    let first = first.ok_or("the room is not there")?;
    let all = first.messages(MessagesOptions::backward()).await;
    let all = all.map_err(|err| format!("the messages: {}", kind(&err)))?;
    let asks = |event: &&TimelineEvent| event.raw().json().get().contains(ASKED);
    let root = all
        .chunk
        .iter()
        .find(asks)
        .and_then(|event| event.event_id());
    let root = root.ok_or("the thread has no beginning")?;
    Ok([room, root.to_string(), other])
}

/// Has the store keep `text` as the draft of a room or a thread, until it does.
async fn keep(app: &mut App, id: &str, root: Option<&str>, text: &str) -> Result<(), String> {
    let save = MatrixCmd::SaveDraft {
        room_id: id.to_owned(),
        text: text.to_owned(),
        below_stored: false,
        tell: true,
    };
    app.worker.send(match root {
        None => save,
        Some(root) => MatrixCmd::InThread {
            root: root.to_owned(),
            command: Box::new(save),
        },
    });
    let is_kept = |event| match event {
        MatrixEvent::DraftSaved { .. } => Some(Ok(())),
        MatrixEvent::DraftNotSaved { .. } => Some(Err("the draft was not stored".to_owned())),
        _ => None,
    };
    app.until("the draft to be stored", is_kept).await?
}

/// Ann begins a message in a room, in a thread and in another room, and sends none of them.
/// (The page is loaded anew after each of the five parts.)
async fn begins_three(cast: &Cast, app: &mut App) -> Result<String, String> {
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    let others = devices_of(&elsewhere).await?;
    for name in BEGUN_IN {
        let mut create = CreateRoom::new();
        create.name = Some(name.to_owned());
        let room = make_room(&elsewhere, create).await?;
        if name == BEGUN_IN[0] {
            let asks = room.send(RoomMessageEventContent::text_plain(ASKED)).await;
            asks.map_err(|err| format!("a message: {}", kind(&err)))?;
        }
    }
    let synced = elsewhere.sync_once(Default::default()).await;
    synced.map_err(|err| format!("a sync elsewhere: {}", kind(&err)))?;
    app.worker.send(MatrixCmd::LoginPassword {
        homeserver: cast.homeserver.clone(),
        username: cast.ann.id.localpart().to_owned(),
        password: cast.ann.password.clone().into(),
    });
    let [room, root, other] = three_places(app, &elsewhere).await?;
    for (id, root, text) in [
        (&room, None, BEGUN[0]),
        (&room, Some(&*root), BEGUN[1]),
        (&other, None, BEGUN[2]),
    ] {
        keep(app, id, root, text).await?;
    }
    let mut apps = devices_of(&elsewhere).await?;
    apps.retain(|id| !others.contains(id));
    for id in apps {
        let named = elsewhere.rename_device(&id, THE_APP).await;
        named.map_err(|err| format!("a name for the app: {}", kind(&err)))?;
    }
    Ok("three are begun".to_owned())
}

/// The app starts again, and nobody opens a room. Its device is signed out elsewhere. One draft
/// was changed just then, which the store has not heard yet; from then on that has it, and says so.
async fn ends_unopened(cast: &Cast, app: &mut App) -> Result<String, String> {
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    let [_, _, other] = three_places(app, &elsewhere).await?;
    three_are_counted(app).await?;
    let all = elsewhere.devices().await;
    let all = all.map_err(|err| format!("the devices: {}", kind(&err)))?;
    let others = all.devices.into_iter();
    let others = others.filter(|one| one.display_name.as_deref() != Some(THE_APP));
    let others: Vec<OwnedDeviceId> = others.map(|one| one.device_id).collect();
    forget_the_app(cast, &elsewhere, &others).await?;
    app.worker.send(MatrixCmd::NudgeSync);
    login_screen(app).await?;
    app.worker.send(MatrixCmd::KeepDrafts {
        user_id: cast.ann.id.to_string(),
        drafts: vec![LastDraft {
            room_id: other.clone(),
            thread: None,
            text: CHANGED.to_owned(),
            below_stored: false,
        }],
    });
    let kept = |event| match event {
        MatrixEvent::DraftsKept { places, .. } => Some(places),
        _ => None,
    };
    let kept = app.until("the store to have the last draft", kept).await?;
    if kept != [(other, None)] {
        return Err(format!("the store has {} drafts for certain", kept.len()));
    }
    Ok("signed out".to_owned())
}

/// Each of the three is in its place, and none of them waits to be sent.
async fn all_three_are_there(cast: &Cast, app: &mut App) -> Result<String, String> {
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    let [room, root, other] = three_places(app, &elsewhere).await?;
    for (what, id, root, text) in [
        ("the first room", &room, None, BEGUN[0]),
        ("the thread", &room, Some(&*root), BEGUN[1]),
        ("the other room", &other, None, CHANGED),
    ] {
        let there = draft_in(app, id, root).await?;
        if there != text {
            return Err(format!("the draft of {what} is {there:?}"));
        }
    }
    three_are_counted(app).await?;
    Ok("all three are drafts in their places".to_owned())
}

/// Ann logs in again: everything she had begun is there, and nothing is said of it.
async fn finds_all_three(cast: &Cast, app: &mut App) -> Result<String, String> {
    login_screen(app).await?;
    app.worker.send(MatrixCmd::LoginPassword {
        homeserver: cast.homeserver.clone(),
        username: cast.ann.id.localpart().to_owned(),
        password: cast.ann.password.clone().into(),
    });
    all_three_are_there(cast, app).await
}

/// The page starts with that session: each is there once, as at any start.
async fn starts_with_all_three(cast: &Cast, app: &mut App) -> Result<String, String> {
    all_three_are_there(cast, app).await
}

/// What the login form says of a logout there, once the app asks for a login again on its device.
async fn queued_at_login(app: &mut App) -> Result<Queued, String> {
    let mut asks = false;
    let said = |event| match event {
        MatrixEvent::NeedReauth { .. } => {
            asks = true;
            None
        }
        MatrixEvent::NeedLogin { .. } => Some(Err("the app does not keep its device".to_owned())),
        MatrixEvent::Queued {
            request: None,
            queued,
            ..
        } if asks => Some(Ok(queued)),
        _ => None,
    };
    app.until("what waits, at the login", said).await?
}

/// Ann writes two messages without a connection, and her session expires meanwhile. The form
/// that asks for her password says how many a logout would drop. (The page is loaded anew then,
/// and [`says_so_and_sends`] goes on.)
async fn expires_as_two_wait(cast: &Cast, app: &mut App) -> Result<String, String> {
    log_in(app, cast, &cast.ann).await?;
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    let mut create = CreateRoom::new();
    create.name = Some(WAITS.to_owned());
    let room = make_room(&elsewhere, create).await?;
    let id = room.room_id().to_string();
    app.until("ann's room", |event| listed(event, &id)).await?;
    open(app, &id).await?;
    stage("cut").await?;
    for text in WAITED {
        write(app, &id, text).await?;
    }
    stage("forget").await?;
    stage("mend").await?;
    app.worker.send(MatrixCmd::NudgeSync);
    match queued_at_login(app).await? {
        Queued::Something(n) if n == WAITED.len() => Ok("expired".to_owned()),
        other => Err(format!("a logout would say: {other:?}, or another number")),
    }
}

/// The page starts with that session, of which there is nothing but its stores: the form says
/// the same. After the password both messages go out, each once and in their order.
async fn says_so_and_sends(cast: &Cast, app: &mut App) -> Result<String, String> {
    let queued = queued_at_login(app).await?;
    if queued != Queued::Something(WAITED.len()) {
        return Err(format!(
            "at the next start a logout would say: {queued:?}, or another number"
        ));
    }
    app.worker.send(MatrixCmd::ReauthPassword {
        password: cast.ann.password.clone().into(),
    });
    let (id, waited) = shows(app, WAITS, false).await?;
    app.worker.send(MatrixCmd::OpenRoom {
        room_id: id.clone(),
        generation: 1,
    });
    let (mut is_draft, mut there) = (None, Vec::new());
    let are_sent = |event| {
        match event {
            MatrixEvent::Draft {
                room_id,
                thread: None,
                text,
            } if room_id == id => is_draft = Some(!text.is_empty()),
            MatrixEvent::Timeline { messages, .. } => {
                let sent = |message: &&Message| matches!(message.item, Some(ItemRef::Event(_)));
                let ours = messages.iter().filter(sent).map(|message| &message.body);
                let ours = ours.filter(|body| WAITED.contains(&body.as_str()));
                there = ours.cloned().collect();
            }
            _ => {}
        }
        let all = is_draft == Some(true) || is_draft.is_some() && there.len() >= WAITED.len();
        all.then(|| (is_draft, there.clone()))
    };
    let sent = app.until("both messages on the server", are_sent);
    let (is_draft, there) = sent.await?;
    if waited.is_some() || is_draft == Some(true) {
        return Err("they are a draft, and the session went on".to_owned());
    }
    if there != WAITED {
        return Err(format!("sent as {there:?}"));
    }
    match on_the_server(cast, &id).await? {
        n if n == WAITED.len() => Ok(format!("{WAITED:?} went out after the login")),
        n => Err(format!("{n} messages are on the server")),
    }
}

/// Bob, on a device that is new, writes in the room `id`, and the app can read it. What it says
/// of its own keys until then.
async fn is_told(cast: &Cast, app: &mut App, id: &str, text: &str) -> Result<Vec<OwnKeys>, String> {
    let bob = log_in_elsewhere(cast, &cast.bob).await?;
    let room = RoomId::parse(id).ok().and_then(|id| bob.get_room(&id));
    let room = room.ok_or("bob is not in the room")?;
    app.worker.send(MatrixCmd::OpenRoom {
        room_id: id.to_owned(),
        generation: 1,
    });
    let sent = room.send(RoomMessageEventContent::text_plain(text)).await;
    sent.map_err(|err| format!("a message: {}", kind(&err)))?;
    let mut said = Vec::new();
    let is_read = |event| match event {
        MatrixEvent::Security(now) => {
            said.push(now.own_keys);
            None
        }
        MatrixEvent::Timeline { messages, .. } => {
            let mut all = messages.iter();
            all.any(|message| message.kind != MsgKind::Undecryptable && message.body == text)
                .then_some(())
        }
        _ => None,
    };
    app.until("bob's message to be read", is_read).await?;
    Ok(said)
}

/// The server forgets the app's device, with its keys, and the app logs in on it again: it
/// finds that out, sends the same keys, and others can write to it. (The page is loaded anew
/// then, and [`starts_with_its_keys`] goes on.)
///
/// Natively: `a_device_that_the_server_forgot_and_the_app_kept_can_be_written_to_again`.
async fn forgotten_and_kept(cast: &Cast, app: &mut App) -> Result<String, String> {
    let bob = log_in_elsewhere(cast, &cast.bob).await?;
    let elsewhere = log_in_elsewhere(cast, &cast.ann).await?;
    // (The driver has one of ann's, too, with which it gives the account back in the end.)
    let others = devices_of(&elsewhere).await?;
    log_in(app, cast, &cast.ann).await?;
    let room = encrypted_room(&bob).await?;
    let id = room.room_id().as_str();
    invite(&room, &cast.ann.id, app).await?;
    joins(app, id).await?;
    is_told(cast, app, id, "before").await?;

    stage("forget").await?;
    let asks = app.until("the end of the session", |event| match event {
        MatrixEvent::NeedReauth { .. } => Some(true),
        MatrixEvent::NeedLogin { .. } => Some(false),
        _ => None,
    });
    if !asks.await? {
        return Err("the app does not keep its device".to_owned());
    }
    forget_the_app(cast, &elsewhere, &others).await?;
    app.worker.send(MatrixCmd::ReauthPassword {
        password: cast.ann.password.clone().into(),
    });
    let is_mended = |event| match event {
        MatrixEvent::Security(now) => (now.own_keys == OwnKeys::SentAgain).then_some(()),
        _ => None,
    };
    app.until("the keys to be sent again", is_mended).await?;
    is_told(cast, app, id, "after").await?;
    Ok("mended".to_owned())
}

/// The page starts with that session: the app looks, finds its keys, and says nothing.
async fn starts_with_its_keys(cast: &Cast, app: &mut App) -> Result<String, String> {
    let (mut caught_up, mut room, mut said) = (false, None, Vec::new());
    let is_back = |event| {
        match event {
            MatrixEvent::CaughtUp => caught_up = true,
            MatrixEvent::Security(now) => said.push(now.own_keys),
            MatrixEvent::Rooms(listed) => {
                room = listed.into_iter().next().map(|room| room.id);
            }
            _ => {}
        }
        room.clone().filter(|_| caught_up)
    };
    let id = app.until("the app with its room", is_back).await?;
    stage("looked").await?;
    said.extend(is_told(cast, app, &id, "at the next start").await?);
    if said.iter().all(|own_keys| *own_keys == OwnKeys::There) {
        Ok("mended, and still there at the next start".to_owned())
    } else {
        Err(format!("at the next start: {said:?}"))
    }
}
