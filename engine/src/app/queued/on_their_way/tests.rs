//! A file counts once at every moment between Enter and its arrival, and never not at all.

use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::question::About;
use crate::app::tests::{connected, key, type_text};
use crate::app::voice::VoiceNote;
use crate::files::{Picked, PickedFile, Source};
use crate::input::KeyCode;
use crate::manage::Confirm;
use crate::matrix::{BigUploadState, BigUploadUpdate, MatrixCmd, MatrixEvent, Queued};
use crate::model::ItemRef;
use crate::platform::Platform;
use crate::time::given::GivenClock;

/// The rooms, by their place in the list. A is open at first.
const A: usize = 0;
const B: usize = 1;

/// Which question is asked. Both count in the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asks {
    Logout,
    Leaving,
}

const BOTH: [Asks; 2] = [Asks::Logout, Asks::Leaving];

/// The app in the browser, where files can be large, and a worker that says what it is told to.
struct Stage {
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,
    clock: GivenClock,
    asks: Asks,
}

impl Stage {
    fn new(asks: Asks) -> Self {
        let clock = GivenClock::start();
        let (mut app, _, commands) = connected();
        app.set_platform(Platform::Browser);
        Self {
            app,
            commands,
            clock,
            asks,
        }
    }

    /// Enter with these files and this caption, in the conversation that is open. The number of the
    /// last send of small files.
    fn sends(&mut self, files: Vec<Picked>, caption: &str) -> u64 {
        self.app.on_files(files);
        self.presses_enter(caption)
    }

    fn presses_enter(&mut self, caption: &str) -> u64 {
        type_text(&mut self.app, caption);
        self.app.after_a_pause();
        self.app.on_event(key(KeyCode::Enter));
        assert!(self.app.attachments().is_empty(), "they are sent");
        self.app.attach.last_send()
    }

    /// The question is asked anew, of the room `room` if it is about one, and stands. The worker
    /// finds `queued` in the send queue.
    fn asks(&mut self, room: usize, queued: Queued) {
        self.app.modal = None;
        self.app.open_room(room);
        self.asked();
        match self.asks {
            Asks::Logout => self.app.perform(Action::OpenSettings),
            Asks::Leaving => self.app.perform(Action::LeaveRoom),
        }
        self.app.set_window_asks(Some(match self.asks {
            Asks::Logout => About::Logout,
            Asks::Leaving => About::Row(Confirm::Leave),
        }));
        self.finds(queued);
    }

    /// The numbers the worker was asked with since the last time.
    fn asked(&mut self) -> Vec<u64> {
        let sent = std::iter::from_fn(|| self.commands.try_recv().ok());
        sent.filter_map(|command| match command {
            MatrixCmd::AskQueued { request, .. } => Some(request),
            _ => None,
        })
        .collect()
    }

    /// The worker answers what it was asked last.
    fn finds(&mut self, queued: Queued) {
        let request = self.asked().pop().expect("the worker is asked");
        self.app.on_matrix(MatrixEvent::Queued {
            request: Some(request),
            queued,
            drafts: Vec::new(),
        });
    }

    /// What the question that stands says is not sent.
    fn lost(&self) -> String {
        let rooms = self.app.rooms_in_question().expect("the question stands");
        let listed = self.app.not_sent_in(&rooms).listed();
        listed.map_or_else(|| "nothing".to_owned(), |(all, _)| all)
    }

    /// The same, asked anew in the room that is open.
    fn lost_now(&mut self, queued: Queued) -> String {
        self.asks(self.app.active, queued);
        let lost = self.lost();
        self.app.modal = None;
        lost
    }

    fn told_of(&mut self, send: u64, at: usize, refused: Option<&str>) {
        self.app.on_matrix(MatrixEvent::FileOfSend {
            send,
            at,
            result: match refused {
                None => Ok(ItemRef::Transaction(format!("{send}-{at}"))),
                Some(reason) => Err(reason.to_owned()),
            },
        });
    }

    fn all_sent(&mut self, send: u64) {
        self.app.on_matrix(MatrixEvent::FilesSent(send));
    }

