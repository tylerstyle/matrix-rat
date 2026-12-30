//! The user takes a file out while something is done for it: while it is read or made ready, and at
//! every moment on its way from there into the chat.

use std::sync::mpsc::{Receiver, Sender, channel};

use super::*;
use crate::model::Message;

/// What is held while it is made ready: whatever has this in its name.
const HELD: &str = "held";

/// Files are read and made ready as ever, but those that are [`HELD`] only once they are let go:
/// each is told of when it is begun, and waits for a word of its own.
fn holds(stage: &mut Stage) -> (Receiver<()>, Sender<()>) {
    let (begins, begun) = channel();
    let (let_go, held) = channel::<()>();
    let held = Mutex::new(held);
    let prepare = move |file: OutgoingFile, metadata, limit, progress: Option<ReadProgress>| {
        let name = match &file.source {
            crate::upload::Source::Path(path) => path.display().to_string(),
            crate::upload::Source::Bytes { name, .. } => name.clone(),
            crate::upload::Source::Picked(_) => panic!("a small file"),
        };
        if let Some(progress) = progress {
            progress.opened();
        }
        if name.contains(HELD) {
            let _ = begins.send(());
            let _ = held.lock().unwrap().recv();
        }
        crate::matrix::upload::prepare(file, metadata, limit, None)
    };
    stage.timelines.uploads.prepare_with(Arc::new(prepare));
    (begun, let_go)
}

async fn begins(begun: &Receiver<()>) {
    let begins = async {
        while begun.try_recv().is_err() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    in_time("a file is begun", begins).await;
}

/// `files` with a caption, as the send `send`. They answer `to`, if there is one.
fn sends_these(send: u64, files: Vec<OutgoingFile>, to: Option<&str>) -> MatrixCmd {
    let mut command = sends_all(Metadata::Keep, files, Vec::new());
    if let MatrixCmd::SendFiles {
        send: number,
        reply_to,
        ..
    } = &mut command
    {
        *number = send;
        *reply_to = to.map(str::to_owned);
    }
    command
}

/// Whether the worker says that the file at `at` of `send` is out.
async fn is_taken_out(stage: &mut Stage, send: u64, at: usize) -> bool {
    let takes = MatrixCmd::TakeFileOut { send, at };
    stage.timelines.handle_in_session(takes).await;
    let mut told = std::iter::from_fn(|| stage.events.try_recv().ok());
    let told = told.find_map(|event| match event {
        MatrixEvent::FileTakenOut { taken, .. } => Some(taken),
        _ => None,
    });
    told.expect("the worker answers")
}

fn a_file(scratch: &Scratch, name: &str, on_disk: bool) -> OutgoingFile {
    if on_disk {
        scratch.file(name, b"notes").into()
    } else {
        bytes(name, "text/plain", b"notes").into()
    }
}

/// Nothing waits for what was begun for the file: neither the next one, with which the caption goes
/// and what the message answers, nor a text after them.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_taken_out_while_it_is_made_ready_and_the_next_goes_at_once() {
    for on_disk in [false, true] {
        let mut stage = Stage::open().await;
        let (begun, let_go) = holds(&mut stage);
        let scratch = Scratch::new("taken-out-at-work");
        let _place = OwnSlots::new(&scratch.0, 2);
        let names = ["held.txt", FILES[1], FILES[2]];
        let files = names.map(|name| a_file(&scratch, name, on_disk));
        let command = sends_these(1, files.into(), Some(BOBS));
        stage.timelines.handle_in_session(command).await;
        stage.timelines.handle_in_session(says(THEN)).await;
        begins(&begun).await;
        assert!(is_taken_out(&mut stage, 1, 0).await, "{on_disk}");
        let went = in_time("the others", stage.took_no_more_than(3)).await;
        let said: Vec<String> = went.iter().map(says_what).collect();
        let first = format!("{}: {CAPTION}", FILES[1]);
        assert_eq!(said, [first.as_str(), FILES[2], THEN], "{on_disk}");
        assert_eq!(went[0]["m.relates_to"]["m.in_reply_to"]["event_id"], BOBS);
        assert!(went[1].get("m.relates_to").is_none());
        // It is made ready in the end, and nobody hears of it.
        drop(let_go);
        stage.took_no_more_than(3).await;
    }
}

