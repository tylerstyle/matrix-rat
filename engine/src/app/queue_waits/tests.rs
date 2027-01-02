use super::*;
use crate::app::needs::Seat;
use crate::app::samples::{self, ROOM};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{ChangesWaiting, Reaction, SendState};
use crate::ui::hit::HitId;

const THREAD: &str = "$root:example.org";
const OTHER_THREAD: &str = "$other:example.org";

/// A message of ours that is on its way. `held`: it is said to wait.
fn ours(number: &str, held: bool) -> Message {
    Message {
        id: number.to_owned(),
        item: Some(waiting(number)),
        own: true,
        body: format!("text {number}"),
        state: SendState::Sending,
        held,
        ..samples::messages()[0].clone()
    }
}

fn waiting(number: &str) -> ItemRef {
    ItemRef::Transaction(number.to_owned())
}

fn not_sent(thread: Option<&str>, item: ItemRef) -> HeldUp {
    HeldUp::NotSent(Some(NotSent {
        thread: thread.map(ToOwned::to_owned),
        item,
    }))
}

impl Seat {
    /// The open conversation has `messages` of ours that wait, below the others.
    fn waits(size: (u16, u16), messages: usize) -> Self {
        let mut seat = Self::of_size(size.0, size.1);
        let mut all = samples::messages();
        all.extend((0..messages).map(|n| ours(&n.to_string(), true)));
        seat.say(all);
        seat
    }

    fn is_held_up(&mut self, held_up: Option<HeldUp>) {
        self.app.on_matrix(MatrixEvent::QueueWaits {
            room_id: ROOM.to_owned(),
            held_up,
        });
    }

    fn says(&self) -> Option<(String, String)> {
        let said = self.app.sends_wait_here()?;
        Some((said.wide, said.narrow))
    }

    fn drawn(&mut self) -> String {
        self.seen();
        self.text()
    }

    fn clicks_on_what_was_not_sent(&mut self) {
        self.seen();
        let words = self.app.hits.rect_of(HitId::Do(Action::GoToNotSent));
        let words = words.expect("nothing to click on");
        self.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: words.x + words.width / 2,
            row: words.y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn presses_the_key(&mut self) {
        self.app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::ALT,
        )));
    }

    /// What the worker was asked to open since the last call.
    fn opened(&mut self) -> Vec<String> {
        let mut opened = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            match command {
                MatrixCmd::OpenRoom { .. } => opened.push("the room".to_owned()),
                MatrixCmd::OpenThread { root, .. } => opened.push(root),
                MatrixCmd::OpenEvent {
                    event_id,
                    thread_root,
                    ..
                } => opened.push(format!("{event_id} in {thread_root:?}")),
                _ => {}
            }
        }
        opened
    }

    fn selected(&self) -> Option<&ItemRef> {
        let selected = self.app.timeline.selected?;
        self.app.messages()[selected].item.as_ref()
    }
}

/// On a wide screen and on a phone, on the lower edge of the message box and on no line of its own.
#[test]
fn the_message_box_says_why_nothing_goes_out() {
    let here = || not_sent(None, waiting("0"));
    for (held_up, wide, narrow) in [
        (HeldUp::NoConnection, "no connection", "no connection"),
        (HeldUp::TriesAgain, "trying again soon", "retrying soon"),
        (
            HeldUp::Checking,
            "looking who is in the room",
            "checking members",
        ),
        (here(), "for one not sent", "for one not sent"),
        (
            HeldUp::NotSent(None),
            "for one not sent",
            "for one not sent",
        ),
    ] {
        let few = format!(" 2 wait: {narrow} ");
        let said = [format!(" 2 messages wait: {wide} "), few];
        for (size, any_of) in [((80, 24), &said[..1]), ((41, 12), &said)] {
            let mut seat = Seat::waits(size, 2);
            let before = seat.drawn();
            seat.is_held_up(Some(held_up.clone()));
            let with = seat.drawn();
            assert!(any_of.iter().any(|said| with.contains(said)), "{with}");
            let differ = before.lines().zip(with.lines()).filter(|(a, b)| a != b);
            assert_eq!(differ.count(), 1, "{before}\n{with}");
            seat.is_held_up(None);
            assert_eq!(seat.drawn(), before);
        }
    }
}