    fn uploads(&mut self, upload: u64, state: BigUploadState) {
        self.app.on_matrix(MatrixEvent::BigUpload(BigUploadUpdate {
            upload,
            attempt: 1,
            state,
        }));
    }

    /// A file that is on its way for so long is shown in the chat.
    fn a_second_passes(&mut self) {
        self.clock.pass(Duration::from_millis(1_100));
        self.app.on_tick();
    }

    fn stand_ins(&self) -> usize {
        let messages = self.app.messages().iter();
        messages.filter(|message| message.local.is_some()).count()
    }

    /// Del on the first file in the chat that is not in the send queue.
    fn deletes(&mut self) {
        let mut messages = self.app.messages().iter();
        let at = messages.position(|message| message.local.is_some());
        self.app.timeline.selected = Some(at.expect("a file on its way is shown"));
        self.app.perform(Action::Focus(Pane::Timeline));
        self.app.perform(Action::Delete);
        self.app.perform(Action::Focus(Pane::Composer));
    }
}

fn small(name: &str) -> Picked {
    Picked::Read(Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: b"notes".as_slice().into(),
        video: None,
        small: None,
    })
}

/// (Its bytes are few: that the page holds it makes it a large one.)
fn large(name: &str) -> Picked {
    let film = PickedFile::from_bytes(name, "video/mp4", vec![7; 1000]);
    Picked::Read(Source::Picked(film))
}

/// From the message box to the server: two files with a caption are two files, and the caption is
/// not another thing. In the send queue they are messages, as the worker counts them.
#[test]
fn a_file_counts_once_from_the_message_box_to_the_server() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        stage.app.on_files(vec![small("one.txt"), small("two.txt")]);
        assert_eq!(stage.lost_now(Queued::Nothing), "2 files", "{asks:?}");
        let send = stage.presses_enter("look");
        assert_eq!(stage.lost_now(Queued::Nothing), "2 files", "{asks:?}");
        stage.a_second_passes();
        assert_eq!(stage.stand_ins(), 2);
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), "2 files", "{asks:?}, shown in the chat");
        stage.told_of(send, 0, None);
        assert_eq!(stage.lost(), "some messages and 1 file", "{asks:?}");
        stage.app.on_tick();
        stage.finds(Queued::Something(1));
        assert_eq!(stage.lost(), "1 message and 1 file", "{asks:?}");
        stage.told_of(send, 1, None);
        stage.all_sent(send);
        stage.app.on_tick();
        stage.finds(Queued::Something(2));
        assert_eq!(stage.lost(), "2 messages", "{asks:?}");
        // They arrive, and the stand-ins may still be there for a moment.
        for left in [1, 0] {
            stage.a_second_passes();
            let queued = match left {
                0 => Queued::Nothing,
                n => Queued::Something(n),
            };
            stage.finds(queued);
            let lost = if left == 0 { "nothing" } else { "1 message" };
            assert_eq!(stage.lost(), lost, "{asks:?}");
        }
    }
}

/// The worker has said that nothing waits, and then a file goes over into the send queue: it is in
/// no number, and yet nobody reads that nothing is lost. The worker is asked at once.
#[test]
fn what_goes_over_into_the_queue_is_never_missing() {
    type Goes = fn(&mut Stage, u64);
    let one: Goes = |stage, send| stage.told_of(send, 0, None);
    let all: Goes = |stage, send| stage.all_sent(send);
    let stopped: Goes = |stage, send| {
        stage.app.on_matrix(MatrixEvent::FilesPartlySent {
            send,
            from: 1,
            reason: "stopped".to_owned(),
        });
    };
    for asks in BOTH {
        for (what, goes) in [("one", one), ("all", all), ("stopped", stopped)] {
            let mut stage = Stage::new(asks);
            let send = stage.sends(vec![small("one.txt")], "");
            stage.asks(A, Queued::Nothing);
            assert_eq!(stage.lost(), "1 file", "{asks:?}, {what}");
            goes(&mut stage, send);
            assert_eq!(stage.lost(), "some messages", "{asks:?}, {what}");
            // (No time has passed.)
            stage.app.on_tick();
            assert_eq!(stage.lost(), "some messages", "{asks:?}, {what}");
            stage.finds(Queued::Something(1));
            assert_eq!(stage.lost(), "1 message", "{asks:?}, {what}");
        }
    }
}

