use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::samples::room;
use super::super::*;
use super::Touched;
use crate::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
use crate::menu::Target;
use crate::ui;

/// A finger on the screen: where it came down, and on what.
struct Finger {
    at: (u16, u16),
    touched: Touched,
}

struct Seat {
    app: App,
    terminal: Terminal<TestBackend>,
    _commands: UnboundedReceiver<MatrixCmd>,
}

fn listed(name: &str) -> RoomSummary {
    room(&format!("!{name}"), name, RoomCategory::Room)
}

impl Seat {
    /// The room list as a phone shows it, over the whole screen, with these rooms.
    fn new(rooms: &[&str]) -> Self {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.rooms.clear();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        let mut seat = Self {
            app,
            terminal: Terminal::new(TestBackend::new(41, 40)).unwrap(),
            _commands: commands,
        };
        seat.rooms(rooms);
        seat.app.close_chat();
        seat.draw();
        seat
    }

    /// A new list comes. It is not drawn yet.
    fn rooms(&mut self, names: &[&str]) {
        let rooms = names.iter().map(|name| listed(name)).collect();
        self.app.on_matrix(MatrixEvent::Rooms(rooms));
    }

    fn draw(&mut self) {
        self.terminal
            .draw(|frame| ui::draw(frame, &mut self.app))
            .unwrap();
    }

    fn at(&self, name: &str) -> usize {
        let is_it = |room: &crate::model::Room| room.name == name;
        self.app.rooms.iter().position(is_it).unwrap()
    }

    /// A finger comes down where the last frame shows this.
    fn down(&self, on: HitId) -> Finger {
        let place = self.app.hits.rect_of(on).expect("it is drawn");
        let at = (place.x + place.width / 2, place.y);
        assert_eq!(self.app.hits.at(at.0, at.1), Some(on));
        Finger {
            at,
            touched: self.app.touched_at(at.0, at.1),
        }
    }

    fn down_on_room(&self, name: &str) -> Finger {
        self.down(HitId::Room(self.at(name)))
    }

    /// What the page makes of the touch.
    fn click(&mut self, finger: &Finger, button: MouseButton) {
        let mouse = |kind| MouseEvent {
            kind,
            column: finger.at.0,
            row: finger.at.1,
            modifiers: KeyModifiers::NONE,
        };
        let down = mouse(MouseEventKind::Down(button));
        self.app.on_touch(down, finger.touched.clone());
        assert!(self.app.touched.is_none());
        self.app
            .on_event(InputEvent::Mouse(mouse(MouseEventKind::Up(button))));
    }

    fn tap(&mut self, finger: &Finger) {
        self.click(finger, MouseButton::Left);
    }

    /// The room that lies under the finger in the last frame.
    fn under(&self, finger: &Finger) -> Option<&str> {
        let hit = self.app.hits.at(finger.at.0, finger.at.1);
        if let Some(HitId::Room(at) | HitId::BarRoom(at)) = hit {
            Some(self.app.rooms[at].name.as_str())
        } else {
            None
        }
    }

    fn open(&self) -> Option<&str> {
        self.app.open_room_id().map(|id| id.trim_start_matches('!'))
    }

    fn toast(&self) -> Option<&str> {
        self.app.toast.as_ref().map(|(text, _)| text.as_str())
    }
}

const ROOMS: [&str; 4] = ["Alpha", "Beta", "Gamma", "Delta"];

/// The list is drawn anew under the finger, once and several times, with another room there: the
/// tap opens the one it was put on.
#[test]
fn a_tap_opens_the_room_that_the_finger_came_down_on() {
    let news: [(&str, &[&[&str]]); 3] = [
        ("one that rose", &[&["Delta", "Alpha", "Beta", "Gamma"]]),
        (
            "several, one after the other",
            &[
                &["Gamma", "Alpha", "Beta", "Delta"],
                &["Delta", "Gamma", "Alpha", "Beta"],
                &["Alpha", "Delta", "Gamma", "Beta"],
            ],
        ),
        ("it rose itself", &[&["Beta", "Alpha", "Gamma", "Delta"]]),
    ];
    for previews in [false, true] {
        for (what, lists) in news {
            let mut seat = Seat::new(&ROOMS);
            seat.app.room_previews = previews;
            seat.draw();
            let finger = seat.down_on_room("Beta");
            for list in lists {
                seat.rooms(list);
                seat.draw();
            }
            assert_ne!(seat.under(&finger), Some("Beta"), "{what}: it has moved");
            seat.tap(&finger);
            assert_eq!(seat.open(), Some("Beta"), "{what}, previews: {previews}");
            assert_eq!(seat.toast(), None, "{what}");
        }
    }
}