/// The Send button takes some of a phone's width: the more of it from 36 columns on.
#[test]
fn why_nothing_goes_out_can_be_read_whole_on_a_phone() {
    let refused = |there: Option<&str>| not_sent(there, waiting("far away"));
    // In which thread the user is, what is told, and the short words: alone, and behind a number.
    let all = [
        (None, HeldUp::NoConnection, None, "no connection"),
        (None, HeldUp::TriesAgain, None, "retrying soon"),
        (None, HeldUp::Checking, None, "checking members"),
        (None, HeldUp::NotSent(None), None, "for one not sent"),
        (
            None,
            refused(None),
            Some("✕ one was not sent"),
            "for one not sent",
        ),
        (
            Some(THREAD),
            refused(None),
            Some("✕ not sent in the room"),
            "✕ in the room",
        ),
        (
            None,
            refused(Some(THREAD)),
            Some("✕ not sent in a thread"),
            "✕ in a thread",
        ),
        (
            Some(THREAD),
            refused(Some(OTHER_THREAD)),
            Some("✕ in another thread"),
            "✕ other thread",
        ),
    ];
    for (here, held_up, alone, behind) in all {
        for (width, waits) in [36, 37, 41]
            .into_iter()
            .flat_map(|w| [(w, 0), (w, 1), (w, 12)])
        {
            let mut seat = Seat::of_size(width, 30);
            seat.app.key_bar = true;
            if let Some(root) = here {
                seat.app.enter_thread_from_jump(root.to_owned());
            }
            seat.say((0..waits).map(|n| ours(&n.to_string(), true)).collect());
            seat.is_held_up(Some(held_up.clone()));
            let words = match waits {
                0 => alone.map(ToOwned::to_owned),
                1 => Some(format!("1 waits: {behind}")),
                n => Some(format!("{n} wait: {behind}")),
            };
            let said = seat.says();
            let screen = seat.drawn();
            assert!(screen.contains('➤'), "{screen}");
            if let Some((wide, narrow)) = &said {
                let whole = [wide, narrow].map(|words| format!(" {words} "));
                assert!(whole.iter().any(|line| screen.contains(line)), "{screen}");
            }
            assert_eq!(said.map(|said| said.1), words);
        }
    }
}

#[test]
fn changes_that_wait_are_counted_too() {
    let mut seat = Seat::waits((80, 24), 0);
    seat.is_held_up(Some(HeldUp::NoConnection));
    assert_eq!(seat.says(), None, "nothing waits here");

    let mut changed = samples::messages();
    changed[0].waits.edit = true;
    seat.say(changed.clone());
    let says = |seat: &Seat| seat.says().unwrap().0;
    assert_eq!(says(&seat), "1 change waits: no connection");
    changed[1].waits = ChangesWaiting {
        reaction: true,
        ..ChangesWaiting::default()
    };
    seat.say(changed.clone());
    assert_eq!(says(&seat), "2 changes wait: no connection");
    changed[1].waits.vote = true;
    seat.say(changed.clone());
    assert_eq!(says(&seat), "3 changes wait: no connection");
    changed.push(ours("1", true));
    seat.say(changed);
    assert_eq!(says(&seat), "4 wait: no connection");
}