/// The first is ready, and what it answers is loaded. Only the send queue may not be written to. (The
/// write fence is up.)
#[tokio::test(flavor = "multi_thread")]
async fn what_goes_with_the_first_file_goes_with_the_next_if_that_is_taken_out() {
    let mut stage = Stage::open().await;
    let (fence, _) = MatrixHandle::for_test();
    let outbox = Outbox::nobody_behind(fence.fence_is_up.subscribe());
    stage.timelines.lanes.set_outbox(outbox);
    fence.arm_write_fence();
    let files = [FILES[0], FILES[1]].map(|name| bytes(name, "text/plain", b"notes").into());
    let command = sends_these(1, files.into(), Some(BOBS));
    stage.timelines.handle_in_session(command).await;
    is_asked_for(&stage, "bobs", 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(is_taken_out(&mut stage, 1, 0).await);
    fence.disarm_write_fence();
    let went = in_time("the next", stage.took_no_more_than(1)).await;
    assert_eq!(says_what(&went[0]), format!("{}: {CAPTION}", FILES[1]));
    assert_eq!(went[0]["m.relates_to"]["m.in_reply_to"]["event_id"], BOBS);
}

/// The server was asked so many `times` for a message with `id` in its number.
async fn is_asked_for(stage: &Stage, id: &str, times: usize) {
    let asks = async {
        let is_it = |request: &&fake::Request| request.path.contains(id);
        while stage.server.requests().iter().filter(is_it).count() < times {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    in_time("the message is asked for", asks).await;
}

/// The message that is answered never comes from the server. The file is ready by then. What is next
/// goes on at once: another message, or the next file, which now needs what is answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_taken_out_while_the_message_that_it_answers_is_loaded() {
    for files in [1, 2] {
        let mut stage = Stage::open().await;
        let notes = FILES[..files].iter();
        let notes = notes.map(|name| bytes(name, "text/plain", b"notes").into());
        let command = sends_these(1, notes.collect(), Some(NEVER));
        stage.timelines.handle_in_session(command).await;
        stage.timelines.handle_in_session(says(THEN)).await;
        is_asked_for(&stage, "never", 1).await;
        assert!(is_taken_out(&mut stage, 1, 0).await);
        // (The server has ten seconds for such a message.)
        let at_once = Duration::from_secs(5);
        if files == 1 {
            let went = tokio::time::timeout(at_once, stage.took_no_more_than(1)).await;
            assert_eq!(went.expect("at once")[0]["body"], THEN);
        } else {
            let next = is_asked_for(&stage, "never", 2);
            tokio::time::timeout(at_once, next).await.expect("at once");
        }
    }
}

/// Two pictures are looked at before one of them goes, and then made ready one after the other. The
/// first is taken out after each piece of work that there is for them.
#[test]
fn a_picture_is_out_or_sent_whenever_it_is_taken_out() {
    let mut both = HashSet::new();
    for pieces in 0..200 {
        let tries = async { in_time("two pictures", first_taken_out_after(pieces)).await };
        let Some(out) = with_a_slow_store(tries) else {
            assert_eq!(both.len(), 2, "it was in time, and it was not");
            return;
        };
        both.insert(out);
    }
    panic!("the pictures are not on their way after so many pieces of work");
}

/// Whether the first of two was out after so many `pieces` of work; `None` if all was over.
async fn first_taken_out_after(pieces: usize) -> Option<bool> {
    const PICTURES: [&str; 2] = ["one.png", "two.png"];
    let scratch = Scratch::new("taken-out-pictures");
    let mut stage = noted(&scratch, &PICTURES).await;
    let files = PICTURES.map(|name| bytes(name, "image/png", &png(20, 20)).into());
    let mut store = Held::begin().await;
    let command = sends_all(Metadata::Remove, files.into(), vec![0, 1]);
    stage.timelines.handle_in_session(command).await;
    for _ in 0..pieces {
        store.one().await;
    }
    let over = stage.timelines.lanes.empty();
    if tokio::time::timeout(Duration::ZERO, over).await.is_ok() {
        return None;
    }
    let takes = MatrixCmd::TakeFileOut { send: 1, at: 0 };
    futures::join!(stage.timelines.handle_in_session(takes), store.end());
    stage.timelines.lanes.empty().await;
    let told = std::iter::from_fn(|| stage.events.try_recv().ok());
    let told = told.filter_map(|event| match event {
        MatrixEvent::FileTakenOut { taken, .. } => Some(taken),
        MatrixEvent::FilesNotSent { .. } | MatrixEvent::FilesPartlySent { .. } => {
            panic!("{pieces}: nothing is wrong with them")
        }
        _ => None,
    });
    let told: Vec<bool> = told.collect();
    assert_eq!(told.len(), 1, "{pieces}");
    stage.sends(true).await;
    let left = &PICTURES[usize::from(told[0])..];
    let went = stage.took_no_more_than(left.len()).await;
    let went: Vec<String> = went.iter().map(says_what).collect();
    let mut left: Vec<String> = left.iter().map(ToString::to_string).collect();
    left[0] = format!("{}: {CAPTION}", left[0]);
    assert_eq!(went, left, "{pieces}");
    Some(told[0])
}

/// Files are sent and taken out again, one after the other, faster than they are made ready. No
/// more of them are worked on at a time than there are places, and the user need not wait for any.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_are_taken_out_one_after_the_other_are_not_all_read_at_a_time() {
    for on_disk in [false, true] {
        let mut stage = Stage::open().await;
        let (begun, let_go) = holds(&mut stage);
        let scratch = Scratch::new("taken-out-ten");
        let places = 4;
        let _place = OwnSlots::new(&scratch.0, places);
        for n in 0..10 {
            let file = a_file(&scratch, &format!("held-{n}.txt"), on_disk);
            let send = u64::try_from(n).unwrap();
            let command = sends_these(send, vec![file], None);
            stage.timelines.handle_in_session(command).await;
            if n < places {
                begins(&begun).await;
            } else {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(is_taken_out(&mut stage, send, 0).await, "{on_disk} {n}");
        }
        assert!(begun.try_recv().is_err(), "{on_disk}");
        let last = a_file(&scratch, "last.txt", on_disk);
        let command = sends_these(10, vec![last], None);
        stage.timelines.handle_in_session(command).await;
        // One of them ends, and it goes.
        let_go.send(()).unwrap();
        let went = in_time("the last", stage.took_no_more_than(1)).await;
        assert_eq!(says_what(&went[0]), format!("last.txt: {CAPTION}"));
        assert!(begun.try_recv().is_err(), "{on_disk}");
        drop(let_go);
    }
}

/// Del in the very moment in which a file is handed over, many times: it is out, or it is sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_taken_out_or_sent_and_never_both() {
    const TIMES: u64 = 400;
    // The store in memory keeps the content of the twenty newest files: with more of them waiting,
    // the first would be refused and hold up all the others.
    const MAY_WAIT: usize = 10;
    let mut stage = Stage::open().await;
    let (begun, let_go) = holds(&mut stage);
    let mut sent = Vec::new();
    // It comes a little later if it was in time, and a little earlier if not.
    let step = Duration::from_micros(20);
    let mut late = Duration::ZERO;
    for send in 0..TIMES {
        let name = format!("held-{send}.txt");
        let file = bytes(&name, "text/plain", b"notes").into();
        let command = sends_these(send, vec![file], None);
        stage.timelines.handle_in_session(command).await;
        begins(&begun).await;
        let_go.send(()).unwrap();
        let since = crate::time::Instant::now();
        while since.elapsed() < late {
            std::hint::spin_loop();
        }
        let takes = MatrixCmd::TakeFileOut { send, at: 0 };
        stage.timelines.handle_in_session(takes).await;
        in_time("the file", stage.timelines.lanes.empty()).await;
        let (mut taken, mut went, mut ended) = (None, 0, 0);
        while let Ok(event) = stage.events.try_recv() {
            match event {
                MatrixEvent::FileTakenOut { taken: out, .. } => {
                    assert!(taken.replace(out).is_none());
                }
                MatrixEvent::FileOfSend { result, .. } => went += usize::from(result.is_ok()),
                MatrixEvent::FilesSent(_) => ended += 1,
                MatrixEvent::FilesNotSent { .. } | MatrixEvent::FilesPartlySent { .. } => {
                    panic!("{send}: it is out or sent")
                }
                _ => {}
            }
        }
        let taken = taken.expect("the worker answers");
        assert_eq!((went, ended), if taken { (0, 0) } else { (1, 1) }, "{send}");
        if taken {
            late += step;
        } else {
            sent.push(format!("{name}: {CAPTION}"));
            stage.took(sent.len().saturating_sub(MAY_WAIT)).await;
            late = late.saturating_sub(step);
        }
    }
    let times = u64::try_from(sent.len()).unwrap();
    assert!((1..TIMES).contains(&times), "{times} of {TIMES} were sent");
    let went = stage.took_no_more_than(sent.len()).await;
    let went: Vec<String> = went.iter().map(says_what).collect();
    assert_eq!(went, sent);
}

/// How Del took the file back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum How {
    /// The worker had not written it yet.
    TakenOut,
    /// It was being written: the user heard so, and pressed Del once more.
    AfterAWord,
    /// It was in the send queue.
    InTheQueue,
}