/// The worker says of a send that it is over a moment after it told of its last file. By then it may
/// have looked, and counted them. The question says what it said, or the user would have to read it
/// once more.
#[test]
fn the_end_of_a_send_changes_nothing_once_its_files_are_counted() {
    type Second = fn(&mut Stage, u64);
    let goes: Second = |stage, send| stage.told_of(send, 1, None);
    let is_refused: Second = |stage, send| stage.told_of(send, 1, Some("it cannot be read"));
    let is_out: Second = |stage, send| {
        let (at, taken) = (1, true);
        let out = MatrixEvent::FileTakenOut { send, at, taken };
        stage.app.on_matrix(out);
    };
    for asks in BOTH {
        for (second, queued, lost) in [
            (goes, Queued::Nothing, "nothing"),
            (goes, Queued::Something(2), "2 messages"),
            (is_refused, Queued::Nothing, "1 file"),
            (is_refused, Queued::Something(1), "1 message and 1 file"),
            (is_out, Queued::Something(1), "1 message"),
        ] {
            for stopped in [false, true] {
                let mut stage = Stage::new(asks);
                let send = stage.sends(vec![small("one.txt"), small("two.txt")], "look");
                stage.asks(A, Queued::Nothing);
                stage.told_of(send, 0, None);
                second(&mut stage, send);
                stage.app.on_tick();
                stage.finds(queued);
                assert_eq!(stage.lost(), lost, "{asks:?}, stopped: {stopped}");
                if stopped {
                    stage.app.on_matrix(MatrixEvent::FilesPartlySent {
                        send,
                        from: 2,
                        reason: "stopped".to_owned(),
                    });
                } else {
                    stage.all_sent(send);
                }
                assert_eq!(stage.lost(), lost, "{asks:?}, stopped: {stopped}");
                stage.app.on_tick();
                assert!(stage.asked().is_empty(), "there is nothing new to ask");
            }
        }
    }
}

/// The session ends, or the worker crashes, and its last word names files of which it had not told:
/// they are in the send queue, or may be.
#[test]
fn a_file_that_went_as_the_session_ended_is_never_missing() {
    for asks in BOTH {
        for (crashes, unsure, lost) in [
            (false, false, "some messages"),
            (false, true, "some messages"),
            // (What was not sent comes back with the next worker.)
            (true, false, "some messages and 1 file"),
            (true, true, "some messages and 1 file"),
        ] {
            let mut stage = Stage::new(asks);
            let send = stage.sends(vec![small("one.txt"), small("two.txt")], "");
            stage.asks(A, Queued::Nothing);
            if unsure {
                stage.told_of(send, 0, None);
                stage.app.on_tick();
                stage.finds(Queued::Nothing);
                assert_eq!(stage.lost(), "1 file", "{asks:?}");
            }
            if crashes {
                stage.app.on_matrix(MatrixEvent::WorkerCrashing);
            }
            stage.app.on_matrix(match unsure {
                true => MatrixEvent::FilesUnsure { send, from: 1 },
                false => MatrixEvent::FilesPartlySent {
                    send,
                    from: 1,
                    reason: "stopped".to_owned(),
                },
            });
            assert_eq!(stage.lost(), lost, "{asks:?}, {crashes}, {unsure}");
        }
    }
}

/// The worker looked before the file went over, and answers after it. That answer does not know of
/// the file.
#[test]
fn an_answer_from_before_does_not_count_for_what_went_over_since() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        let send = stage.sends(vec![small("one.txt")], "");
        stage.asks(A, Queued::Nothing);
        stage.a_second_passes();
        stage.told_of(send, 0, None);
        stage.finds(Queued::Nothing);
        assert_eq!(stage.lost(), "some messages", "{asks:?}");
        stage.app.on_tick();
        stage.finds(Queued::Nothing);
        assert_eq!(stage.lost(), "nothing", "{asks:?}: it is at the server");
    }
}