/// After a first try the chat says of it that it was not sent, and is tried again. So it still waits.
#[test]
fn what_is_tried_again_by_itself_is_counted_like_what_waits() {
    let reaction = |failed: bool| Reaction {
        key: "👍".to_owned(),
        count: 1,
        own: true,
        failed,
    };
    let why = || Some("the server could not be reached · trying again".to_owned());
    let text = |again: bool| {
        let mut message = ours("1", false);
        (message.state, message.send_error) = (SendState::Failed, why());
        message.tried_again.message = again;
        message
    };
    let edit = |again: bool| {
        let mut message = samples::messages()[0].clone();
        message.edit_error = why();
        message.tried_again.changes.edit = again;
        message
    };
    let deletion = |again: bool| {
        let mut message = samples::messages()[0].clone();
        message.delete_error = why();
        message.tried_again.changes.deletion = again;
        message
    };
    let reacts = |again: bool| {
        let mut message = samples::messages()[0].clone();
        message.reactions = vec![reaction(true)];
        message.reaction_error = why();
        message.tried_again.changes.reaction = again;
        message
    };
    // One of two reactions has failed, and the other waits behind it: that is said once at the message.
    let both = |again: bool| {
        let mut message = reacts(again);
        message.reactions.push(reaction(false));
        message.waits.reaction = again;
        message
    };
    let all: [(&dyn Fn(bool) -> Message, &str); 5] = [
        (&text, "1 message waits"),
        (&edit, "1 change waits"),
        (&deletion, "1 change waits"),
        (&reacts, "1 change waits"),
        (&both, "1 change waits"),
    ];
    for (held_up, step) in [
        (HeldUp::NoConnection, "no connection"),
        (HeldUp::TriesAgain, "trying again soon"),
    ] {
        for (failed, alone) in all {
            let mut seat = Seat::waits((80, 24), 0);
            seat.is_held_up(Some(held_up.clone()));
            seat.say(vec![failed(true)]);
            assert_eq!(seat.says().unwrap().0, format!("{alone}: {step}"));
            let behind = ours("2", true);
            seat.say(vec![failed(true), behind.clone()]);
            let two = seat.says().unwrap().1;
            assert!(two.starts_with("2 wait: "), "{alone}: {two}");
            // What was refused for good does not wait: the user decides about it.
            seat.say(vec![failed(false)]);
            assert_eq!(seat.says(), None, "{alone}");
            seat.say(vec![failed(false), behind]);
            assert_eq!(seat.says().unwrap().0, format!("1 message waits: {step}"));
        }
    }
}

/// What is shown is marked there. The box says nothing of it before something waits for it.
#[test]
fn what_was_not_sent_here_is_said_by_the_box_once_something_waits_for_it() {
    let mut seat = Seat::waits((80, 24), 0);
    let mut failed = samples::messages();
    failed.push(Message {
        state: SendState::Failed,
        ..ours("1", false)
    });
    seat.say(failed.clone());
    seat.is_held_up(Some(not_sent(None, waiting("1"))));
    assert_eq!(seat.says(), None);
    failed.push(ours("2", true));
    seat.say(failed);
    assert_eq!(seat.says().unwrap().0, "1 message waits: for one not sent");
    seat.clicks_on_what_was_not_sent();
    assert_eq!(seat.selected(), Some(&waiting("1")));
    assert_eq!(seat.app.focus, Pane::Timeline);
}

#[test]
fn a_click_or_the_key_leads_from_a_thread_to_what_was_not_sent_in_the_room() {
    for click in [true, false] {
        let mut seat = Seat::of_size(80, 24);
        seat.app.enter_thread_from_jump(THREAD.to_owned());
        seat.is_held_up(Some(not_sent(None, waiting("1"))));
        seat.opened();
        match click {
            true => seat.clicks_on_what_was_not_sent(),
            false => seat.presses_the_key(),
        }
        assert!(!seat.app.thread_open());
        assert_eq!(seat.opened(), ["the room"]);
        // The first that comes may be without it.
        seat.say(samples::messages());
        assert_ne!(seat.selected(), Some(&waiting("1")));
        let mut all = samples::messages();
        all.push(ours("1", false));
        seat.say(all);
        assert_eq!(seat.selected(), Some(&waiting("1")));
        assert_eq!(seat.app.focus, Pane::Timeline);
        assert!(seat.app.timeline.reveal_selected);
    }
}

