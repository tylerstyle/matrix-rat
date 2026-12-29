//! The user takes a file out of a message with several, at each moment on its way: the files that
//! are left go on in their order, with the caption, and the one that is out goes nowhere, whatever
//! happens then.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::big_upload::take_interrupted;
use crate::matrix::outbox::Outbox;
use crate::matrix::rooms::stopped::{Held, with_a_slow_store};
use crate::matrix::rooms::tests::app_in;
use crate::matrix::verify::tests::worker_paths;
use crate::matrix::{
    BigUploadCmd, MatrixHandle, OutgoingFile, SecretStoreMode, WaitingFile, WorkerOptions,
    spawn_with, until_answers_given,
};
use crate::picture_metadata::Metadata;
use crate::upload::tests::{Scratch, bytes, png};
use crate::user_fs::ReadProgress;
use crate::user_fs::tests::OwnSlots;

mod meanwhile;

const FILES: [&str; 3] = ["one.txt", "two.txt", "three.txt"];
const CAPTION: &str = "the three of them";
const BEFORE: &str = "first this";
/// What Del says of a file that is on the way into the send queue, or just got there.
const TOO_LATE: &str = "This file is just being sent; cancel it again in a moment";

/// Where the file is when the user takes it out.
#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    /// The whole message waits for its turn in the room. (The write fence is up, which holds what
    /// is before it.)
    BehindAText,
    /// The files before it went, and all places where files are read are taken.
    WaitsToBeRead,
    IsRead,
    /// It is ready, and nothing may be written into the send queue. (The write fence is up.)
    WaitsToBeWritten,
    /// It is in the send queue, and the app has not heard of that yet.
    Went,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    GoesOn,
    Ends,
    Crashes,
    /// The user leaves the room.
    Leaves,
}

/// Which files are being read, and which of them may be done with it.
#[derive(Default)]
struct Reads {
    begun: Mutex<HashSet<String>>,
    let_go: Mutex<HashSet<String>>,
}

impl Reads {
    fn let_go(&self, names: &[&str]) {
        let names = names.iter().map(|name| (*name).to_owned());
        self.let_go.lock().unwrap().extend(names);
    }

    async fn has_begun(&self, name: &str) {
        let begun = async {
            while !self.begun.lock().unwrap().contains(name) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let begun = tokio::time::timeout(Duration::from_secs(20), begun).await;
        begun.unwrap_or_else(|_| panic!("{name} is to be read"));
    }
}

/// The app and the worker, and a message with [`FILES`] that is on its way between them.
struct Sent {
    stage: Stage,
    app: App,
    asked: UnboundedReceiver<MatrixCmd>,
    fence: MatrixHandle,
    reads: Arc<Reads>,
    /// The one place where the files are read.
    place: OwnSlots,
    send: u64,
    /// The places of those that went, as the app was told.
    went: Vec<usize>,
    /// How the whole message ended, once the app was told: whether all of it was sent.
    ended: Option<bool>,
    /// How many messages wait in the room, as the app was told last.
    waiting: usize,
    _scratch: Scratch,
}

/// A test that waits for something that never comes fails. (What it waits for by itself has less
/// time than this, and says better what is missing.)
async fn in_time<T>(what: &str, work: impl Future<Output = T>) -> T {
    let done = tokio::time::timeout(Duration::from_secs(40), work).await;
    done.unwrap_or_else(|_| panic!("{what}: it does not end"))
}

fn press(app: &mut App, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    app.on_event(InputEvent::Key(key));
}

/// The files in the composer.
fn attached(app: &App) -> Vec<&str> {
    let files = app.attachments().iter();
    files.map(|file| file.name.as_str()).collect()
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(said, _)| said)
}

