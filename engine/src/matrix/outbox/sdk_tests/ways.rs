//! Every way to write something is told on the channel for all rooms, also while the room is off.
//!
//! A room is off while nothing waits in it, and whoever switches it on hears only from this channel
//! that something was written there. A way to write that is not told would be a message that lies in
//! the store until something else is written in the room.
//!
//! The table ([`ways`]) goes through the commands of the app and not through the SDK's functions: so
//! it also shows which of them a command ends in. [`goes`] names every command there is, so somebody
//! who adds one has to say there where it goes, and to add a row here if that is a send queue.

use std::mem::discriminant;

use serde_json::{Value, json};
use tokio::sync::watch;

use crate::files::PickedFile;
use crate::matrix::home::tests::one_of_each;
use crate::matrix::left::LeftRooms;
use crate::matrix::outbox::stage::{
    Does, HERE, LONG, QUIET, Stage, THERE, What, until, what, writes,
};
use crate::matrix::rooms::Timelines;
use crate::matrix::rooms::tests::{live_timelines_of, said, timeline_where};
use crate::matrix::safety::IgnoredSet;
use crate::matrix::spaces::fake;
use crate::matrix::{BigUploadCmd, MatrixCmd, MatrixEvent, MatrixEventRx, OutgoingFile};
use crate::model::{ItemRef, Message};
use crate::picture_metadata::Metadata;
use crate::upload::tests::{bytes, png};

const BOB: &str = "@bob:localhost";
/// A message of ours, one of bob's, and one of bob's that we have reacted to.
const MINE: &str = "$mine:localhost";
const BOBS: &str = "$bobs:localhost";
const LIKED: &str = "$liked:localhost";
/// A poll of ours.
const POLL: &str = "$poll:localhost";
/// Where a thread starts, and a message of ours in it.
const ROOT: &str = "$root:localhost";
const MINE_THERE: &str = "$mine-there:localhost";
/// What everything says that is written before the way in question. A reaction can be any words,
/// too.
const BEFORE: &str = "written before";

/// Where that goes which a command writes.
#[derive(Debug, PartialEq, Eq)]
enum Goes {
    /// Into the send queue of its room, or it changes what waits there. It needs a row in [`ways`].
    Queue(Knows),
    /// To the server at once, past the queues. No switch holds that up.
    Past(Knows),
    /// The user writes nothing in a room with it.
    Nowhere,
}

/// Who knows that something is not sent yet before it is where it [`Goes`]. The questions before a
/// logout and before a room is left say it, so somebody has to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::matrix) enum Knows {
    /// The app, which keeps its text or its files until it hears that it is queued
    /// (`App::not_sent_in`).
    App,
    /// The worker alone (`Timelines::alone_waits`).
    Worker,
    /// It is in the queue already.
    Queue,
    /// Nobody, and nobody misses it.
    Nobody,
}

/// Who knows that `command` is not sent yet; `None` where it writes nothing.
pub(in crate::matrix) fn knows(command: &MatrixCmd) -> Option<Knows> {
    match goes(command) {
        Goes::Queue(knows) | Goes::Past(knows) => Some(knows),
        Goes::Nowhere => None,
    }
}