#[test]
fn a_click_leads_to_what_was_not_sent_in_a_thread() {
    for from in [None, Some(OTHER_THREAD)] {
        let mut seat = Seat::of_size(80, 24);
        if let Some(root) = from {
            seat.app.enter_thread_from_jump(root.to_owned());
        }
        seat.is_held_up(Some(not_sent(Some(THREAD), waiting("1"))));
        seat.opened();
        seat.clicks_on_what_was_not_sent();
        assert_eq!(seat.app.threads.open_root(), Some(THREAD));
        assert_eq!(seat.opened(), [THREAD]);
        seat.say(vec![ours("1", false)]);
        assert_eq!(seat.selected(), Some(&waiting("1")));
        // Back in the room everything is as it was.
        seat.app.close_thread();
        assert!(!seat.app.thread_open());
    }
}

/// The message that a change was for is known to the server, and may be older than what is loaded.
#[test]
fn a_click_leads_to_the_message_whose_change_was_not_sent() {
    let mut seat = Seat::of_size(80, 24);
    let old = || ItemRef::Event("$old:example.org".to_owned());
    seat.is_held_up(Some(not_sent(Some(THREAD), old())));
    seat.opened();
    seat.clicks_on_what_was_not_sent();
    let jump = format!("$old:example.org in Some({THREAD:?})");
    assert_eq!(seat.opened(), [jump]);
}

#[test]
fn whoever_goes_somewhere_else_meanwhile_stays_there() {
    let mut seat = Seat::of_size(80, 24);
    seat.app.enter_thread_from_jump(THREAD.to_owned());
    seat.is_held_up(Some(not_sent(None, waiting("1"))));
    seat.presses_the_key();
    seat.app.enter_thread_from_jump(OTHER_THREAD.to_owned());
    seat.app.return_to_live();
    seat.say(vec![ours("1", false)]);
    assert_ne!(seat.selected(), Some(&waiting("1")));
}

/// The user threw it away on another way, or it went after all.
#[test]
fn nothing_leads_to_a_message_that_is_not_held_up_any_more() {
    let other = || Some(not_sent(None, waiting("2")));
    let there = || Some(not_sent(None, waiting("1")));
    for (then, leads) in [
        (there(), true),
        // It may be there still.
        (Some(HeldUp::NotSent(None)), true),
        (Some(HeldUp::NoConnection), true),
        (None, false),
        (other(), false),
    ] {
        let mut seat = Seat::of_size(80, 24);
        seat.app.enter_thread_from_jump(THREAD.to_owned());
        seat.is_held_up(there());
        seat.presses_the_key();
        seat.app.on_matrix(MatrixEvent::QueueWaits {
            room_id: "!beside:example.org".to_owned(),
            held_up: None,
        });
        assert!(seat.app.sends_wait.leads_to.is_some());
        seat.is_held_up(then.clone());
        assert_eq!(seat.app.sends_wait.leads_to.is_some(), leads, "{then:?}");
        seat.say(vec![ours("1", false)]);
        let selected = seat.selected() == Some(&waiting("1"));
        assert_eq!(selected, leads, "{then:?}");
    }
}

#[test]
fn nothing_is_held_up_any_more_once_the_worker_has_crashed_or_the_session_has_ended() {
    let mut seat = Seat::waits((80, 24), 1);
    seat.is_held_up(Some(HeldUp::NoConnection));
    assert!(seat.says().is_some());
    seat.app.on_matrix(MatrixEvent::WorkerCrashing);
    seat.app.clear_in_flight_for_restart();
    seat.is_held_up(Some(HeldUp::NoConnection));
    assert_eq!(seat.says(), None);
}

/// Of another room there is nothing to say here.
#[test]
fn only_the_open_room_is_said() {
    let mut seat = Seat::waits((80, 24), 1);
    seat.app.on_matrix(MatrixEvent::QueueWaits {
        room_id: "!beside:example.org".to_owned(),
        held_up: Some(HeldUp::NoConnection),
    });
    assert_eq!(seat.says(), None);
    seat.presses_the_key();
    assert_eq!(seat.app.focus, Pane::Composer);
    let toast = seat.app.toast.as_ref().expect("why nothing happens");
    assert!(toast.0.contains("not sent"));
}