impl Sent {
    /// The message is written in the app, and the worker has it. With `behind` a text is before
    /// it that cannot go yet. With `full`, the place where files are read is taken.
    async fn new(behind: bool, full: bool) -> (Self, Option<std::sync::mpsc::Sender<()>>) {
        let mut stage = Stage::open().await;
        let (fence, _) = MatrixHandle::for_test();
        let lanes = &mut stage.timelines.lanes;
        // (The app is told at once how much waits.)
        lanes.set_limits(Limits {
            moment: Duration::ZERO,
            ..Limits::default()
        });
        lanes.set_outbox(Outbox::nobody_behind(fence.fence_is_up.subscribe()));
        if behind {
            fence.arm_write_fence();
            stage.timelines.handle_in_session(says(BEFORE)).await;
        }
        let reads = Arc::new(Reads::default());
        let gate = reads.clone();
        let prepare = move |file: OutgoingFile, metadata, limit, progress| {
            let crate::upload::Source::Path(path) = &file.source else {
                panic!("a file on the disk");
            };
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let progress: Option<ReadProgress> = progress;
            if let Some(progress) = &progress {
                progress.opened();
            }
            gate.begun.lock().unwrap().insert(name.clone());
            for _ in 0..4_000 {
                if gate.let_go.lock().unwrap().contains(&name) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            crate::matrix::upload::prepare(file, metadata, limit, None)
        };
        stage.timelines.uploads.prepare_with(Arc::new(prepare));
        let scratch = Scratch::new(&format!(
            "taken-out-{}",
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let place = OwnSlots::new(&scratch.0, 1);
        let taken = if full {
            let (let_go, _) = place.reads("another room's");
            place.wait_for(1, 0).await;
            Some(let_go)
        } else {
            None
        };

        let (mut app, mut asked) = app_in(ROOM);
        // As many as the app takes for being read: it has the files of what is sent after them
        // noted as waiting. (The worker does not hear of these.)
        for n in 0..4 {
            let file = scratch.file(&format!("other-{n}.txt"), b"other");
            app.on_event(InputEvent::Paste(file.display().to_string()));
            press(&mut app, KeyCode::Enter);
        }
        while asked.try_recv().is_ok() {}
        for name in FILES {
            let file = scratch.file(name, b"notes");
            app.on_event(InputEvent::Paste(file.display().to_string()));
        }
        CAPTION
            .chars()
            .for_each(|c| press(&mut app, KeyCode::Char(c)));
        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_empty() && app.attachments().is_empty());
        app.a_second_passes();
        let mut send = None;
        while let Ok(command) = asked.try_recv() {
            if let MatrixCmd::SendFiles { send: number, .. } = &command {
                send = Some(*number);
            }
            if matches!(
                command,
                MatrixCmd::SendFiles { .. } | MatrixCmd::BigUpload(_)
            ) {
                stage.timelines.handle_in_session(command).await;
            }
        }
        let sent = Self {
            stage,
            app,
            asked,
            fence,
            reads,
            place,
            send: send.expect("the worker gets it"),
            went: Vec::new(),
            ended: None,
            waiting: 0,
            _scratch: scratch,
        };
        (sent, taken)
    }

    /// The app hears what the worker says.
    fn hears(&mut self) {
        while let Ok(event) = self.stage.events.try_recv() {
            self.app_hears(event);
        }
    }

    fn app_hears(&mut self, event: MatrixEvent) {
        match &event {
            MatrixEvent::FileOfSend { at, result, .. } => {
                assert!(result.is_ok());
                self.went.push(*at);
            }
            MatrixEvent::FilesSent(_)
            | MatrixEvent::FilesNotSent { .. }
            | MatrixEvent::FilesPartlySent { .. }
            | MatrixEvent::FilesUnsure { .. } => {
                assert_eq!(self.ended, None, "it is told once: {event:?}");
                self.ended = Some(matches!(event, MatrixEvent::FilesSent(_)));
            }
            MatrixEvent::SendsWait { waiting, .. } => {
                let waiting = waiting.iter().flat_map(|waiting| &waiting.messages);
                self.waiting = waiting.map(|(_, n)| n).sum();
            }
            _ => {}
        }
        self.app.on_matrix(event);
    }

    /// Until the app knows that `n` files went.
    async fn have_gone(&mut self, n: usize) {
        while self.went.len() < n {
            let next = tokio::time::timeout(Duration::from_secs(20), self.stage.events.recv());
            let event = next.await.expect("it goes on").expect("the lanes go on");
            self.app_hears(event);
        }
        self.are_in_the_chat().await;
    }

    /// Until the chat has each message that went, in the place of its stand-in.
    async fn are_in_the_chat(&mut self) {
        let went =
            |message: &crate::model::Message| message.local.is_some() && message.item.is_some();
        while self.app.messages().iter().any(went) {
            let next = tokio::time::timeout(Duration::from_secs(20), self.stage.events.recv());
            let event = next.await.expect("it is there").expect("the lanes go on");
            self.app_hears(event);
        }
    }

    /// Until the app knows that `n` messages wait in the room.
    async fn are_waiting(&mut self, n: usize) {
        while self.waiting != n {
            let next = tokio::time::timeout(Duration::from_secs(20), self.stage.events.recv());
            let event = next.await.unwrap_or_else(|_| panic!("{n} are to wait"));
            self.app_hears(event.expect("the lanes go on"));
        }
    }

    /// The files that the app shows as on their way, as they are shown, without the four that the
    /// worker does not know of.
    fn shown(&self) -> Vec<&str> {
        let messages = self.app.messages().iter();
        let on_way = messages.filter(|message| message.local.is_some());
        let shown = on_way.map(|message| message.body.as_str());
        shown.filter(|body| !body.contains("other-")).collect()
    }

    /// What the worker says until the file at `at` is in the send queue. The app has not heard it.
    async fn goes_unheard(&mut self, at: usize) -> Vec<MatrixEvent> {
        let mut unheard = Vec::new();
        let is_it = |event: &MatrixEvent| matches!(event, MatrixEvent::FileOfSend { at: n, .. } if *n == at);
        while !unheard.last().is_some_and(is_it) {
            let next = tokio::time::timeout(Duration::from_secs(20), self.stage.events.recv());
            unheard.push(next.await.expect("it goes").expect("the lanes go on"));
        }
        unheard
    }

    /// Del on the file `name`, which the app shows; the worker hears of it, and the app of that.
    async fn takes_out(&mut self, name: &str) {
        self.asks_to_take_out(name).await;
        self.hears();
    }

    async fn asks_to_take_out(&mut self, name: &str) {
        let messages = self.app.messages();
        let is_it = |message: &crate::model::Message| message.body.contains(name);
        self.app.timeline.selected = messages.iter().position(is_it);
        self.app.perform(Action::Focus(Pane::Timeline));
        self.app.perform(Action::Delete);
        let asked = std::iter::from_fn(|| self.asked.try_recv().ok());
        let asked: Vec<_> = asked
            .filter(|command| matches!(command, MatrixCmd::TakeFileOut { .. }))
            .collect();
        assert_eq!(asked.len(), 1, "{name}");
        for command in asked {
            self.stage.timelines.handle_in_session(command).await;
        }
    }
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// What the server took: a text, the name of a file, or that and its caption.
fn says_what(sent: &Value) -> String {
    let body = sent["body"].as_str().unwrap();
    match sent["filename"].as_str() {
        Some(name) => format!("{name}: {body}"),
        None => body.to_owned(),
    }
}

/// The user takes out the file at `at`. Looks at what the user is told, at what the server gets, at
/// what is back in the composer, and at what the next start would tell of as lost.
async fn taken_out(what: &str, at: usize, when: When, then: Then) {
    let name = FILES[at];
    let (mut sent, mut full) = Sent::new(
        when == When::BehindAText,
        when == When::WaitsToBeRead && at == 0,
    )
    .await;
    let reads = sent.reads.clone();
    match when {
        When::BehindAText => {}
        When::WaitsToBeRead if at == 0 => sent.place.wait_for(1, 1).await,
        When::WaitsToBeRead => {
            // Somebody else gets in line before it.
            reads.let_go(&FILES[..at - 1]);
            reads.has_begun(FILES[at - 1]).await;
            full = Some(sent.place.reads("another room's").0);
            sent.place.wait_for(1, 1).await;
            reads.let_go(&FILES[..at]);
            sent.have_gone(at).await;
            sent.place.wait_for(1, 1).await;
        }
        When::IsRead => {
            reads.let_go(&FILES[..at]);
            reads.has_begun(name).await;
            sent.have_gone(at).await;
        }
        When::WaitsToBeWritten => {
            reads.let_go(&FILES[..at]);
            reads.has_begun(name).await;
            sent.have_gone(at).await;
            sent.fence.arm_write_fence();
            reads.let_go(&[name]);
            sent.place.wait_for(0, 0).await;
        }
        When::Went => {
            reads.let_go(&FILES[..at]);
            reads.has_begun(name).await;
            sent.have_gone(at).await;
        }
    }
    sent.hears();

    let noted_before = sent.shown().len();
    let out = when != When::Went;
    if out {
        sent.takes_out(name).await;
        // The next is read already while nothing may be written.
        if let (When::WaitsToBeWritten, Some(next)) = (when, FILES.get(at + 1)) {
            reads.has_begun(next).await;
        }
        let said = format!("{name}: upload cancelled, nothing was sent");
        assert_eq!(toast(&sent.app), said, "{what}");
        assert_eq!(sent.shown().len(), noted_before - 1, "{what}");
        // The caption is shown with the first that is left.
        let captions = sent
            .shown()
            .iter()
            .map(|shown| shown.contains(CAPTION))
            .collect::<Vec<_>>();
        let first: Vec<bool> = (0..captions.len())
            .map(|n| n == 0 && sent.went.is_empty())
            .collect();
        assert_eq!(captions, first, "{what}");
    } else {
        // Del and the news of it cross: the user hears of that, whichever comes first.
        reads.let_go(&[name]);
        let unheard = sent.goes_unheard(at).await;
        sent.asks_to_take_out(name).await;
        for event in unheard {
            sent.app_hears(event);
        }
        sent.hears();
        assert_eq!(toast(&sent.app), TOO_LATE, "{what}");
        sent.are_in_the_chat().await;
        assert_eq!(sent.shown().len(), noted_before - 1, "{what}");
    }

    let went = sent.went.clone();
    let left: Vec<usize> = (0..FILES.len())
        .filter(|n| !went.contains(n) && !(out && *n == at))
        .collect();
    let all_go = || {
        drop(full);
        reads.let_go(&FILES);
        sent.fence.disarm_write_fence();
    };
    let expected: Vec<usize>;
    match then {
        Then::GoesOn => {
            all_go();
            sent.stage.timelines.handle_in_session(says(THEN)).await;
            sent.stage.timelines.lanes.empty().await;
            sent.hears();
            sent.are_in_the_chat().await;
            expected = went.iter().chain(&left).copied().collect();
            assert_eq!(sent.went, expected, "{what}");
            assert_eq!(attached(&sent.app), [""; 0], "{what}");
        }
        Then::Ends => {
            sent.stage.timelines.stop().await;
            all_go();
            sent.hears();
            expected = went.clone();
            // The session is over, and with some gone the others are only told of.
            let back: Vec<&str> = left.iter().map(|n| FILES[*n]).collect();
            if went.is_empty() {
                assert_eq!(attached(&sent.app), back, "{what}");
            } else {
                assert_eq!(attached(&sent.app), [""; 0], "{what}");
                let of = went.len() + left.len();
                let told = match left.len() {
                    0 => String::new(),
                    1 => format!("1 of {of} files was not sent"),
                    n => format!("{n} of {of} files were not sent"),
                };
                assert!(
                    toast(&sent.app).contains(&told),
                    "{what}: {}",
                    toast(&sent.app)
                );
            }
        }
        Then::Crashes => {
            sent.app.on_matrix(MatrixEvent::WorkerCrashing);
            let answers = sent.stage.timelines.events.clone();
            let (fresh, events, watches) = live_timelines_of(
                sent.stage.timelines.client.clone(),
                &crate::matrix::left::LeftRooms::default(),
            );
            drop(std::mem::replace(&mut sent.stage.timelines, fresh));
            until_answers_given(&answers).await;
            all_go();
            sent.hears();
            sent.app.on_worker_crashed(true);
            expected = went.clone();
            let mut back = vec!["other-0.txt", "other-1.txt", "other-2.txt", "other-3.txt"];
            back.extend(left.iter().map(|n| FILES[*n]));
            assert_eq!(attached(&sent.app), back, "{what}");
            drop((events, watches));
        }
        Then::Leaves => {
            let room = matrix_sdk::ruma::RoomId::parse(ROOM).unwrap();
            sent.stage.timelines.left.mark(&room);
            sent.app.on_matrix(MatrixEvent::Rooms(Vec::new()));
            all_go();
            sent.stage.timelines.lanes.empty().await;
            sent.hears();
            expected = went.clone();
            assert_eq!(attached(&sent.app), [""; 0], "{what}");
        }
    }
    assert!(sent.shown().is_empty(), "{what}");
    // Where no file is left that did not go, all is sent.
    let all = left.is_empty() || then == Then::GoesOn;
    assert_eq!(sent.ended, Some(all), "{what}");
    // The caption goes with the first file, or is back, if there is a room for it.
    let is_back = expected.is_empty() && then != Then::Leaves;
    let caption = if is_back { CAPTION } else { "" };
    assert_eq!(sent.app.composer.text(), caption, "{what}");

    let mut words: Vec<String> = Vec::new();
    if when == When::BehindAText && then == Then::GoesOn {
        words.push(BEFORE.to_owned());
    }
    for (n, file) in expected.iter().enumerate() {
        words.push(match n {
            0 => format!("{}: {CAPTION}", FILES[*file]),
            _ => FILES[*file].to_owned(),
        });
    }
    if then == Then::GoesOn {
        words.push(THEN.to_owned());
    }
    sent.stage.took(words.len()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let taken = sent.stage.took(words.len()).await;
    let said: Vec<String> = taken.iter().map(says_what).collect();
    assert_eq!(said, words, "{what}");

    // The next start does not tell of it as lost.
    let client = &sent.stage.timelines.client;
    let (noted, _) = take_interrupted(client, &AtomicBool::default()).await;
    let noted: Vec<&str> = noted.iter().map(|cut| cut.name.as_str()).collect();
    let lost: Vec<&str> = match then {
        Then::Crashes => left.iter().map(|n| FILES[*n]).collect(),
        Then::GoesOn | Then::Ends | Then::Leaves => Vec::new(),
    };
    assert_eq!(noted, lost, "{what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_taken_out_never_goes_and_the_others_do() {
    for (at, name) in FILES.into_iter().enumerate() {
        for when in [
            When::BehindAText,
            When::WaitsToBeRead,
            When::IsRead,
            When::WaitsToBeWritten,
            When::Went,
        ] {
            for then in [Then::GoesOn, Then::Ends, Then::Crashes, Then::Leaves] {
                let what = format!("{name} {when:?} {then:?}");
                in_time(&what, taken_out(&what, at, when, then)).await;
            }
        }
    }
}

/// From the moment a file is shown until the server has it: whatever the app hears, and in
/// whatever order, it is in the chat, and in the end it is there once.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_shown_stays_in_the_chat() {
    let (mut sent, _) = Sent::new(false, false).await;
    let times = |sent: &Sent| {
        let messages = sent.app.messages();
        FILES.map(|name| messages.iter().filter(|m| m.body.contains(name)).count())
    };
    assert_eq!(times(&sent), [1; 3]);
    assert_eq!(sent.shown().len(), 3);
    sent.reads.let_go(&FILES);
    let on_way = |sent: &Sent| {
        let sending = crate::model::SendState::Sending;
        let mut messages = sent.app.messages().iter();
        messages.any(|m| m.state == sending && !m.body.contains("other-"))
    };
    while sent.ended.is_none() || on_way(&sent) {
        let next = tokio::time::timeout(Duration::from_secs(20), sent.stage.events.recv());
        let event = next.await.expect("it goes on").expect("the lanes go on");
        sent.app_hears(event);
        let times = times(&sent);
        assert!(!times.contains(&0), "{times:?}");
    }
    assert_eq!(times(&sent), [1; 3]);
    assert!(sent.shown().is_empty());
    assert_eq!(sent.went, [0, 1, 2]);
}

/// One after the other, in each order: the caption is back in the composer, and what is written
/// after them does not wait for the place where they were to be read.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_waits_behind_a_message_whose_files_are_all_taken_out() {
    for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
        for behind in [false, true] {
            let (mut sent, full) = Sent::new(behind, !behind).await;
            if !behind {
                sent.place.wait_for(1, 1).await;
            }
            let before = usize::from(behind);
            for (n, at) in order.into_iter().enumerate() {
                assert!(sent.app.composer.is_empty());
                assert!(sent.shown()[0].contains(CAPTION), "{order:?}");
                sent.are_waiting(before + FILES.len() - n).await;
                sent.takes_out(FILES[at]).await;
            }
            sent.are_waiting(before).await;
            assert!(sent.shown().is_empty());
            assert_eq!(sent.app.composer.text(), CAPTION);
            assert_eq!(attached(&sent.app), [""; 0]);
            sent.fence.disarm_write_fence();
            sent.stage.timelines.handle_in_session(says(THEN)).await;
            let taken = sent.stage.took_no_more_than(1 + before);
            let taken = in_time("the next text", taken).await;
            assert_eq!(taken.last().unwrap()["body"], THEN);
            sent.hears();
            assert!(sent.ended.is_none() && sent.went.is_empty());
            drop(full);
        }
    }
}

/// `files` with a caption.
fn sends_all(metadata: Metadata, files: Vec<OutgoingFile>, noted: Vec<u64>) -> MatrixCmd {
    MatrixCmd::SendFiles {
        metadata,
        send: 1,
        room_id: ROOM.to_owned(),
        files,
        caption: Some(text(CAPTION)),
        reply_to: None,
        noted,
    }
}

/// Each picture is looked at before the first goes. One that is taken out by then is not waited
/// for there either.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_is_taken_out_is_not_looked_at_any_more() {
    let mut stage = Stage::open().await;
    let scratch = Scratch::new("taken-out-look");
    let place = OwnSlots::new(&scratch.0, 1);
    let (_full, _) = place.reads("another room's");
    place.wait_for(1, 0).await;
    let picture = scratch.file("picture.png", &png(20, 20));
    let notes = bytes("notes.txt", "text/plain", b"notes").into();
    let command = sends_all(Metadata::Remove, vec![picture.into(), notes], Vec::new());
    stage.timelines.handle_in_session(command).await;
    place.wait_for(1, 1).await;
    let takes = MatrixCmd::TakeFileOut { send: 1, at: 0 };
    stage.timelines.handle_in_session(takes).await;
    assert_eq!(stage.answers(1).await, [(1, None)]);
    // (What takes the place is still there.)
    place.wait_for(1, 0).await;
    let taken = stage.took(1).await;
    assert_eq!(taken[0]["filename"], "notes.txt");
    assert_eq!(taken[0]["body"], CAPTION);
}

/// A room at a store that works on the disk, and the files `names` noted there by their places, for
/// the next start.
async fn noted(scratch: &Scratch, names: &[&str]) -> Stage {
    let stores = scratch.0.join("stores");
    let mut stage =
        Stage::with(async |server| fake::client_with_databases(server, &stores).await).await;
    stage.timelines.handle(opens()).await;
    timeline_where(&mut stage.events, ROOM, 1, |_| true).await;
    stage.sends(false).await;
    let files = (0..).zip(names).map(|(upload, name)| WaitingFile {
        upload,
        name: (*name).to_owned(),
        size: 5,
    });
    let waiting = MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: ROOM.to_owned(),
        files: files.collect(),
    });
    stage.timelines.handle_in_session(waiting).await;
    stage
}

