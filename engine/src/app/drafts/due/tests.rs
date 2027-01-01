use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::drafts::tests::{connected, key};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::platform::Platform;
use crate::time::given::GivenClock;

/// A moment of somebody who types: a key goes down with every second one.
const STEP: Duration = Duration::from_millis(50);

/// What the store makes of a draft that it is given.
#[derive(Clone, Copy, PartialEq)]
enum Answers {
    Stored,
    Refused,
    /// Not yet.
    Nothing,
}

/// The app with somebody at it, by a clock that stands still but for [`Desk::goes_on`].
struct Desk {
    clock: GivenClock,
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,
    answers: Answers,
    /// The answer to the last draft, where the store has not said it yet.
    owes: Option<(String, Option<String>, u64)>,
    steps: u32,
    /// What the store was given, and after how many milliseconds.
    given: Vec<(u128, String)>,
}

impl Desk {
    fn new(answers: Answers) -> Self {
        let clock = GivenClock::start();
        let (mut app, commands) = connected();
        app.on_tick();
        Self {
            clock,
            app,
            commands,
            answers,
            owes: None,
            steps: 0,
            given: Vec::new(),
        }
    }

    /// `time` passes, with a tick four times a second as in life; `press` is done ten times a second
    /// meanwhile.
    fn goes_on(&mut self, time: Duration, mut press: impl FnMut(&mut App)) {
        for _ in 0..time.as_millis() / STEP.as_millis() {
            if self.steps.is_multiple_of(2) {
                press(&mut self.app);
            }
            if self.steps.is_multiple_of(5) {
                self.app.on_tick();
            }
            self.store();
            self.clock.pass(STEP);
            self.steps += 1;
        }
    }

    fn types(&mut self, time: Duration) {
        let mut letters = ('a'..='z').cycle();
        self.goes_on(time, |app| {
            app.on_event(key(KeyCode::Char(letters.next().unwrap())));
        });
    }

    fn rests(&mut self, time: Duration) {
        self.goes_on(time, |_| {});
    }

    /// The store takes what it was given, and answers or not.
    fn store(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            let (thread, command) = match command {
                MatrixCmd::InThread { root, command } => (Some(root), *command),
                command => (None, command),
            };
            let MatrixCmd::SaveDraft {
                room_id,
                text,
                save,
                ..
            } = command
            else {
                continue;
            };
            let now = (STEP * self.steps).as_millis();
            self.given.push((now, text));
            self.owes = Some((room_id, thread, save));
            self.says(self.answers);
        }
    }

    /// The store answers to the last draft.
    fn says(&mut self, answers: Answers) {
        if answers == Answers::Nothing {
            return;
        }
        let (room_id, thread, save) = self.owes.take().expect("a draft is not answered yet");
        self.app.on_matrix(match answers {
            Answers::Refused => MatrixEvent::DraftNotSaved {
                room_id,
                thread,
                save,
            },
            _ => MatrixEvent::DraftSaved {
                room_id,
                thread,
                save,
            },
        });
    }

    /// What the store was given since this was asked last: when, and how many letters.
    fn when(&mut self) -> Vec<(u128, usize)> {
        let given = std::mem::take(&mut self.given);
        given.iter().map(|(at, text)| (*at, text.len())).collect()
    }

    fn texts(&mut self) -> Vec<String> {
        let given = std::mem::take(&mut self.given);
        given.into_iter().map(|(_, text)| text).collect()
    }
}