/// So it is with a text, which is in no number before.
#[test]
fn a_text_that_goes_over_is_never_missing() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        stage.presses_enter("hello");
        let sent = std::iter::from_fn(|| stage.commands.try_recv().ok());
        let send = sent.filter_map(|command| match command {
            MatrixCmd::Send { send, .. } => Some(send),
            _ => None,
        });
        let send = send.last().expect("it is sent");
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), "some messages", "{asks:?}");
        stage.app.on_matrix(MatrixEvent::TextQueued(send));
        assert_eq!(stage.lost(), "some messages", "{asks:?}");
        stage.app.on_tick();
        stage.finds(Queued::Something(1));
        assert_eq!(stage.lost(), "1 message", "{asks:?}");
    }
}

/// One of several is refused and is in the message box again: a file as before, and counted there.
#[test]
fn a_file_that_comes_back_counts_once() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        let files = vec![small("one.txt"), small("two.txt"), small("three.txt")];
        let send = stage.sends(files, "");
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), "3 files", "{asks:?}");
        stage.told_of(send, 0, None);
        stage.told_of(send, 1, Some("two.txt cannot be read"));
        stage.app.on_tick();
        stage.finds(Queued::Something(1));
        assert_eq!(stage.lost(), "1 message and 2 files", "{asks:?}");
        stage.told_of(send, 2, None);
        stage.all_sent(send);
        stage.app.on_tick();
        stage.finds(Queued::Something(2));
        assert_eq!(stage.lost(), "2 messages and 1 file", "{asks:?}");
    }
}

/// Files that wait in the box of one room are files, and nothing else, while some of another room
/// are on their way.
#[test]
fn a_file_in_the_message_box_counts_once_while_others_are_on_their_way() {
    let mut stage = Stage::new(Asks::Leaving);
    stage.sends(vec![small("one.txt")], "");
    stage.app.open_room(B);
    stage
        .app
        .on_files(vec![small("two.txt"), small("three.txt")]);
    stage.asks(B, Queued::Nothing);
    assert_eq!(stage.lost(), "2 files");
    stage.asks(A, Queued::Nothing);
    assert_eq!(stage.lost(), "1 file");
    stage.asks = Asks::Logout;
    stage.asks(A, Queued::Nothing);
    assert_eq!(stage.lost(), "3 files");
}

/// Del on a file that is with the worker: it counts until that has said that it is out, and no
/// longer. The caption of the last one is a draft again.
#[test]
fn a_file_that_is_taken_back_is_out_of_the_count() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        let send = stage.sends(vec![small("one.txt"), small("two.txt")], "look");
        stage.a_second_passes();
        for (at, before, after) in [(0, "2 files", "1 file"), (1, "1 file", "1 draft")] {
            stage.deletes();
            assert_eq!(stage.lost_now(Queued::Nothing), before, "{asks:?}, {at}");
            let taken = true;
            let out = MatrixEvent::FileTakenOut { send, at, taken };
            stage.app.on_matrix(out);
            assert_eq!(stage.lost_now(Queued::Nothing), after, "{asks:?}, {at}");
        }
    }
}

/// It was too late to take it back: it goes on, and counts.
#[test]
fn a_file_that_could_not_be_taken_back_counts_on() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        let send = stage.sends(vec![small("one.txt")], "");
        stage.a_second_passes();
        stage.deletes();
        let (at, taken) = (0, false);
        let stays = MatrixEvent::FileTakenOut { send, at, taken };
        stage.app.on_matrix(stays);
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), "1 file", "{asks:?}");
        stage.told_of(send, 0, None);
        assert_eq!(stage.lost(), "some messages", "{asks:?}");
    }
}