/// The worker crashes after each piece of work of the store while a file is being taken out. Once
/// the app knows that it is out, the next start does not know the file any more. And the app hears
/// of it before it hears that the next is sent, or all are: it would not listen any more.
#[test]
fn the_next_start_does_not_know_a_file_that_the_app_knows_to_be_out() {
    for (at, is_read) in [(0, false), (1, false), (0, true), (1, true)] {
        let tries = (0..200).map(|pieces| {
            let tries = async { in_time("a crash", crashes_meanwhile(at, is_read, pieces)).await };
            with_a_slow_store(tries)
        });
        // The worker is done with it only when the app was told.
        let not_told = tries.take_while(|told| !told).count();
        assert!((1..200).contains(&not_told), "{not_told}");
    }
}

/// The file at `at` of two is taken out, while it is read or while it waits for that. Whether the
/// app was told of that when the worker crashed.
async fn crashes_meanwhile(at: usize, is_read: bool, pieces: usize) -> bool {
    let scratch = Scratch::new("taken-out-crash");
    let mut names = [FILES[0], FILES[2]];
    names[at] = FILES[1];
    let mut stage = noted(&scratch, &names).await;
    let place = OwnSlots::new(&scratch.0, 1);
    let mut full = None;
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    if is_read {
        let held = Mutex::new(held);
        let prepare = move |file: OutgoingFile, metadata, limit, progress: Option<ReadProgress>| {
            if let Some(progress) = progress {
                progress.opened();
                let _ = held.lock().unwrap().recv();
            }
            crate::matrix::upload::prepare(file, metadata, limit, None)
        };
        stage.timelines.uploads.prepare_with(Arc::new(prepare));
    } else {
        full = Some(place.reads("another room's").0);
        place.wait_for(1, 0).await;
    }
    let mut files = names.map(|name| bytes(name, "text/plain", b"notes").into());
    files[at] = scratch.file(FILES[1], b"notes").into();
    let command = sends_all(Metadata::Keep, files.into(), vec![0, 1]);
    stage.timelines.handle_in_session(command).await;
    place.wait_for(1, usize::from(!is_read)).await;
    while stage.events.try_recv().is_ok() {}

    let mut store = Held::begin().await;
    let takes = MatrixCmd::TakeFileOut { send: 1, at };
    {
        let crashes = async {
            for _ in 0..pieces {
                store.one().await;
            }
        };
        tokio::select! {
            biased;
            () = stage.timelines.handle_in_session(takes) => {}
            () = crashes => {}
        }
    }
    store.end().await;
    // (What the message could do meanwhile if nothing held it.)
    let goes_on = stage.timelines.lanes.empty();
    let _ = tokio::time::timeout(Duration::from_millis(200), goes_on).await;
    let told: Vec<&str> = std::iter::from_fn(|| stage.events.try_recv().ok())
        .filter_map(|event| match event {
            MatrixEvent::FileTakenOut { taken, .. } => Some(if taken { "out" } else { "stays" }),
            MatrixEvent::FileOfSend { .. } => Some("one sent"),
            MatrixEvent::FilesSent(_) => Some("all sent"),
            _ => None,
        })
        .collect();
    let is_out = told.first() == Some(&"out");
    assert!(is_out || told.is_empty(), "{at}, {pieces}: {told:?}");
    let client = &stage.timelines.client;
    let (noted, _) = take_interrupted(client, &AtomicBool::default()).await;
    let noted = noted.iter().any(|cut| cut.name == FILES[1]);
    assert!(!(is_out && noted), "{at}, {pieces}: it is noted");
    drop((full, let_go));
    is_out
}