fn goes(command: &MatrixCmd) -> Goes {
    match command {
        MatrixCmd::Send { .. }
        | MatrixCmd::Edit { .. }
        | MatrixCmd::SendFiles { .. }
        // (The file itself does not, the message about it does.)
        | MatrixCmd::BigUpload(_) => Goes::Queue(Knows::App),
        MatrixCmd::SendPoll { .. }
        | MatrixCmd::EditPoll { .. }
        | MatrixCmd::VotePoll { .. }
        | MatrixCmd::SendSticker { .. }
        // (A new one. One that the server has is taken back past the queue.)
        | MatrixCmd::ToggleReaction { .. }
        | MatrixCmd::Redact { .. } => Goes::Queue(Knows::Worker),
        MatrixCmd::Retry { .. } | MatrixCmd::Discard { .. } => Goes::Queue(Knows::Queue),
        MatrixCmd::InThread { command, .. } => goes(command),
        MatrixCmd::EndPoll { .. } | MatrixCmd::Forward { .. } => Goes::Past(Knows::Worker),
        // (A call that is declined is over in a moment. And who writes for an agent asks nobody
        // before a logout.)
        MatrixCmd::DeclineCall { .. } | MatrixCmd::Agent(_) => Goes::Past(Knows::Nobody),
        MatrixCmd::LoginPassword { .. }
        | MatrixCmd::LoginBrowser { .. }
        | MatrixCmd::LoginQr { .. }
        | MatrixCmd::LoginQrDigits { .. }
        | MatrixCmd::CancelLogin
        | MatrixCmd::RetryRestore
        | MatrixCmd::ReauthPassword { .. }
        | MatrixCmd::ReauthBrowser
        | MatrixCmd::KeepDrafts { .. }
        | MatrixCmd::Recover { .. }
        | MatrixCmd::EnsureEmotePacks { .. }
        | MatrixCmd::SetImagePackEnabledGlobally { .. }
        | MatrixCmd::Logout
        | MatrixCmd::Previews(_)
        // (It only looks.)
        | MatrixCmd::WatchEdits(_)
        | MatrixCmd::NudgeSync
        | MatrixCmd::NudgeSyncAfterFocus
        | MatrixCmd::NetworkGone
        | MatrixCmd::PauseSync
        | MatrixCmd::ResumeSync
        | MatrixCmd::Abandon
        | MatrixCmd::Shutdown
        // (Two devices write to each other for it, not the user.)
        | MatrixCmd::Verification(_)
        | MatrixCmd::Manage(_)
        | MatrixCmd::SearchMessages { .. }
        | MatrixCmd::CancelSearch
        | MatrixCmd::WaitedTold
        // (Only a file that is in no queue yet.)
        | MatrixCmd::TakeFileOut { .. }
        | MatrixCmd::AskQueued { .. }
        | MatrixCmd::SearchHistory { .. }
        | MatrixCmd::IgnoreUser { .. }
        | MatrixCmd::UnignoreUser { .. }
        | MatrixCmd::ReportContent { .. }
        | MatrixCmd::SearchUsers { .. }
        | MatrixCmd::CancelUserSearch
        | MatrixCmd::Devices(_)
        | MatrixCmd::Keywords(_)
        | MatrixCmd::Push(_)
        | MatrixCmd::Identity(_)
        | MatrixCmd::FetchUserProfile { .. }
        | MatrixCmd::SetOwnDisplayName { .. }
        | MatrixCmd::SetOwnAvatar { .. }
        | MatrixCmd::RemoveOwnAvatar
        | MatrixCmd::SearchDirectory { .. }
        | MatrixCmd::DirectoryNextPage { .. }
        | MatrixCmd::CancelDirectorySearch
        | MatrixCmd::Collect(_)
        | MatrixCmd::MeasureStores { .. }
        | MatrixCmd::OpenCallLink { .. }
        | MatrixCmd::OpenRoom { .. }
        | MatrixCmd::CloseRoom
        | MatrixCmd::OpenEvent { .. }
        | MatrixCmd::CancelOpenEvent { .. }
        | MatrixCmd::Paginate { .. }
        | MatrixCmd::PaginateForwards { .. }
        | MatrixCmd::Pin { .. }
        | MatrixCmd::FetchPinned { .. }
        | MatrixCmd::Typing { .. }
        | MatrixCmd::MarkRead { .. }
        | MatrixCmd::SetUnread { .. }
        | MatrixCmd::MarkRoomsRead { .. }
        | MatrixCmd::Join { .. }
        | MatrixCmd::FetchImage { .. }
        | MatrixCmd::SaveFile { .. }
        | MatrixCmd::FetchAudio { .. }
        | MatrixCmd::CancelAudio
        | MatrixCmd::FetchVideo { .. }
        | MatrixCmd::CancelVideo
        | MatrixCmd::FetchSpeech { .. }
        | MatrixCmd::CancelSpeech { .. }
        | MatrixCmd::LinkPreview { .. }
        | MatrixCmd::FetchAvatar { .. }
        | MatrixCmd::FetchEmotePicture { .. }
        | MatrixCmd::FetchAnimation { .. }
        | MatrixCmd::FetchBrowserAnim { .. }
        | MatrixCmd::OpenThread { .. }
        | MatrixCmd::FetchMembers { .. }
        | MatrixCmd::SaveDraft { .. }
        | MatrixCmd::ForgetDrafts { .. }
        | MatrixCmd::Saved(_)
        | MatrixCmd::RetryDecryption { .. }
        | MatrixCmd::FetchSource { .. }
        | MatrixCmd::FetchEditHistory { .. }
        | MatrixCmd::ListThreads { .. }
        | MatrixCmd::EventByTimestamp { .. } => Goes::Nowhere,
    }
}