/// A large file goes its own way, and small ones chosen after it wait for it. All of them are files.
#[test]
fn a_large_file_and_those_behind_it_count_once() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        let files = vec![large("film.mp4"), small("one.txt"), small("two.txt")];
        let send = stage.sends(files, "look");
        assert_eq!(stage.lost_now(Queued::Nothing), "3 files", "{asks:?}");
        stage.uploads(1, BigUploadState::Encrypting);
        assert_eq!(stage.lost_now(Queued::Nothing), "3 files", "{asks:?}");
        // One of those that wait is taken back.
        let mut messages = stage.app.messages().iter();
        let waits = messages.position(|message| message.local.is_some_and(|it| it.waiting));
        stage.app.timeline.selected = waits;
        stage.app.perform(Action::Focus(Pane::Timeline));
        stage.app.perform(Action::Delete);
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), "2 files", "{asks:?}");
        // The large one goes over, and the small one to the worker.
        stage.uploads(1, BigUploadState::Sent);
        assert_eq!(stage.lost(), "some messages and 1 file", "{asks:?}");
        stage.app.on_tick();
        stage.finds(Queued::Something(1));
        assert_eq!(stage.lost(), "1 message and 1 file", "{asks:?}");
        stage.told_of(send, 0, None);
        stage.all_sent(send);
        stage.app.on_tick();
        stage.finds(Queued::Something(2));
        assert_eq!(stage.lost(), "2 messages", "{asks:?}");
    }
}

/// Nor is a large one missing as it goes over, also where it has no caption that goes with it.
#[test]
fn a_large_file_that_goes_over_is_never_missing() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        stage.sends(vec![large("film.mp4")], "");
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), "1 file", "{asks:?}");
        stage.uploads(1, BigUploadState::Sent);
        assert_eq!(stage.lost(), "some messages", "{asks:?}");
        stage.app.on_tick();
        stage.finds(Queued::Something(1));
        assert_eq!(stage.lost(), "1 message", "{asks:?}");
    }
}

/// A large one that failed can be tried again, and is lost with the room. Once it is given up it is
/// not, and what was written with it is a draft.
#[test]
fn a_large_file_counts_until_it_is_given_up() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        stage.sends(vec![large("film.mp4")], "look");
        stage.uploads(1, BigUploadState::Failed("too large".to_owned()));
        assert_eq!(stage.lost_now(Queued::Nothing), "1 file", "{asks:?}");
        stage.deletes();
        assert_eq!(stage.lost_now(Queued::Nothing), "1 draft", "{asks:?}");
    }
}

/// The user cancels a large one on its way. Until the worker has answered only its caption is there,
/// and then it is a draft; or it was too late, and the file is in the send queue.
#[test]
fn a_large_file_that_is_cancelled_is_out_of_the_count_unless_it_went() {
    for asks in BOTH {
        for sent in [false, true] {
            let mut stage = Stage::new(asks);
            stage.sends(vec![large("film.mp4")], "look");
            stage.uploads(1, BigUploadState::Encrypting);
            stage.deletes();
            stage.asks(A, Queued::Nothing);
            assert_eq!(stage.lost(), "some messages", "{asks:?}, {sent}");
            stage.uploads(1, BigUploadState::Cancelled { sent });
            let lost = if sent { "some messages" } else { "1 draft" };
            assert_eq!(stage.lost(), lost, "{asks:?}, {sent}");

            // Without one nothing is left to lose.
            let mut stage = Stage::new(asks);
            stage.sends(vec![large("film.mp4")], "");
            stage.uploads(1, BigUploadState::Encrypting);
            stage.deletes();
            stage.asks(A, Queued::Nothing);
            assert_eq!(stage.lost(), "nothing", "{asks:?}, {sent}");
            stage.uploads(1, BigUploadState::Cancelled { sent });
            let lost = if sent { "some messages" } else { "nothing" };
            assert_eq!(stage.lost(), lost, "{asks:?}, {sent}");
        }
    }
}

/// A voice message recorded here is called that on its way, too.
#[test]
fn a_voice_message_on_its_way_counts_as_one() {
    for asks in BOTH {
        let mut stage = Stage::new(asks);
        let scope = stage.app.attach_scope().expect("a room is open");
        let voice = VoiceNote::from_bytes(b"OggS".to_vec(), Duration::from_secs(3), vec![1]);
        stage.app.attach.add_voice(scope, voice, 4);
        stage.app.on_files(vec![small("one.txt")]);
        let both = "1 voice message and 1 file";
        assert_eq!(
            stage.lost_now(Queued::Nothing),
            both,
            "{asks:?}, in the box"
        );
        let send = stage.presses_enter("");
        stage.asks(A, Queued::Nothing);
        assert_eq!(stage.lost(), both, "{asks:?}, on its way");
        stage.told_of(send, 0, None);
        stage.app.on_tick();
        stage.finds(Queued::Something(1));
        assert_eq!(stage.lost(), "1 message and 1 file", "{asks:?}");
    }
}