/// Its files are back in the composer already. (Another message that is sent later would tidy up.)
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_taken_out_of_a_message_that_is_over() {
    let mut stage = Stage::open().await;
    let notes = bytes(FILES[0], "text/plain", b"notes").into();
    let mut command = sends_all(Metadata::Keep, vec![notes], Vec::new());
    if let MatrixCmd::SendFiles { room_id, .. } = &mut command {
        *room_id = ASKED.to_owned();
    }
    stage.timelines.handle_in_session(command).await;
    assert!(stage.answers(1).await[0].1.is_some());
    let takes = MatrixCmd::TakeFileOut { send: 1, at: 0 };
    stage.timelines.handle_in_session(takes).await;
    let told = stage.events.try_recv().expect("an answer");
    assert!(
        matches!(told, MatrixEvent::FileTakenOut { taken: false, .. }),
        "{told:?}"
    );
}

/// The page is paused, with the write fence up or without it: the worker does what the user asks
/// for when it goes on, and before anything goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_taken_out_of_a_paused_page_does_not_go_afterwards() {
    for fenced in [false, true] {
        in_time("the paused worker", taken_out_while_paused(fenced)).await;
    }
}

async fn taken_out_while_paused(fenced: bool) {
    let taken: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = taken.clone();
    let sync = fake::syncing(|at| {
        let member = json!({ "membership": "join" });
        let create = json!({ "room_version": "10" });
        let room = json!({
            "initial": true, "joined_count": 1, "invited_count": 0, "timeline": [],
            "required_state": [
                fake::state("m.room.create", "", create),
                fake::state("m.room.member", fake::ME, member),
            ],
        });
        (at == 0).then(|| json!({ ROOM: room }))
    });
    let answer = move |request: &fake::Request| {
        let path = request.path.as_str();
        if fake::asks_for_the_limit(request) {
            return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
        }
        if path.contains("/state/m.room.encryption") {
            let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
            return Some(fake::Reply::Status(404, none.to_string()));
        }
        if path.ends_with("/upload") {
            let kept = json!({ "content_uri": "mxc://localhost/notes" });
            return Some(fake::Reply::Json(kept.to_string()));
        }
        if path.contains("/send/m.room.message/") {
            let mut log = log.lock().unwrap();
            log.push(serde_json::from_str(&request.body).unwrap());
            let sent = json!({ "event_id": format!("$sent{}:localhost", log.len()) });
            return Some(fake::Reply::Json(sent.to_string()));
        }
        sync(request)
    };
    let server = fake::Server::answering(json!({}), Box::new(answer)).await;
    let root = crate::matrix::test_folder("taken-out-paused");
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let (worker, mut events) = spawn_with(worker_paths(&root, "paused"), options);
    worker.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let mut hears = async |what: &str, is_it: &dyn Fn(&MatrixEvent) -> bool| loop {
        let event = events.recv().await;
        if is_it(&event.unwrap_or_else(|| panic!("{what}: the worker goes on"))) {
            break;
        }
    };
    let in_it = |event: &MatrixEvent| matches!(event, MatrixEvent::Rooms(all) if !all.is_empty());
    hears("the room", &in_it).await;

    let scratch = Scratch::new("taken-out-paused");
    let place = OwnSlots::new(&scratch.0, 1);
    let (full, _) = place.reads("another room's");
    place.wait_for(1, 0).await;
    let files = FILES[..2].iter().map(|name| scratch.file(name, b"notes"));
    let files = files.map(OutgoingFile::from).collect();
    worker.send(sends_all(Metadata::Keep, files, Vec::new()));
    place.wait_for(1, 1).await;
    if fenced {
        worker.arm_write_fence();
    }
    worker.send(MatrixCmd::PauseSync);
    worker.send(MatrixCmd::TakeFileOut { send: 1, at: 0 });
    let any = |event: &MatrixEvent| matches!(event, MatrixEvent::FileTakenOut { .. });
    let quiet = tokio::time::timeout(Duration::from_millis(300), hears("nothing", &any)).await;
    assert!(quiet.is_err(), "a paused worker does nothing");
    worker.disarm_write_fence();
    worker.send(MatrixCmd::ResumeSync);
    let out = |event: &MatrixEvent| matches!(event, MatrixEvent::FileTakenOut { taken: true, .. });
    hears("that it is out", &out).await;
    drop(full);
    let sent = |event: &MatrixEvent| matches!(event, MatrixEvent::FilesSent(1));
    hears("that the other is sent", &sent).await;
    while taken.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    worker.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let taken: Vec<String> = taken.lock().unwrap().iter().map(says_what).collect();
    assert_eq!(taken, [format!("{}: {CAPTION}", FILES[1])]);
    let _ = std::fs::remove_dir_all(&root);
}