/// Makes a command about a message: the one that was written before, or [`MINE`].
type Makes = fn(ItemRef) -> MatrixCmd;

/// What has become of that which was written before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// It waits, as the room is off.
    Waits,
    /// It is on its way, and the server has not answered.
    Leaves,
    Refused,
    /// It could not be sent, which may pass.
    Failed,
}

/// What is to be seen of a way to write.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    /// This is told, and the server gets nothing while the room is off.
    Told(Vec<What>),
    /// Nothing is told. The server gets it at once, at an address with this in it.
    Past(&'static str),
}

struct Way {
    name: &'static str,
    before: (State, &'static [Makes]),
    makes: Makes,
    seen: Seen,
}

const NOTHING: (State, &[Makes]) = (State::Waits, &[]);

/// The table: a way to write, what was written before it, and what is told.
#[rustfmt::skip]
fn ways() -> Vec<Way> {
    use State::{Failed, Leaves, Refused, Waits};
    use What::{Again, Cancelled, New, NewDeletion, NewReaction, Replaced};

    let told = |name, before: (State, &'static [Makes]), makes: Makes, news: &[What]| {
        Way { name, before, makes, seen: Seen::Told(news.to_vec()) }
    };
    let past = |name, makes: Makes, address| {
        Way { name, before: NOTHING, makes, seen: Seen::Past(address) }
    };
    vec![
        told("a text", NOTHING, |_| says("hello"), &[New]),
        told("an answer", NOTHING, |_| answers(), &[New]),
        told("a text in a thread", NOTHING, |_| in_thread(says("hello")), &[New]),

        told("an edit", NOTHING, edits, &[New]),
        told("an edit in a thread", NOTHING, |_| in_thread(edits(mine_there())), &[New]),
        told("an edit of what waits", (Waits, &[writes_text]), edits, &[Replaced]),
        told("an edit of what waits in a thread", (Waits, &[|_| in_thread(says(BEFORE))]), |item| in_thread(edits(item)), &[Replaced]),
        told("an edit of what is on its way", (Leaves, &[writes_text]), edits, &[Replaced]),
        told("an edit of what was refused", (Refused, &[writes_text]), edits, &[Replaced]),

        told("a poll", NOTHING, |_| asks("Tea?"), &[New]),
        told("a poll in a thread", NOTHING, |_| in_thread(asks("Tea?")), &[New]),
        told("an edit of a poll", NOTHING, |_| asks_anew(ItemRef::Event(POLL.to_owned())), &[New]),
        told("an edit of a poll that waits", (Waits, &[|_| asks(BEFORE)]), asks_anew, &[Replaced]),
        told("a vote", NOTHING, |_| votes(), &[New]),
        told("a sticker", NOTHING, |_| sticks(), &[New]),
        told("a sticker in a thread", NOTHING, |_| in_thread(sticks()), &[New]),

        told("a file", NOTHING, |_| sends(vec![notes()], None), &[New]),
        told("a file with a caption", NOTHING, |_| sends(vec![notes()], Some("a caption")), &[New]),
        told("a picture", NOTHING, |_| sends(vec![picture()], None), &[New]),
        told("two files", NOTHING, |_| sends(vec![notes(), picture()], None), &[New, New]),
        told("a file in a thread", NOTHING, |_| in_thread(sends(vec![notes()], None)), &[New]),
        told("a big file of the browser's", NOTHING, |_| sends_big(), &[New]),

        told("a reaction", NOTHING, reacts, &[New]),
        told("a reaction to what waits", (Waits, &[writes_text]), reacts, &[NewReaction]),
        told("a reaction to what is on its way", (Leaves, &[writes_text]), reacts, &[NewReaction]),
        told("a reaction that waits, taken back", (Waits, &[reacts]), reacts, &[Cancelled]),
        told("a reaction to what waits, taken back", (Waits, &[writes_text, reacts]), reacts, &[Cancelled]),
        told("a reaction that was refused, taken back", (Refused, &[reacts]), reacts, &[Cancelled]),

        told("a deletion", NOTHING, deletes, &[NewDeletion]),
        told("a deletion of what waits", (Waits, &[writes_text]), deletes, &[Cancelled]),
        told("a deletion of a file that waits", (Waits, &[|_| sends(vec![notes()], Some(BEFORE))]), deletes, &[Cancelled]),
        told("a deletion of what is on its way", (Leaves, &[writes_text]), deletes, &[Cancelled]),
        told("a deletion of what was refused", (Refused, &[writes_text]), deletes, &[Cancelled]),
        told("a deletion of what failed", (Failed, &[writes_text]), deletes, &[Cancelled]),

        told("trying again what was refused", (Refused, &[writes_text]), tries_again, &[Again]),
        told("trying again what failed", (Failed, &[writes_text]), tries_again, &[Again]),
        told("trying again an edit that was refused", (Refused, &[edits]), tries_again, &[Again]),
        told("trying again a reaction that was refused", (Refused, &[reacts]), tries_again, &[Again]),
        told("trying again a deletion that was refused", (Refused, &[deletes]), tries_again, &[Again]),
        told("throwing away an edit that was refused", (Refused, &[edits]), throws_away, &[Cancelled]),
        told("throwing away a deletion that was refused", (Refused, &[deletes]), throws_away, &[Cancelled]),

        past("the end of a poll", |_| ends_poll(), "/send/org.matrix.msc3381.poll.end/"),
        past("a message forwarded to another room", |_| forwards(), "/rooms/!there:localhost/send/"),
        past("a reaction that the server has, taken back", |_| reacts(ItemRef::Event(LIKED.to_owned())), "/redact/"),
    ]
}

fn says(words: &str) -> MatrixCmd {
    MatrixCmd::Send {
        send: 1,
        room_id: HERE.to_owned(),
        message: crate::format::parse(words),
        reply_to: None,
    }
}

fn writes_text(_: ItemRef) -> MatrixCmd {
    says(BEFORE)
}

fn answers() -> MatrixCmd {
    MatrixCmd::Send {
        send: 1,
        room_id: HERE.to_owned(),
        message: crate::format::parse("hello"),
        reply_to: Some(BOBS.to_owned()),
    }
}

fn in_thread(command: MatrixCmd) -> MatrixCmd {
    MatrixCmd::InThread {
        root: ROOT.to_owned(),
        command: Box::new(command),
    }
}

fn mine_there() -> ItemRef {
    ItemRef::Event(MINE_THERE.to_owned())
}

/// (It says what is said before, as an edit is one of the things that are written before.)
fn edits(item: ItemRef) -> MatrixCmd {
    MatrixCmd::Edit {
        send: 2,
        room_id: HERE.to_owned(),
        item,
        message: crate::format::parse(BEFORE),
    }
}

fn asks(question: &str) -> MatrixCmd {
    MatrixCmd::SendPoll {
        room_id: HERE.to_owned(),
        question: question.to_owned(),
        answers: vec!["Yes".to_owned(), "No".to_owned()],
        disclosed: true,
        max_selections: 1,
    }
}

fn asks_anew(item: ItemRef) -> MatrixCmd {
    MatrixCmd::EditPoll {
        room_id: HERE.to_owned(),
        item,
        question: "Coffee?".to_owned(),
        answers: vec!["Yes".to_owned(), "No".to_owned()],
        disclosed: true,
        max_selections: 1,
    }
}

fn votes() -> MatrixCmd {
    MatrixCmd::VotePoll {
        room_id: HERE.to_owned(),
        poll_event_id: POLL.to_owned(),
        answers: vec!["yes".to_owned()],
    }
}

fn ends_poll() -> MatrixCmd {
    MatrixCmd::EndPoll {
        room_id: HERE.to_owned(),
        poll_event_id: POLL.to_owned(),
        number: None,
    }
}

fn sticks() -> MatrixCmd {
    MatrixCmd::SendSticker {
        room_id: HERE.to_owned(),
        name: "cat".to_owned(),
        url: "mxc://localhost/cat".to_owned(),
        dimensions: None,
        size: None,
        mime: None,
    }
}

fn notes() -> OutgoingFile {
    bytes("notes.txt", "text/plain", b"notes").into()
}

fn picture() -> OutgoingFile {
    bytes("picture.png", "image/png", &png(1200, 900)).into()
}

fn sends(files: Vec<OutgoingFile>, caption: Option<&str>) -> MatrixCmd {
    MatrixCmd::SendFiles {
        send: 3,
        room_id: HERE.to_owned(),
        files,
        caption: caption.map(crate::format::parse),
        reply_to: None,
        metadata: Metadata::Keep,
        noted: Vec::new(),
    }
}

fn sends_big() -> MatrixCmd {
    MatrixCmd::BigUpload(BigUploadCmd::Start {
        upload: 4,
        attempt: 1,
        room_id: HERE.to_owned(),
        file: PickedFile::from_bytes("big.pdf", "application/pdf", vec![7; 5_000]),
        caption: None,
        reply_to: None,
        metadata: Metadata::Keep,
    })
}

fn reacts(item: ItemRef) -> MatrixCmd {
    MatrixCmd::ToggleReaction {
        room_id: HERE.to_owned(),
        item,
        key: BEFORE.to_owned(),
        shortcode: None,
    }
}

fn deletes(item: ItemRef) -> MatrixCmd {
    MatrixCmd::Redact {
        room_id: HERE.to_owned(),
        item,
        reason: Some(BEFORE.to_owned()),
    }
}

fn tries_again(item: ItemRef) -> MatrixCmd {
    MatrixCmd::Retry {
        room_id: HERE.to_owned(),
        item,
    }
}

fn throws_away(item: ItemRef) -> MatrixCmd {
    MatrixCmd::Discard {
        room_id: HERE.to_owned(),
        item,
    }
}

fn forwards() -> MatrixCmd {
    MatrixCmd::Forward {
        from_room_id: HERE.to_owned(),
        event_id: BOBS.to_owned(),
        to_room_id: THERE.to_owned(),
        number: None,
    }
}

/// What is in the room before anything is written.
fn events() -> Vec<Value> {
    let answer = |id: &str| json!({ "id": id, "org.matrix.msc1767.text": id });
    let event = |kind: &str, id: &str, content: Value| {
        json!({
            "type": kind, "room_id": HERE, "event_id": id, "sender": fake::ME,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let poll = json!({
        "org.matrix.msc1767.text": "Tea?",
        "org.matrix.msc3381.poll.start": {
            "question": { "org.matrix.msc1767.text": "Tea?" },
            "kind": "org.matrix.msc3381.poll.disclosed",
            "max_selections": 1,
            "answers": [answer("yes"), answer("no")],
        },
    });
    let likes = json!({
        "m.relates_to": { "rel_type": "m.annotation", "event_id": LIKED, "key": BEFORE },
    });
    vec![
        said(HERE, MINE, fake::ME, "mine", None),
        said(HERE, BOBS, BOB, "from bob", None),
        said(HERE, LIKED, BOB, "also from bob", None),
        event("m.reaction", "$likes:localhost", likes),
        event("org.matrix.msc3381.poll.start", POLL, poll),
        said(HERE, ROOT, fake::ME, "a thread starts", None),
        said(HERE, MINE_THERE, fake::ME, "mine in it", Some(ROOT)),
    ]
}

/// The room, open in the app, with the switch for all rooms off.
struct Open {
    stage: Stage,
    timelines: Timelines,
    events: MatrixEventRx,
    _watches: (watch::Sender<IgnoredSet>, watch::Sender<u64>),
}

impl Open {
    async fn new() -> Self {
        let stage = Stage::with(events()).await;
        let left = LeftRooms::default();
        let (mut timelines, mut events, watches) = live_timelines_of(stage.client.clone(), &left);
        let opens = MatrixCmd::OpenRoom {
            room_id: HERE.to_owned(),
            generation: 1,
        };
        timelines.handle(opens).await;
        timeline_where(&mut events, HERE, 1, |messages| {
            let there = |id: &str| {
                messages
                    .iter()
                    .any(|m| m.item == Some(ItemRef::Event(id.into())))
            };
            there(MINE) && there(BOBS) && there(LIKED) && there(POLL)
        })
        .await;
        Self {
            stage,
            timelines,
            events,
            _watches: watches,
        }
    }

    async fn handle(&mut self, command: MatrixCmd) {
        self.timelines.handle(command).await;
        self.timelines.settle_builds().await;
    }

    /// Writes what `makes` say, one after the other, and brings it into this state. Says which
    /// message it is about.
    async fn writes_before(&mut self, state: State, makes: &[Makes]) -> ItemRef {
        let mut item = ItemRef::Event(MINE.to_owned());
        let mut in_the_room = true;
        for makes in makes {
            let command = makes(item.clone());
            in_the_room &= !matches!(command, MatrixCmd::InThread { .. });
            let reacts = matches!(command, MatrixCmd::ToggleReaction { .. });
            let changes = matches!(command, MatrixCmd::Edit { .. } | MatrixCmd::Redact { .. });
            self.handle(command).await;
            let (_, number) = self.stage.told(HERE).await;
            if !reacts && !changes {
                item = ItemRef::Transaction(number.to_string());
            }
            // The next command looks for the message among what is shown. (In a thread it waits for
            // that by itself, and what is changed here is shown already.)
            if in_the_room && !changes {
                self.is_shown(&item, |message| {
                    !reacts || message.reactions.iter().any(|reaction| reaction.own)
                })
                .await;
            }
        }
        match state {
            State::Waits => {}
            State::Leaves => {
                self.stage.holds(BEFORE);
                self.stage.switch(HERE, true);
                let came = || self.stage.has_come(BEFORE);
                until("it is on its way", came).await;
            }
            State::Refused | State::Failed => {
                let (does, ends) = match state {
                    State::Refused => (Does::Refuses, What::Refused),
                    _ => (Does::Busy, What::Fails),
                };
                self.stage.plan(BEFORE, does);
                self.stage.switch(HERE, true);
                assert_eq!(self.stage.told(HERE).await.0, ends);
                self.is_shown(&item, |message| message.failed_any()).await;
            }
        }
        self.stage.client.send_queue().set_enabled(false).await;
        item
    }

    /// Waits until the room shows `item`, and shows it like this.
    async fn is_shown(&mut self, item: &ItemRef, like_this: impl Fn(&Message) -> bool) {
        timeline_where(&mut self.events, HERE, 1, |messages| {
            let mut messages = messages.iter();
            messages.any(|message| message.item.as_ref() == Some(item) && like_this(message))
        })
        .await;
    }

    /// Writes this way, and says what is seen of it: up to as much as is expected, and what comes
    /// in a moment after that.
    async fn sees(&mut self, way: &Way) -> Result<Seen, String> {
        let (state, before) = way.before;
        let item = self.writes_before(state, before).await;
        let asked = self.stage.server.requests().len();
        self.handle((way.makes)(item)).await;
        let expected = match &way.seen {
            Seen::Told(news) => news.len(),
            Seen::Past(_) => 0,
        };
        let mut told = Vec::new();
        while told.len() < expected {
            let next = tokio::time::timeout(LONG, self.stage.news.recv()).await;
            let Ok(Ok(next)) = next else {
                break;
            };
            assert_eq!(next.room_id, HERE);
            told.push(what(&next.update));
        }
        let got = || {
            let requests = self.stage.server.requests();
            let written: Vec<_> = requests.into_iter().skip(asked).filter(writes).collect();
            written
        };
        if let Seen::Past(address) = way.seen {
            let there = || got().iter().any(|request| request.path.contains(address));
            until("it is with the server", there).await;
        }
        tokio::time::sleep(QUIET).await;
        let got = got();
        told.extend(self.stage.also_told().await);
        match (way.seen.address(), got.as_slice()) {
            (Some(address), [_]) if told.is_empty() => Ok(Seen::Past(address)),
            (None, []) if !told.is_empty() => Ok(Seen::Told(told)),
            _ => Err(format!(
                "told: {told:?}, sent to the server: {}, said: {:?}",
                got.len(),
                self.complaints()
            )),
        }
    }

    /// Why the app says something was not sent.
    fn complaints(&mut self) -> Vec<String> {
        let mut all = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            match event {
                MatrixEvent::TextNotSent { reason, .. }
                | MatrixEvent::EditNotSent { reason, .. }
                | MatrixEvent::FilesNotSent { reason, .. }
                | MatrixEvent::NotSent(reason)
                | MatrixEvent::ActionFailed(reason) => all.push(reason),
                _ => {}
            }
        }
        all
    }
}

impl Seen {
    fn address(&self) -> Option<&'static str> {
        match self {
            Self::Told(_) => None,
            Self::Past(address) => Some(address),
        }
    }
}

/// All of them are shown, also if one is not as it is written here: that is what one wants to see
/// after an update of the SDK.
#[tokio::test(flavor = "multi_thread")]
async fn every_way_to_write_is_told_on_the_channel_for_all_rooms_or_goes_at_once() {
    let running: Vec<_> = ways()
        .into_iter()
        .map(|way| {
            let name = way.name;
            let runs = tokio::spawn(async move {
                let seen = Box::pin(async { Open::new().await.sees(&way).await }).await;
                let as_expected = seen.as_ref() == Ok(&way.seen);
                (as_expected, format!("{seen:?}"))
            });
            (name, runs)
        })
        .collect();
    let mut others = Vec::new();
    for (name, runs) in running {
        let (as_expected, seen) = match runs.await {
            Ok(seen) => seen,
            Err(_) => (false, "it did not get that far (see above)".to_owned()),
        };
        println!("{name:<45} {seen}");
        if !as_expected {
            others.push(name);
        }
    }
    assert!(others.is_empty(), "not as in the table: {others:?}");
}

/// Somebody who adds a command that goes through a send queue adds a row.
#[test]
fn every_command_that_goes_through_a_send_queue_has_a_way_in_the_table() {
    fn itself(command: &MatrixCmd) -> &MatrixCmd {
        match command {
            MatrixCmd::InThread { command, .. } => itself(command),
            _ => command,
        }
    }
    let rows: Vec<MatrixCmd> = ways()
        .iter()
        .map(|way| (way.makes)(ItemRef::Event(MINE.to_owned())))
        .collect();
    for command in one_of_each() {
        let has_a_row = rows
            .iter()
            .any(|row| discriminant(itself(row)) == discriminant(itself(&command)));
        match goes(&command) {
            Goes::Queue(_) => assert!(has_a_row, "no way in the table for {command:?}"),
            Goes::Past(_) => {}
            Goes::Nowhere => assert!(!has_a_row, "{command:?} is said to write nothing"),
        }
    }
}
