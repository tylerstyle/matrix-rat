//! A finger on a button, and a window that comes while a finger is down.

use super::messages::words;
use super::*;
use crate::app::calls::CALL_CHANGED;
use crate::matrix::RingingCall;
use crate::time::given::GivenClock;
use crate::verify::GUARD;

const OPEN_CALL: HitId = HitId::Do(Action::OpenCall);
const DECLINE: HitId = HitId::Do(Action::DeclineCall);

impl Seat {
    /// People are in a call in the open chat.
    fn with_call() -> Self {
        let mut seat = Self::in_chat(words(&["1", "2"]));
        let alpha = RoomSummary {
            call_participants: 2,
            ..read("Alpha")
        };
        let rooms = vec![alpha, read("Beta")];
        seat.app.on_matrix(MatrixEvent::Rooms(rooms));
        seat.draw();
        seat
    }

    /// Somebody calls from the other room.
    fn ring(&mut self) {
        self.ring_from("Beta", "$ring");
    }

    fn ring_from(&mut self, room: &str, event_id: &str) {
        self.app.ringing_call = Some(RingingCall {
            room_id: format!("!{room}"),
            room_name: room.into(),
            caller: "Bob".into(),
            event_id: event_id.into(),
        });
        self.draw();
    }

    fn there(&self, finger: &Finger) -> Option<HitId> {
        self.app.hits.at(finger.at.0, finger.at.1)
    }

    fn is_meant(&self, finger: &Finger) -> bool {
        self.app.is_tap_meant(finger.at, finger.touched.as_ref())
    }

    /// What was asked of the worker about calls.
    fn about_calls(&mut self) -> Vec<String> {
        let mut asked = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            match command {
                MatrixCmd::OpenCallLink { room_id } => asked.push(format!("open {room_id}")),
                MatrixCmd::DeclineCall { room_id, .. } => asked.push(format!("decline {room_id}")),
                _ => {}
            }
        }
        asked
    }
}

/// Somebody calls while a finger is on the button of another call, and the one to decline has its
/// place. And the other way round, as that one has stopped ringing.
#[test]
fn a_finger_on_a_button_presses_none_that_has_taken_its_place() {
    let clock = GivenClock::start();
    let mut seat = Seat::with_call();
    let finger = seat.down(OPEN_CALL);
    assert!(seat.is_meant(&finger));
    seat.ring();
    assert_eq!(seat.there(&finger), Some(DECLINE));
    assert!(!seat.is_meant(&finger));
    seat.about_calls();
    seat.tap(&finger);
    assert_eq!(seat.about_calls(), Vec::<String>::new());
    assert!(seat.app.ringing_call.is_some());
    assert_eq!(seat.toast(), Some(CALL_CHANGED));

    let finger = seat.down_at(finger.at);
    seat.app.ringing_call = None;
    seat.draw();
    assert_eq!(seat.there(&finger), Some(OPEN_CALL));
    seat.tap(&finger);
    assert_eq!(seat.about_calls(), Vec::<String>::new());

    // (What is still there does what it says, and a mouse is for what it points at.)
    clock.pass(GUARD);
    let finger = seat.down(OPEN_CALL);
    seat.tap(&finger);
    assert_eq!(seat.about_calls(), ["open !Alpha"]);
    seat.ring();
    let finger = Finger {
        touched: None,
        ..finger
    };
    assert!(!seat.is_meant(&finger), "the other one was there just now");
    clock.pass(GUARD);
    assert!(seat.is_meant(&finger));
    seat.tap(&finger);
    assert_eq!(seat.about_calls(), ["decline !Beta"]);
}

/// The buttons of a call look like those of the one that rings next. They are for the call of that room,
/// also if it rings anew, and for no other one.
#[test]
fn a_finger_on_a_button_of_a_call_means_the_call_of_that_room() {
    for (button, asked) in [(OPEN_CALL, "open !Gamma"), (DECLINE, "decline !Gamma")] {
        let clock = GivenClock::start();
        let mut seat = Seat::with_call();
        seat.ring();
        clock.pass(GUARD);
        let finger = seat.down(button);
        seat.ring_from("Gamma", "$ring");
        assert_eq!(seat.there(&finger), Some(button));
        assert!(!seat.is_meant(&finger));
        seat.about_calls();
        seat.tap(&finger);
        assert_eq!(seat.about_calls(), Vec::<String>::new());
        assert_eq!(seat.toast(), Some(CALL_CHANGED));

        seat.draw();
        clock.pass(GUARD);
        let finger = seat.down(button);
        seat.ring_from("Gamma", "$again");
        assert!(seat.is_meant(&finger));
        seat.tap(&finger);
        assert_eq!(seat.about_calls(), [asked]);
    }
}

/// A menu covers nothing beside it, so the messages are still there to be seen: a tap on one closes
/// it. That is so for a finger that has come down since it is there, and not for one that was down
/// before.
#[test]
fn a_finger_closes_no_menu_that_has_come_since_it_is_down() {
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::in_chat(words(&["1", "2", "3", "4", "5", "6", "7", "8", "9"]));
        let early = seat.down(HitId::Message(seat.position("1")));
        let chat = seat.down(HitId::Pane(Pane::Timeline));
        let mut of_menu = seat.down(HitId::Message(seat.position("9")));
        of_menu.touched = None;
        seat.click(&of_menu, MouseButton::Right);
        seat.draw();
        assert_eq!(seat.menu_of(), Some("9"));
        for finger in [&early, &chat] {
            let there = seat.there(finger);
            let is_free = matches!(there, Some(HitId::Message(0) | HitId::Pane(Pane::Timeline)));
            assert!(is_free, "the menu is not in the way: {there:?}");
            assert!(!seat.is_meant(finger));
            seat.click(finger, button);
            assert_eq!(seat.menu_of(), Some("9"), "{button:?}");
        }
        let late = seat.down_at(early.at);
        assert!(seat.is_meant(&late));
        seat.click(&late, button);
        // (A tap closes it and does nothing else. A long press has a menu of its own.)
        let is_tap = button == MouseButton::Left;
        assert_eq!(seat.menu_of(), (!is_tap).then_some("1"), "{button:?}");
        assert_eq!(seat.selected(), Some(if is_tap { "9" } else { "1" }));
    }
}