/// Where nothing moved, or only since the last frame, a tap is what it always was.
#[test]
fn a_tap_on_a_list_that_stays_opens_what_is_seen_there() {
    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down_on_room("Gamma");
    seat.tap(&finger);
    assert_eq!(seat.open(), Some("Gamma"));

    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down_on_room("Gamma");
    seat.rooms(&["Delta", "Gamma", "Beta", "Alpha"]);
    seat.tap(&finger);
    assert_eq!(seat.open(), Some("Gamma"));
}

/// Another room at its place is no reason to open that one.
#[test]
fn a_tap_on_a_room_that_is_gone_opens_none() {
    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down_on_room("Beta");
    seat.rooms(&["Alpha", "Gamma", "Delta"]);
    seat.draw();
    assert_eq!(seat.under(&finger), Some("Gamma"));
    seat.tap(&finger);
    assert_eq!((seat.open(), seat.toast()), (None, None));
}

/// The menu of a long press comes half a second after the finger, for the room that was there then.
#[test]
fn a_long_press_opens_the_menu_of_the_room_that_the_finger_came_down_on() {
    let menu_of = |seat: &Seat| {
        if let Some(Modal::Menu(menu)) = &seat.app.modal
            && let Target::Room { id, .. } = &menu.target
        {
            Some(id.clone())
        } else {
            None
        }
    };
    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down_on_room("Beta");
    seat.rooms(&["Delta", "Alpha", "Beta", "Gamma"]);
    seat.draw();
    assert_eq!(seat.under(&finger), Some("Alpha"));
    seat.click(&finger, MouseButton::Right);
    assert_eq!(menu_of(&seat).as_deref(), Some("!Beta"));

    // None for one that is gone.
    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down_on_room("Beta");
    seat.rooms(&["Alpha", "Gamma", "Delta"]);
    seat.draw();
    seat.click(&finger, MouseButton::Right);
    assert!(seat.app.modal.is_none());
}

/// The bar has the newest room in front: every message elsewhere moves the others along.
#[test]
fn a_tap_in_the_rooms_bar_opens_the_room_that_the_finger_came_down_on() {
    let mut seat = Seat::new(&ROOMS);
    seat.app.rooms_bar = true;
    seat.app.open_room(seat.at("Alpha"));
    seat.draw();
    let finger = seat.down(HitId::BarRoom(seat.at("Beta")));
    assert_eq!(finger.touched, Touched::BarRoom("!Beta".into()));
    seat.rooms(&["Delta", "Beta", "Gamma", "Alpha"]);
    seat.draw();
    assert_eq!(seat.under(&finger), Some("Delta"));
    seat.tap(&finger);
    assert_eq!(seat.open(), Some("Beta"));
}

/// A finger that came down beside the rooms opens none that has come under it.
#[test]
fn a_tap_beside_the_rooms_opens_none_that_has_come_there() {
    let mut seat = Seat::new(&["Alpha", "Beta"]);
    seat.app.room_previews = false;
    seat.draw();
    let below = seat.down_on_room("Beta").at;
    let at = (below.0, below.1 + 1);
    let finger = Finger {
        at,
        touched: seat.app.touched_at(at.0, at.1),
    };
    assert_eq!(finger.touched, Touched::NoRoom);
    seat.rooms(&["Gamma", "Alpha", "Beta"]);
    seat.draw();
    assert_eq!(seat.under(&finger), Some("Beta"));
    seat.tap(&finger);
    assert_eq!((seat.open(), seat.toast()), (None, None));
    // And the next one does.
    let finger = seat.down_on_room("Beta");
    seat.tap(&finger);
    assert_eq!(seat.open(), Some("Beta"));
}

/// Everything else under a finger is what it is as the finger leaves.
#[test]
fn a_tap_beside_the_rooms_does_what_it_did() {
    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down(HitId::RoomFilter);
    seat.tap(&finger);
    assert!(seat.app.sidebar.filter_active);
}

/// A window that came up under the finger covers the room: nothing is opened behind it, and
/// nothing is pressed in it either.
#[test]
fn a_tap_on_a_room_does_nothing_to_a_window_that_has_come_over_it() {
    let mut seat = Seat::new(&ROOMS);
    let finger = seat.down_on_room("Beta");
    seat.app.perform(Action::OpenSettings);
    seat.draw();
    seat.tap(&finger);
    assert!(matches!(seat.app.modal, Some(Modal::Settings(_))));
    assert_eq!(seat.open(), None);
}

/// Which room it is stays out of the logs.
#[test]
fn what_a_finger_touched_is_not_printed() {
    let touched = [
        Touched::Room("!secret:example.org".into()),
        Touched::BarRoom("!secret:example.org".into()),
        Touched::NoRoom,
    ];
    assert_eq!(format!("{touched:?}"), "[Room, BarRoom, NoRoom]");
}
