//! Drafts are back after the server has ended a session, in a real page: ann begins three messages
//! and sends none, her device is signed out while no room is open, and she logs in again. The
//! page is loaded anew after each part, so only what the browser has stored is left.

use super::*;
use crate::matrix::LastDraft;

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
pub(super) async fn begins_three(cast: &Cast, app: &mut App) -> Result<String, String> {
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
pub(super) async fn ends_unopened(cast: &Cast, app: &mut App) -> Result<String, String> {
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
        unsent: Default::default(),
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
pub(super) async fn finds_all_three(cast: &Cast, app: &mut App) -> Result<String, String> {
    login_screen(app).await?;
    app.worker.send(MatrixCmd::LoginPassword {
        homeserver: cast.homeserver.clone(),
        username: cast.ann.id.localpart().to_owned(),
        password: cast.ann.password.clone().into(),
    });
    all_three_are_there(cast, app).await
}

/// The page starts with that session: each is there once, as at any start.
pub(super) async fn starts_with_all_three(cast: &Cast, app: &mut App) -> Result<String, String> {
    all_three_are_there(cast, app).await
}

/// A logout would drop the three that ann began, and nothing else.
async fn three_are_counted(app: &mut App) -> Result<(), String> {
    match queued_and_drafts(app).await? {
        (Queued::Nothing, 3) => Ok(()),
        (queued, n) => Err(format!("a logout would drop: {queued:?}, and {n} drafts")),
    }
}
