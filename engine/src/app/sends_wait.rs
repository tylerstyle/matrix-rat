//! What was sent and waits for longer than a moment before it is in the send queue: until then
//! it is not in the chat, and its text is not in the message box any more. So the box says how
//! much waits in the conversation it is for, and for what.

use std::collections::HashMap;

use super::App;
use crate::matrix::{LaneStep as Step, Waiting};
use crate::text::sanitize_line;

/// By the room's id: what the worker said last.
#[derive(Default, PartialEq)]
pub(crate) struct SendsWait(HashMap<String, Waiting>);

/// How many rooms, and none of them by its id.
impl std::fmt::Debug for SendsWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SendsWait({})", self.0.len())
    }
}

impl SendsWait {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// In words that fit where there is room, and in few.
#[derive(PartialEq)]
pub(crate) struct Said {
    pub(crate) wide: String,
    pub(crate) narrow: String,
}

/// Not the words: a file can be named in them.
impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Said").finish_non_exhaustive()
    }
}

/// After "3 messages wait: ", or "3 wait: " in a narrow window, where the whole has to fit.
fn step_words(step: &Step) -> String {
    match step {
        Step::Opening => "opening the conversation".to_owned(),
        Step::Loading(what) => format!("for {what}"),
        Step::Limit => "asking for the size limit".to_owned(),
        Step::Metadata => "looking at the pictures".to_owned(),
        Step::Reading(name) => format!("reading {}", sanitize_line(name)),
        Step::Fence => "another tab is in use".to_owned(),
        Step::Earlier => "for an earlier message".to_owned(),
        Step::Writing => "saving it".to_owned(),
    }
}

impl App {
    pub(super) fn on_sends_wait(&mut self, room_id: String, waiting: Option<Waiting>) {
        match waiting {
            // The crash's rescue gives everything back, and nothing waits then.
            Some(_) if self.worker_crashing => {}
            Some(waiting) => {
                self.sends_wait.0.insert(room_id, waiting);
            }
            None => {
                self.sends_wait.0.remove(&room_id);
            }
        }
    }

    /// What waits in the conversation the message box is for.
    pub(crate) fn sends_wait_here(&self) -> Option<Said> {
        let waiting = self.sends_wait.0.get(self.open_room_id()?)?;
        let here = self.threads.open_root();
        let mut all = waiting.messages.iter();
        let (_, n) = all.find(|(root, n)| root.as_deref() == here && *n > 0)?;
        let place = match (waiting.first.as_deref(), here) {
            (first, here) if first == here => "",
            (None, _) => "in the room, ",
            (Some(_), None) => "in a thread, ",
            (Some(_), Some(_)) => "in another thread, ",
        };
        let what = format!("{place}{}", step_words(&waiting.step));
        let (wide, narrow) = match n {
            1 => ("1 message waits".to_owned(), "1 waits".to_owned()),
            n => (format!("{n} messages wait"), format!("{n} wait")),
        };
        Some(Said {
            wide: format!("{wide}: {what}"),
            narrow: format!("{narrow}: {what}"),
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
        waits.0.insert("!secret:example.org".to_owned(), waiting);
        let said = Said {
            wide: "2 messages wait: reading holiday.jpg".to_owned(),
            narrow: "2 wait: reading holiday.jpg".to_owned(),
        };
        let output = format!("{waits:?} {said:?}");
        for private in ["secret", "example", "holiday", THREAD] {
            assert!(!output.contains(private), "{output}");
        }
        assert!(output.contains("SendsWait(1)"), "{output}");
    }

    /// Only a file's name is ever cut.
    #[test]
    fn each_reason_can_be_read_whole_on_a_phone() {
        let steps = [
            Step::Opening,
            Step::Loading("the message you answer"),
            Step::Loading("the message you changed"),
            Step::Limit,
            Step::Metadata,
            Step::Fence,
            Step::Earlier,
            Step::Writing,
        ];
        for step in steps {
            let mut app = App::demo();
            let words = step_words(&step);
            let mut waiting = reading(&[(None, 12)], None);
            waiting.step = step;
            waits(&mut app, Some(waiting));
            let screen = drawn(&mut app, (41, 12));
            // After "12 messages wait" where that fits, or else after "12 wait".
            assert!(screen.contains(&format!(" wait: {words} ")), "{screen}");
        }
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
