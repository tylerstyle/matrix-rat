//! What was sent and waits for longer than a moment before it is in the send queue: until then
//! it is not in the chat, and its text is not in the message box any more. So the box says how
//! much waits in the conversation it is for, and for what. What waits in the queue itself is in
//! [`super::queue_waits`], and the box says it where nothing waits before it.

use std::collections::HashMap;

use super::App;
use crate::action::Action;
use crate::matrix::{HeldUp, LaneStep as Step, Waiting};
use crate::model::ItemRef;
use crate::text::sanitize_line;

/// By the room's id: what the worker said last.
#[derive(Default, PartialEq)]
pub(crate) struct SendsWait {
    before_the_queue: HashMap<String, Waiting>,
    /// Why nothing goes out of its send queue.
    pub(super) queues: HashMap<String, HeldUp>,
    /// The message the user is on the way to, in a conversation that is being asked for. Whatever ends a
    /// jump ends this too (`App::cancel_pending_jump`).
    pub(super) leads_to: Option<ItemRef>,
}

/// How many rooms, and none of them by its id.
impl std::fmt::Debug for SendsWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (before, queues) = (self.before_the_queue.len(), self.queues.len());
        write!(f, "SendsWait({before}, {queues} in their queues)")
    }
}

impl SendsWait {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// In words that fit where there is room, and in few.
#[derive(PartialEq)]
pub(crate) struct Said {
    pub(crate) wide: String,
    pub(crate) narrow: String,
    /// What a click on it does. There is something then that the user has to see to.
    pub(crate) leads_to: Option<Action>,
}

/// Not the words: a file can be named in them.
impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Said").finish_non_exhaustive()
    }
}

/// After "3 messages wait: ", and after "3 wait: " where that has no room: a phone's Send button
/// takes some of the width, so the short words have 16 columns at most. Only a file's name is cut.
fn step_words(step: &Step) -> (String, String) {
    let (wide, narrow) = match step {
        Step::Opening => ("opening the conversation", "opening the chat"),
        Step::Loading(what) => return (format!("for {what}"), "loading message".to_owned()),
        Step::Limit => ("asking for the size limit", "checking size"),
        Step::Metadata => ("looking at the pictures", "reading pictures"),
        Step::Reading(name) => {
            let words = format!("reading {}", sanitize_line(name));
            return (words.clone(), words);
        }
        Step::Fence => ("another tab is in use", "other tab in use"),
        Step::Earlier => ("for an earlier message", "for an older one"),
        Step::Writing => ("saving it", "saving it"),
    };
    (wide.to_owned(), narrow.to_owned())
}

impl App {
    pub(super) fn on_sends_wait(&mut self, room_id: String, waiting: Option<Waiting>) {
        match waiting {
            // The crash's rescue gives everything back, and nothing waits then.
            Some(_) if self.worker_crashing => {}
            Some(waiting) => {
                self.sends_wait.before_the_queue.insert(room_id, waiting);
            }
            None => {
                self.sends_wait.before_the_queue.remove(&room_id);
            }
        }
    }

    /// What waits in the conversation the message box is for.
    pub(crate) fn sends_wait_here(&self) -> Option<Said> {
        self.waits_before_the_queue()
            .or_else(|| self.queue_waits_here())
    }