/// The second of three files is refused at once, as it is still being read for something that has
/// given it up. The user takes it out at any moment there is: after each piece of work of the
/// store. Either it is out, or it comes back, and the others go in any case.
#[test]
fn a_file_that_is_refused_and_taken_out_counts_once() {
    let mut both = HashSet::new();
    for pieces in 0..200 {
        let tries = async { in_time("three files", refused_and_taken_out(pieces)).await };
        let taken = with_a_slow_store(tries);
        let Some(taken) = taken else {
            assert_eq!(both.len(), 2, "it was in time, and it was not");
            return;
        };
        both.insert(taken);
    }
    panic!("the files are not on their way after so many pieces of work");
}

/// Whether the file was out after so many `pieces` of work of the store; `None` if all was over.
async fn refused_and_taken_out(pieces: usize) -> Option<bool> {
    let scratch = Scratch::new("taken-out-refused");
    let mut stage = noted(&scratch, &FILES).await;
    let place = OwnSlots::impatient(&scratch.0, 2);
    let two = scratch.file(FILES[1], b"notes");
    let (_still_read, reading) = place.reads(FILES[1]);
    place.wait_for(1, 0).await;
    reading.abort();
    let _ = reading.await;

    let in_memory = |name| bytes(name, "text/plain", b"notes").into();
    let files = vec![in_memory(FILES[0]), two.into(), in_memory(FILES[2])];
    let mut store = Held::begin().await;
    let command = sends_all(Metadata::Remove, files, vec![0, 1, 2]);
    stage.timelines.handle_in_session(command).await;
    for _ in 0..pieces {
        store.one().await;
    }
    let mut told = Vec::new();
    let mut hears = |events: &mut MatrixEventRx| {
        while let Ok(event) = events.try_recv() {
            told.push(match event {
                MatrixEvent::FileOfSend { at, result, .. } => (at, result.is_ok()),
                MatrixEvent::FileTakenOut { at, taken, .. } => (at + 10, taken),
                MatrixEvent::FilesSent(_) => (20, true),
                MatrixEvent::FilesNotSent { .. }
                | MatrixEvent::FilesPartlySent { .. }
                | MatrixEvent::FilesUnsure { .. } => (20, false),
                _ => continue,
            });
        }
    };
    hears(&mut stage.events);
    let over = stage.timelines.lanes.empty();
    if tokio::time::timeout(Duration::ZERO, over).await.is_ok() {
        return None;
    }
    let takes = MatrixCmd::TakeFileOut { send: 1, at: 1 };
    let ends = async {
        store.end().await;
        stage.timelines.handle_in_session(takes).await;
        stage.timelines.lanes.empty().await;
    };
    ends.await;
    hears(&mut stage.events);
    let taken = told.contains(&(11, true));
    assert_eq!(told.contains(&(1, false)), !taken, "{pieces}: {told:?}");
    assert!(told.contains(&(20, true)), "{pieces}: {told:?}");
    stage.sends(true).await;
    let went = stage.took_no_more_than(2).await;
    let went: Vec<String> = went.iter().map(says_what).collect();
    let first = format!("{}: {CAPTION}", FILES[0]);
    assert_eq!(went, [first, FILES[2].to_owned()]);
    Some(taken)
}