/// The app and the worker, and one file on its way between them that the app shows.
struct OneFile {
    stage: Stage,
    app: App,
    asked: UnboundedReceiver<MatrixCmd>,
    send: u64,
    _scratch: Scratch,
}

impl OneFile {
    /// Nothing goes to the server until it is let, so whatever is in the send queue stays there.
    async fn new() -> Self {
        let scratch = Scratch::new(&format!(
            "taken-back-{}",
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let stage = noted(&scratch, &[]).await;
        let (mut app, mut asked) = app_in(ROOM);
        let file = scratch.file(FILES[0], b"notes");
        app.on_event(InputEvent::Paste(file.display().to_string()));
        press(&mut app, KeyCode::Enter);
        app.a_second_passes();
        let mut asks = std::iter::from_fn(|| asked.try_recv().ok());
        let send = asks.find_map(|command| match command {
            MatrixCmd::SendFiles { send, .. } => Some(send),
            _ => None,
        });
        let send = send.expect("the worker is to get it");
        while asked.try_recv().is_ok() {}
        Self {
            stage,
            app,
            asked,
            send,
            _scratch: scratch,
        }
    }

    /// The file goes to the worker. (It is in memory, so that all of the work for it is done where
    /// the test can hold it.)
    async fn is_sent(&mut self) {
        let file = bytes(FILES[0], "text/plain", b"notes").into();
        let mut command = sends_these(self.send, vec![file], None);
        if let MatrixCmd::SendFiles { caption, .. } = &mut command {
            *caption = None;
        }
        self.stage.timelines.handle_in_session(command).await;
    }

    fn hears(&mut self) {
        while let Ok(event) = self.stage.events.try_recv() {
            self.app.on_matrix(event);
        }
    }

    /// What the chat shows of the file.
    fn shown(&self) -> Vec<&Message> {
        let messages = self.app.messages().iter();
        messages.filter(|m| m.body.contains(FILES[0])).collect()
    }

    /// Del on it: what the worker is asked to do then.
    fn is_deleted(&mut self) -> MatrixCmd {
        let mut messages = self.app.messages().iter();
        let at = messages.position(|message| message.body.contains(FILES[0]));
        assert!(at.is_some(), "it is in the chat");
        self.app.timeline.selected = at;
        self.app.perform(Action::Focus(Pane::Timeline));
        self.app.perform(Action::Delete);
        let asked = std::iter::from_fn(|| self.asked.try_recv().ok());
        let mut asked = asked.filter(|command| {
            matches!(
                command,
                MatrixCmd::TakeFileOut { .. } | MatrixCmd::Redact { .. }
            )
        });
        let command = asked.next().expect("Del does something");
        assert!(asked.next().is_none());
        command
    }

    /// Until the app shows nothing of it.
    async fn is_gone(&mut self) {
        while !self.shown().is_empty() {
            let next = tokio::time::timeout(Duration::from_secs(20), self.stage.events.recv());
            let event = next.await.expect("it goes").expect("the worker goes on");
            self.app.on_matrix(event);
        }
    }

    /// Nothing of it is left: not in the chat, and not for the server.
    async fn never_goes(&mut self) {
        self.is_gone().await;
        // (The chat shows it no more before the worker has done its part.)
        self.stage.none_waits().await;
        self.stage.sends(true).await;
        self.stage.timelines.handle_in_session(says(THEN)).await;
        let went = self.stage.took_no_more_than(1).await;
        assert_eq!(went[0]["body"], THEN);
        self.hears();
        assert!(self.shown().is_empty());
        let said = toast(&self.app);
        assert!(!said.contains("Could not"), "{said}");
    }
}

/// The user presses Del once, at any moment there is on the way of the file: after each piece of
/// work of the store. It is never without an effect: the file is out, or the user is told to press
/// it once more, or the message that it is by then is cancelled. In the end nothing was sent.
#[test]
fn del_works_at_each_moment_until_the_file_is_in_the_chat_and_there() {
    let mut came = HashSet::new();
    for pieces in 0..200 {
        let tries = async { in_time("one file", taken_back_after(pieces)).await };
        let how = with_a_slow_store(tries);
        came.insert(how);
        if how == How::InTheQueue {
            assert_eq!(came.len(), 3, "{came:?}");
            return;
        }
    }
    panic!("the file is not in the chat after so many pieces of work: {came:?}");
}

async fn taken_back_after(pieces: usize) -> How {
    let mut one = OneFile::new().await;
    let mut store = Held::begin().await;
    one.is_sent().await;
    for _ in 0..pieces {
        store.one().await;
    }
    one.hears();
    let command = one.is_deleted();
    let mut how = match command {
        MatrixCmd::Redact { .. } => How::InTheQueue,
        _ => How::TakenOut,
    };
    // The worker decides now. What it does then may need the store.
    futures::join!(one.stage.timelines.handle_in_session(command), store.end());
    one.stage.timelines.lanes.empty().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    one.hears();
    if how == How::TakenOut {
        let said = toast(&one.app).to_owned();
        if said == TOO_LATE {
            how = How::AfterAWord;
            assert_eq!(one.shown().len(), 1, "{pieces}");
            let command = one.is_deleted();
            assert!(matches!(command, MatrixCmd::Redact { .. }), "{pieces}");
            one.stage.timelines.handle_in_session(command).await;
        } else {
            let out = format!("{}: upload cancelled, nothing was sent", FILES[0]);
            assert_eq!(said, out, "{pieces}");
            assert!(one.shown().is_empty(), "{pieces}");
        }
    }
    one.never_goes().await;
    how
}

/// The app hears that the file is in the send queue a moment before it gets the message itself, and
/// the user presses Del in between.
#[tokio::test(flavor = "multi_thread")]
async fn del_works_between_the_word_that_a_file_is_queued_and_its_message() {
    for _ in 0..ROUNDS {
        let mut one = OneFile::new().await;
        one.is_sent().await;
        loop {
            let next = tokio::time::timeout(Duration::from_secs(20), one.stage.events.recv());
            let event = next.await.expect("it goes on").expect("the lanes go on");
            let is_queued = matches!(event, MatrixEvent::FileOfSend { .. });
            one.app.on_matrix(event);
            if is_queued {
                break;
            }
        }
        let command = one.is_deleted();
        assert!(matches!(command, MatrixCmd::Redact { .. }));
        let is_stand_in = |message: &&Message| message.local.is_some();
        assert!(!one.shown().iter().any(is_stand_in));
        one.stage.timelines.handle_in_session(command).await;
        in_time("the file", one.never_goes()).await;
    }
}

/// What becomes of the note of a file that is taken out, for the next start.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Note {
    Panics,
    /// The store does not do what it is asked for.
    Stuck,
}

/// The app waits for the worker's word, and the worker for the store. The other file goes on, and
/// once it is sent, the next start knows of neither.
#[tokio::test]
async fn the_app_hears_that_a_file_is_out_whatever_becomes_of_its_note() {
    for note in [Note::Panics, Note::Stuck] {
        let scratch = Scratch::new("taken-out-note");
        let names = ["held.txt", FILES[1]];
        let mut stage = noted(&scratch, &names).await;
        stage.sends(true).await;
        // The first is made ready for as long as it takes.
        stage.timelines.lanes.set_limits(Limits {
            decoding: Duration::from_secs(1 << 30),
            ..Limits::default()
        });
        let (begun, let_go) = holds(&mut stage);
        let files = names.map(|name| bytes(name, "text/plain", b"notes").into());
        let command = sends_all(Metadata::Keep, files.into(), vec![0, 1]);
        stage.timelines.handle_in_session(command).await;
        begins(&begun).await;

        let mut held = None;
        match note {
            Note::Panics => stage.timelines.big_uploads.next_forget_panics(),
            Note::Stuck => held = Some(stage.timelines.big_uploads.hold_notes().await),
        }
        // (The time goes on by hand: the first file is at work all the while.)
        tokio::time::pause();
        let time_goes_on = async {
            loop {
                tokio::time::advance(Duration::from_secs(1)).await;
            }
        };
        let out = tokio::select! {
            out = is_taken_out(&mut stage, 1, 1) => out,
            () = time_goes_on => unreachable!("it goes on for good"),
        };
        tokio::time::resume();
        assert!(out, "{note:?}");

        drop(held);
        let_go.send(()).unwrap();
        in_time("the other file", stage.timelines.lanes.empty()).await;
        let went = in_time("the server", stage.took_no_more_than(1)).await;
        assert_eq!(says_what(&went[0]), format!("held.txt: {CAPTION}"));
        let client = &stage.timelines.client;
        let (noted, more) = take_interrupted(client, &AtomicBool::default()).await;
        let noted: Vec<_> = noted.into_iter().map(|cut| cut.name).collect();
        assert_eq!((noted, more), (Vec::new(), 0), "{note:?}");
    }
}

/// The first file cannot be read, so none is sent. While the worker sees to it that the next start
/// does not know them, the user presses Del on the last: that comes back with the others, and the
/// worker does not say that it is out.
#[tokio::test(flavor = "multi_thread")]
async fn no_file_is_taken_out_of_a_send_that_has_failed() {
    let scratch = Scratch::new("taken-out-failed");
    let _place = OwnSlots::new(&scratch.0, 2);
    let mut stage = noted(&scratch, &FILES).await;
    let mut files: Vec<OutgoingFile> = vec![scratch.0.join("not there").into()];
    files.extend([FILES[1], FILES[2]].map(|name| bytes(name, "text/plain", b"notes").into()));
    let (held, forgets) = stage.timelines.big_uploads.hold_notes().await;
    let command = sends_all(Metadata::Keep, files, vec![0, 1, 2]);
    stage.timelines.handle_in_session(command).await;
    let ends = async {
        while forgets.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    in_time("the end of the send", ends).await;
    let is_taken_out = is_taken_out(&mut stage, 1, 2);
    assert!(!in_time("the worker's word", is_taken_out).await);
    drop(held);
    in_time("the send", stage.timelines.lanes.empty()).await;
    let mut told = std::iter::from_fn(|| stage.events.try_recv().ok());
    assert!(told.any(|event| matches!(event, MatrixEvent::FilesNotSent { send: 1, .. })));
}