const fn secs(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

/// Before, nothing was stored until there was a pause: a crash took all that was written since the
/// last one.
#[test]
fn what_somebody_writes_without_a_pause_is_stored_every_few_seconds() {
    let mut desk = Desk::new(Answers::Stored);
    desk.types(secs(20));
    // (With the first tick after 5 s, counted from the first letter that is not stored.)
    assert_eq!(desk.when(), [(5_000, 51), (10_250, 103), (15_500, 156)]);
    desk.rests(secs(60));
    let whole = desk.app.composer.text().to_owned();
    assert_eq!(whole.len(), 200);
    assert_eq!(desk.given.len(), 1, "after the pause, and once");
    assert!(desk.given[0].0 <= 21_250);
    assert_eq!(desk.texts(), [whole]);
}

/// Also one that the terminal tells as a key that repeats, and one that takes letters away.
#[test]
fn a_held_key_counts_as_typing() {
    let mut desk = Desk::new(Answers::Stored);
    let held = |code| {
        move |app: &mut App| {
            let mut key = KeyEvent::new(code, KeyModifiers::NONE);
            key.kind = KeyEventKind::Repeat;
            app.on_event(InputEvent::Key(key));
        }
    };
    desk.goes_on(secs(6), held(KeyCode::Char('a')));
    assert_eq!(desk.when(), [(5_000, 51)]);
    desk.goes_on(secs(5), held(KeyCode::Backspace));
    let when = desk.when();
    assert!(
        matches!(when[..], [(10_250, letters)] if letters < 51),
        "{when:?}"
    );
}

/// The text of a shell's own field comes as a whole with each letter: the browser's.
#[test]
fn what_is_written_in_the_field_of_a_page_is_stored_every_few_seconds_too() {
    let mut desk = Desk::new(Answers::Stored);
    let mut text = String::new();
    desk.goes_on(secs(11), |app| {
        text.push('a');
        app.on_event(InputEvent::Edit {
            text: text.clone(),
            cursor: text.len(),
        });
    });
    assert_eq!(desk.when(), [(5_000, 51), (10_250, 103)]);
}

/// A store that takes its time is given one draft of a conversation at a time, and what was written
/// meanwhile once it has answered: at once, with a pause or without, and also where it refused.
#[test]
fn a_slow_store_is_given_the_next_draft_once_it_has_answered() {
    for answer in [Answers::Stored, Answers::Refused] {
        for stops in [false, true] {
            let mut desk = Desk::new(Answers::Nothing);
            desk.types(secs(12));
            if stops {
                desk.rests(secs(12));
            } else {
                desk.types(secs(12));
            }
            assert_eq!(desk.when(), [(5_000, 51)], "{stops}");
            desk.says(answer);
            desk.rests(Duration::from_millis(250));
            let whole = desk.app.composer.text().to_owned();
            assert_eq!(desk.texts(), [whole], "{stops}");
            // It has all of it then.
            desk.says(Answers::Stored);
            desk.rests(secs(120));
            assert!(desk.when().is_empty(), "{stops}");
        }
    }
}

/// An answer that never comes does not keep all later drafts from the store: it is given the next one
/// after half a minute. That is no answer, though, and nothing counts as stored without one.
#[test]
fn a_store_that_says_nothing_is_given_the_next_draft_after_half_a_minute() {
    let mut desk = Desk::new(Answers::Nothing);
    desk.types(secs(70));
    assert_eq!(desk.when(), [(5_000, 51), (35_000, 351), (65_000, 651)]);
    assert!(!desk.app.drafts_stored());
    desk.rests(secs(60));
    assert_eq!(desk.when(), [(95_000, 700)], "the whole of it");
    desk.rests(secs(600));
    assert!(desk.when().is_empty(), "nothing was written since");
    assert!(!desk.app.drafts_stored(), "nobody has said so");
    desk.says(Answers::Stored);
    assert!(desk.app.drafts_stored());
}

/// A store that refuses whatever it is given is not asked again and again: with nothing new to
/// store the pauses grow, from the first one on, though it refused an older text before.
#[test]
fn a_slow_store_that_refuses_is_asked_less_and_less_often() {
    let mut desk = Desk::new(Answers::Nothing);
    desk.types(secs(6));
    desk.rests(secs(4));
    assert_eq!(desk.when(), [(5_000, 51)]);
    desk.answers = Answers::Refused;
    desk.says(Answers::Refused);
    desk.rests(secs(100));
    assert_eq!(
        desk.when(),
        [(10_000, 60), (15_000, 60), (30_000, 60), (90_000, 60)]
    );
}

/// Nor is one that refuses at once asked more often by somebody who types on.
#[test]
fn a_store_that_refuses_is_asked_every_few_seconds_while_somebody_types_on() {
    let mut desk = Desk::new(Answers::Refused);
    desk.types(secs(21));
    let when: Vec<u128> = desk.when().into_iter().map(|(at, _)| at).collect();
    assert_eq!(when.len(), 4, "{when:?}");
    let apart = when.windows(2).map(|pair| pair[1] - pair[0]);
    assert!(apart.min() >= Some(5_000), "{when:?}");
}

/// Something that has the draft stored at once.
type Done = dyn Fn(&mut App);

/// What cannot wait does not wait for the store: it has not answered to the draft before, and is given
/// the one there is now all the same. Nobody would give it that later.
#[test]
fn a_draft_is_stored_at_once_where_it_has_to_be_whatever_the_store_has_still_to_answer() {
    let all: [(&str, &Done); 6] = [
        ("another room is opened", &|app| {
            app.perform(Action::OpenRoom(1));
        }),
        ("a thread is opened", &|app| app.open_thread(0)),
        ("the page is hidden", &App::flush_draft),
        ("the page goes", &|app| {
            app.user_id = Some("@me:x".to_owned());
            app.set_platform(Platform::Browser);
            app.take_in_what_a_page_left();
            assert!(app.drafts_of_a_page_that_goes().is_some());
        }),
        ("files go with a caption", &App::save_draft_before_files),
        ("the app is closed", &App::shut_down_worker),
    ];
    for (what, done) in all {
        let mut desk = Desk::new(Answers::Nothing);
        desk.types(secs(6));
        assert_eq!(desk.when(), [(5_000, 51)], "{what}");
        let whole = desk.app.composer.text().to_owned();
        done(&mut desk.app);
        desk.store();
        assert_eq!(desk.texts(), [whole], "{what}");
    }
    // A message that is sent is its draft until it is safe, and is none from then on.
    let mut desk = Desk::new(Answers::Nothing);
    desk.types(secs(6));
    desk.texts();
    let whole = desk.app.composer.text().to_owned();
    desk.app.on_event(key(KeyCode::Enter));
    desk.store();
    assert_eq!(desk.texts(), [whole]);
    let send = desk.app.drafts.last_send();
    desk.app.on_matrix(MatrixEvent::TextQueued(send));
    desk.store();
    assert_eq!(desk.texts(), [""]);
}

/// The draft of a conversation that is left goes at once, and that of the next one has its own time:
/// it does not count from what was written elsewhere, and waits for no answer to that.
#[test]
fn a_conversation_that_is_left_has_its_draft_stored_and_the_next_one_begins_anew() {
    for answers in [Answers::Stored, Answers::Nothing] {
        let mut desk = Desk::new(answers);
        desk.types(secs(3));
        assert!(desk.when().is_empty());
        desk.app.perform(Action::OpenRoom(1));
        desk.app.perform(Action::Focus(Pane::Composer));
        desk.app.note_draft();
        desk.types(secs(4));
        assert_eq!(desk.when(), [(3_000, 30)], "the room that was left");
        desk.types(secs(2));
        assert_eq!(desk.when(), [(8_000, 51)], "the one that is open now");
    }
}

/// What is no draft does not become one by somebody writing on, and with nothing new there is
/// nothing to store.
#[test]
fn what_is_no_draft_is_not_stored_however_long_somebody_writes() {
    // The path of an upload.
    let mut desk = Desk::new(Answers::Stored);
    for letter in "/upload ".chars() {
        desk.app.on_event(key(KeyCode::Char(letter)));
    }
    desk.types(secs(12));
    assert!(desk.app.composer.text().len() > 100);
    assert_eq!(desk.texts(), Vec::<String>::new());

    // The new text of a message, with a draft that waits meanwhile.
    let mut desk = Desk::new(Answers::Stored);
    desk.types(secs(1));
    desk.rests(secs(2));
    assert_eq!(desk.texts().len(), 1);
    desk.app.timeline.selected = Some(1);
    desk.app.perform(Action::Edit);
    desk.types(secs(12));
    assert!(desk.app.composer.text().len() > 100);
    assert_eq!(desk.texts(), Vec::<String>::new());

    // A letter that is written and taken away again, for as long as one likes.
    let mut desk = Desk::new(Answers::Stored);
    let mut there = false;
    desk.goes_on(secs(4), |app| {
        there = !there;
        app.on_event(key(match there {
            true => KeyCode::Char('a'),
            false => KeyCode::Backspace,
        }));
    });
    assert_eq!(desk.app.composer.text(), "");
    desk.rests(secs(12));
    // Nor while nobody writes.
    desk.goes_on(secs(12), |app| app.on_event(key(KeyCode::Left)));
    assert_eq!(desk.texts(), Vec::<String>::new());
}

/// With nobody there to answer, a draft does not wait for an answer: it is kept here as ever until
/// there is a worker again.
#[test]
fn without_a_worker_a_draft_does_not_wait_for_the_store() {
    let mut desk = Desk::new(Answers::Nothing);
    desk.app.user_id = Some("@me:x".to_owned());
    desk.types(secs(6));
    assert_eq!(desk.texts().len(), 1);
    desk.app.on_matrix(MatrixEvent::SessionRestarting);
    desk.types(secs(6));
    desk.rests(secs(2));
    assert_eq!(desk.texts(), Vec::<String>::new());
    let whole = desk.app.composer.text().to_owned();
    let scope = desk.app.draft_scope().unwrap();
    let kept = desk.app.offline_drafts.kept(Some("@me:x"), &scope);
    assert_eq!(kept, Some(&whole));
}