    fn waits_before_the_queue(&self) -> Option<Said> {
        let waiting = &self.sends_wait.before_the_queue;
        let waiting = waiting.get(self.open_room_id()?)?;
        let here = self.threads.open_root();
        let mut all = waiting.messages.iter();
        let (_, n) = all.find(|(root, n)| root.as_deref() == here && *n > 0)?;
        let (wide_step, narrow_step) = step_words(&waiting.step);
        // What another conversation waits for has no room beside its place.
        let (place, narrow_step) = match (waiting.first.as_deref(), here) {
            (first, here) if first == here => ("", narrow_step),
            (None, _) => ("in the room, ", "for the room".to_owned()),
            (Some(_), None) => ("in a thread, ", "for a thread".to_owned()),
            (Some(_), Some(_)) => ("in another thread, ", "for other thread".to_owned()),
        };
        let (wide, narrow) = match n {
            1 => ("1 message waits".to_owned(), "1 waits".to_owned()),
            n => (format!("{n} messages wait"), format!("{n} wait")),
        };
        Some(Said {
            wide: format!("{wide}: {place}{wide_step}"),
            narrow: format!("{narrow}: {narrow_step}"),
            leads_to: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::matrix::MatrixEvent;

    const THREAD: &str = "$root";

    fn reading(messages: &[(Option<&str>, usize)], first: Option<&str>) -> Waiting {
        Waiting {
            messages: messages
                .iter()
                .map(|(root, n)| (root.map(ToOwned::to_owned), *n))
                .collect(),
            first: first.map(ToOwned::to_owned),
            step: Step::Reading("holiday.jpg".to_owned()),
        }
    }

    fn drawn(app: &mut App, (width, height): (u16, u16)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    fn waits(app: &mut App, waiting: Option<Waiting>) {
        let room_id = app.open_room_id().unwrap().to_owned();
        app.on_matrix(MatrixEvent::SendsWait { room_id, waiting });
    }

    #[test]
    fn debug_output_names_no_room_and_no_file() {
        let mut waits = SendsWait::default();
        let waiting = reading(&[(Some(THREAD), 2)], Some(THREAD));
        let room = || "!secret:example.org".to_owned();
        waits.before_the_queue.insert(room(), waiting);
        let not_sent = HeldUp::NotSent(Some(crate::matrix::NotSent {
            thread: Some(THREAD.to_owned()),
            item: crate::model::ItemRef::Transaction("secret".to_owned()),
        }));
        waits.queues.insert(room(), not_sent);
        let said = Said {
            wide: "2 messages wait: reading holiday.jpg".to_owned(),
            narrow: "2 wait: reading holiday.jpg".to_owned(),
            leads_to: None,
        };
        let output = format!("{waits:?} {said:?}");
        for private in ["secret", "example", "holiday", THREAD] {
            assert!(!output.contains(private), "{output}");
        }
        let rooms = "SendsWait(1, 1 in their queues)";
        assert!(output.contains(rooms), "{output}");
    }

    /// Beside the Send button, which takes the most of a small phone's width where that has 36 columns.
    /// Only a file's name is ever cut.
    #[test]
    fn each_reason_can_be_read_whole_on_a_phone() {
        let steps = [
            Step::Opening,
            Step::Loading("the message you answer"),
            Step::Limit,
            Step::Metadata,
            Step::Fence,
            Step::Earlier,
            Step::Writing,
        ];
        let says = |step: &Step, first: Option<&str>, here: Option<&str>, words: &str| {
            for (width, n, in_few) in [
                (36, 1, "1 waits"),
                (36, 12, "12 wait"),
                (37, 1, "1 waits"),
                (37, 12, "12 wait"),
                (41, 12, "12 wait"),
            ] {
                let mut app = App::demo();
                app.key_bar = true;
                if let Some(root) = here {
                    app.enter_thread_from_jump(root.to_owned());
                }
                let mut waiting = reading(&[(here, n)], first);
                waiting.step = step.clone();
                waits(&mut app, Some(waiting));
                let said = app.sends_wait_here().unwrap();
                assert_eq!(said.narrow, format!("{in_few}: {words}"));
                let screen = drawn(&mut app, (width, 30));
                assert!(screen.contains('➤'), "{screen}");
                let whole = [said.wide, said.narrow].map(|words| format!(" {words} "));
                assert!(whole.iter().any(|line| screen.contains(line)), "{screen}");
            }
        };
        for step in &steps {
            says(step, None, None, &step_words(step).1);
        }
        says(&Step::Limit, Some(THREAD), None, "for a thread");
        says(&Step::Limit, None, Some(THREAD), "for the room");
        says(
            &Step::Limit,
            Some("$other"),
            Some(THREAD),
            "for other thread",
        );
    }

    /// It takes no line of its own: nothing on the screen moves as it comes and goes.
    #[test]
    fn the_message_box_says_what_waits_to_be_sent_and_for_what() {
        for (size, name, says) in [
            (
                (80, 24),
                "holiday.jpg",
                " 2 messages wait: reading holiday.jpg ",
            ),
            (
                (41, 12),
                "holiday.jpg",
                " 2 messages wait: reading holiday.jpg ",
            ),
            (
                (41, 12),
                "holiday-2026.jpg",
                " 2 wait: reading holiday-2026.jpg ",
            ),
        ] {
            let mut app = App::demo();
            app.focus = crate::action::Pane::Composer;
            let before = drawn(&mut app, size);
            let mut waiting = reading(&[(None, 2)], None);
            waiting.step = Step::Reading(name.to_owned());
            waits(&mut app, Some(waiting));
            let with = drawn(&mut app, size);
            assert!(with.contains(says), "{with}");
            let differ = before.lines().zip(with.lines()).filter(|(a, b)| a != b);
            assert_eq!(differ.count(), 1, "{before}\n{with}");
            waits(&mut app, None);
            assert_eq!(drawn(&mut app, size), before);
        }
    }

    #[test]
    fn a_long_name_is_cut_and_what_it_holds_does_no_harm() {
        let mut app = App::demo();
        app.focus = crate::action::Pane::Composer;
        let mut waiting = reading(&[(None, 12)], None);
        waiting.step = Step::Reading(format!("\u{1b}[31m\n{}.jpg", "holiday".repeat(30)));
        waits(&mut app, Some(waiting));
        let with = drawn(&mut app, (41, 12));
        assert!(with.contains(" 12 wait: reading"), "{with}");
        assert!(with.contains('…'), "{with}");
        assert!(!with.contains('\u{1b}'));
    }

    #[test]
    fn each_conversation_says_what_waits_in_it() {
        let mut app = App::demo();
        let said = |app: &App| app.sends_wait_here().map(|said| said.wide);
        waits(&mut app, Some(reading(&[(Some(THREAD), 1)], Some(THREAD))));
        assert_eq!(said(&app), None);
        let both = [(Some(THREAD), 1), (None, 3)];
        waits(&mut app, Some(reading(&both, Some(THREAD))));
        let in_a_thread = "3 messages wait: in a thread, reading holiday.jpg";
        assert_eq!(said(&app).as_deref(), Some(in_a_thread));

        app.enter_thread_from_jump(THREAD.to_owned());
        assert_eq!(
            said(&app).as_deref(),
            Some("1 message waits: reading holiday.jpg")
        );
        waits(&mut app, Some(reading(&both, None)));
        let in_the_room = "1 message waits: in the room, reading holiday.jpg";
        assert_eq!(said(&app).as_deref(), Some(in_the_room));
        waits(&mut app, Some(reading(&both, Some("$other"))));
        let elsewhere = "1 message waits: in another thread, reading holiday.jpg";
        assert_eq!(said(&app).as_deref(), Some(elsewhere));
    }

    #[test]
    fn nothing_waits_any_more_once_the_worker_has_crashed() {
        let mut app = App::demo();
        waits(&mut app, Some(reading(&[(None, 1)], None)));
        assert!(app.sends_wait_here().is_some());
        app.on_matrix(MatrixEvent::WorkerCrashing);
        app.clear_in_flight_for_restart();
        waits(&mut app, Some(reading(&[(None, 1)], None)));
        assert_eq!(app.sends_wait_here(), None);
    }
}
