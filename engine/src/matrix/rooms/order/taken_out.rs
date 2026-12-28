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
use crate::matrix::late_members::LateMembers;
use crate::matrix::rooms::stopped::{Held, with_a_slow_store};
use crate::matrix::rooms::tests::app_in;
use crate::matrix::{
    BigUploadCmd, MatrixHandle, OutgoingFile, Unfenced, WaitingFile, until_answers_given,
};
use crate::picture_metadata::Metadata;
use crate::upload::tests::{Scratch, bytes, png};
use crate::user_fs::ReadProgress;
use crate::user_fs::tests::OwnSlots;

const FILES: [&str; 3] = ["one.txt", "two.txt", "three.txt"];
const CAPTION: &str = "the three of them";
const BEFORE: &str = "first this";

/// Where the file is when the user takes it out.
#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    /// The whole message waits for its turn in the room.
    BehindAText,
    /// The files before it went, and all places where files are read are taken.
    WaitsToBeRead,
    IsRead,
    Went,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    GoesOn,
    Ends,
    Crashes,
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
        lanes.set_late_members(LateMembers::fenced_by(fence.fenced.clone()));
        lanes.set_unfenced(Unfenced::of(&fence.unfenced));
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
        // As many as the app takes for being read: it shows the files of what is sent after them.
        // (The worker does not hear of these.)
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
                assert_eq!(*result, Ok(()));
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
    }

    /// Until the app knows that `n` messages wait in the room.
    async fn are_waiting(&mut self, n: usize) {
        while self.waiting != n {
            let next = tokio::time::timeout(Duration::from_secs(20), self.stage.events.recv());
            let event = next.await.unwrap_or_else(|_| panic!("{n} are to wait"));
            self.app_hears(event.expect("the lanes go on"));
        }
    }

    /// The files that the app shows as on their way, as they are shown.
    fn shown(&self) -> Vec<&str> {
        let messages = self.app.messages().iter();
        let on_way = messages.filter(|message| message.local.is_some());
        on_way.map(|message| message.body.as_str()).collect()
    }

    /// Del on the file `name`, which the app shows; the worker hears of it, and the app of that.
    async fn takes_out(&mut self, name: &str) {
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
        self.hears();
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
        When::Went => {
            reads.let_go(&FILES[..=at]);
            if let Some(next) = FILES.get(at + 1) {
                reads.has_begun(next).await;
            }
            sent.have_gone(at + 1).await;
        }
    }
    sent.hears();

    let noted_before = sent.shown().len();
    if when == When::Went {
        // Del and the news of it crossed.
        assert!(!sent.shown().iter().any(|shown| shown.contains(name)));
        let command = MatrixCmd::TakeFileOut {
            send: sent.send,
            at,
        };
        sent.stage.timelines.handle_in_session(command).await;
        sent.hears();
        assert_eq!(toast(&sent.app), "", "{what}");
    } else {
        sent.takes_out(name).await;
    }
    let out = matches!(when, When::BehindAText | When::WaitsToBeRead);
    if out {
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
    } else if when == When::IsRead {
        let said = "This file is being read; it can be cancelled after that";
        assert_eq!(toast(&sent.app), said, "{what}");
        assert_eq!(sent.shown().len(), noted_before, "{what}");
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
    }
    assert!(sent.shown().is_empty(), "{what}");
    // Where no file is left that did not go, all is sent.
    let all = left.is_empty() || then == Then::GoesOn;
    assert_eq!(sent.ended, Some(all), "{what}");
    // The caption goes with the first file, or is back.
    let caption = if expected.is_empty() { CAPTION } else { "" };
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
        Then::GoesOn | Then::Ends => Vec::new(),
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
            When::Went,
        ] {
            for then in [Then::GoesOn, Then::Ends, Then::Crashes] {
                let what = format!("{name} {when:?} {then:?}");
                in_time(&what, taken_out(&what, at, when, then)).await;
            }
        }
    }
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

/// A picture that was pasted is not read from the disk. It is begun as soon as its turn comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_picture_that_is_made_ready_is_not_taken_out() {
    let mut stage = Stage::open().await;
    let (begins, begun) = std::sync::mpsc::channel();
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new((begins, held));
    let prepare = move |file, metadata, limit, _| {
        let held = held.lock().unwrap();
        held.0.send(()).unwrap();
        held.1.recv().unwrap();
        crate::matrix::upload::prepare(file, metadata, limit, None)
    };
    stage.timelines.uploads.prepare_with(Arc::new(prepare));
    let pasted = bytes("pasted.txt", "text/plain", b"pasted").into();
    let command = sends_all(vec![pasted], Vec::new());
    stage.timelines.handle_in_session(command).await;
    let begun = move || begun.recv_timeout(Duration::from_secs(20)).unwrap();
    tokio::task::spawn_blocking(begun).await.unwrap();
    let takes = MatrixCmd::TakeFileOut { send: 1, at: 0 };
    stage.timelines.handle_in_session(takes).await;
    let taken = std::iter::from_fn(|| stage.events.try_recv().ok()).find_map(|event| match event {
        MatrixEvent::FileTakenOut { taken, .. } => Some(taken),
        _ => None,
    });
    assert_eq!(taken, Some(false));
    let_go.send(()).unwrap();
    let went = in_time("the picture", stage.took_no_more_than(1)).await;
    assert_eq!(says_what(&went[0]), format!("pasted.txt: {CAPTION}"));
}

/// `files` with a caption, and the pictures among them without their metadata.
fn sends_all(files: Vec<OutgoingFile>, noted: Vec<u64>) -> MatrixCmd {
    MatrixCmd::SendFiles {
        metadata: Metadata::Remove,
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
    let command = sends_all(vec![picture.into(), notes], Vec::new());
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
    let stores = scratch.0.join("stores");
    let mut stage =
        Stage::with(async |server| fake::client_with_databases(server, &stores).await).await;
    stage.timelines.handle(opens()).await;
    timeline_where(&mut stage.events, ROOM, 1, |_| true).await;
    stage.sends(false).await;
    let place = OwnSlots::new(&scratch.0, 2);
    let two = scratch.file(FILES[1], b"notes");
    let (_still_read, reading) = place.reads(FILES[1]);
    place.wait_for(1, 0).await;
    reading.abort();
    let _ = reading.await;

    let noted = [11, 12, 13];
    let waiting = noted.iter().zip(FILES).map(|(upload, name)| WaitingFile {
        upload: *upload,
        name: name.to_owned(),
        size: 5,
    });
    let waiting = MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: ROOM.to_owned(),
        files: waiting.collect(),
    });
    stage.timelines.handle_in_session(waiting).await;
    let in_memory = |name| bytes(name, "text/plain", b"notes").into();
    let files = vec![in_memory(FILES[0]), two.into(), in_memory(FILES[2])];
    let mut store = Held::begin().await;
    let command = sends_all(files, noted.to_vec());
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