/// Two sends of one room, one of them in a thread, and one of another room. Whoever leaves a room
/// loses what goes there, a logout loses all.
#[test]
fn each_room_has_its_own_files_and_those_of_its_threads() {
    let mut stage = Stage::new(Asks::Leaving);
    let root = crate::app::tests::remote("root", "ann", "a thread begins");
    let first = crate::app::tests::timeline(&stage.app, vec![root]);
    stage.app.on_matrix(first);
    let first = stage.sends(vec![small("one.txt"), small("two.txt")], "look");
    let second = stage.sends(vec![small("three.txt")], "");
    stage.app.open_thread(0);
    assert!(stage.app.thread_open());
    let in_thread = stage.sends(vec![small("four.txt")], "in the thread");
    stage.app.close_thread();
    stage.app.open_room(B);
    let elsewhere = stage.sends(vec![small("five.txt")], "");
    let all = [first, second, in_thread, elsewhere];
    assert!(all.is_sorted_by(|one, next| one < next), "{all:?}");

    let say = |stage: &mut Stage, a: &str, b: &str, logout: &str| {
        for (asks, room, lost) in [
            (Asks::Leaving, A, a),
            (Asks::Leaving, B, b),
            (Asks::Logout, A, logout),
        ] {
            stage.asks = asks;
            stage.asks(room, Queued::Nothing);
            assert_eq!(stage.lost(), lost, "{asks:?}, {room}");
        }
    };
    say(&mut stage, "4 files", "1 file", "5 files");
    stage.told_of(in_thread, 0, None);
    stage.all_sent(in_thread);
    say(&mut stage, "3 files", "1 file", "4 files");
    stage.all_sent(first);
    stage.all_sent(second);
    say(&mut stage, "nothing", "1 file", "1 file");

    // What goes over in one room is no news to whoever leaves another.
    stage.asks = Asks::Leaving;
    stage.asks(A, Queued::Nothing);
    stage.all_sent(elsewhere);
    assert_eq!(stage.lost(), "nothing");
    stage.app.on_tick();
    assert!(stage.asked().is_empty(), "nor is the worker asked again");
}

/// The question in full and in short, as it is on the screen.
#[test]
fn the_questions_call_them_files() {
    let mut stage = Stage::new(Asks::Logout);
    stage.sends(vec![small("one.txt"), small("two.txt")], "look");
    stage.asks(A, Queued::Nothing);
    let losses = stage.app.logout_losses();
    let all = "2 files are not sent yet: logging out drops them.";
    assert_eq!(losses.as_deref(), Some(all));
    let short = stage.app.logout_losses_in_short();
    assert_eq!(short.as_deref(), Some("Lost: 2 unsent files"));
    stage.asks(A, Queued::Something(1));
    let losses = stage.app.logout_losses();
    let all = "1 message and 2 files are not sent yet: logging out drops them.";
    assert_eq!(losses.as_deref(), Some(all));

    stage.asks = Asks::Leaving;
    stage.asks(A, Queued::Nothing);
    let losses = stage.app.leaving_loses();
    assert_eq!(losses.as_deref(), Some("2 files not sent yet are lost"));
    let short = stage.app.leaving_loses_in_short();
    assert_eq!(short.as_deref(), Some("lost: 2 unsent files"));
}

/// Where something went over stays out of the logs.
#[test]
fn the_debug_output_does_not_say_where_something_went_over() {
    let mut stage = Stage::new(Asks::Logout);
    stage.app.queued.went_over("!secret:example.org");
    let said = format!("{:?}", stage.app.queued);
    assert!(!said.contains("secret"), "{said}");
}
