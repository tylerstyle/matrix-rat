use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::samples::room;
use super::super::*;
use super::{Touch, Touched};
use crate::action::Action;
use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
use crate::menu::Target;
use crate::rowguard::JUST_CHANGED;
use crate::ui;
use crate::ui::hit::HitId;

mod buttons;
mod messages;

/// A finger on the screen: where it came down, and on what.
struct Finger {
    at: (u16, u16),
    touched: Option<Touch>,
}

impl Finger {
    fn on(&self) -> Option<&Touched> {
        self.touched.as_ref().map(|touch| &touch.on)
    }
}

/// A finger that came down there, with no window open.
fn touch(on: Touched) -> Option<Touch> {
    Some(Touch { on, window: None })
}

struct Seat {
    app: App,
    terminal: Terminal<TestBackend>,
    commands: UnboundedReceiver<MatrixCmd>,
}

fn listed(name: &str) -> RoomSummary {
    room(&format!("!{name}"), name, RoomCategory::Room)
}

/// A room with nothing new in it.
fn read(name: &str) -> RoomSummary {
    RoomSummary {
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        ..listed(name)
    }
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
            commands,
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
        self.down_at(at)
    }

    fn down_at(&self, at: (u16, u16)) -> Finger {
        let touched = Some(self.app.touched_at(at.0, at.1));
        Finger { at, touched }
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
    assert_eq!(finger.on(), Some(&Touched::BarRoom("!Beta".into())));
    seat.rooms(&["Delta", "Beta", "Gamma", "Alpha"]);
    seat.draw();
    assert_eq!(seat.under(&finger), Some("Delta"));
    seat.tap(&finger);
    assert_eq!(seat.open(), Some("Beta"));
}

/// The room is read on another device while the finger is on it, and was the last one in the bar: the
/// bar is still there, and the finger still means that room.
#[test]
fn a_tap_on_the_last_room_of_the_bar_opens_it_also_when_it_has_just_been_read() {
    let mut seat = Seat::new(&["Alpha", "Beta"]);
    seat.app.rooms_bar = true;
    seat.app.open_room(seat.at("Alpha"));
    seat.draw();
    let finger = seat.down(HitId::BarRoom(seat.at("Beta")));
    let read = ["Alpha", "Beta"].map(read).into();
    seat.app.on_matrix(MatrixEvent::Rooms(read));
    seat.draw();
    assert_eq!(seat.app.active_rooms(), Vec::<usize>::new());
    assert_eq!(seat.app.hits.at(finger.at.0, finger.at.1), None);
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
    let finger = seat.down_at(at);
    assert!(matches!(finger.on(), Some(Touched::Else(_))));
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

/// Where the page could not ask what is there, the room at the place is opened, as by a mouse.
#[test]
fn a_tap_of_which_nothing_is_known_opens_what_is_there() {
    let mut seat = Seat::new(&ROOMS);
    let mut finger = seat.down_on_room("Beta");
    finger.touched = None;
    seat.rooms(&["Delta", "Alpha", "Beta", "Gamma"]);
    seat.draw();
    seat.tap(&finger);
    assert_eq!(seat.open(), Some("Alpha"));
}

/// Something else has come over the room, with a row of its own at that very place: nothing is
/// opened behind it, nothing is pressed in it, it is not closed, and nobody is told that a list has
/// changed.
#[test]
fn a_touch_on_a_room_does_nothing_to_what_has_come_over_it() {
    type Cover = fn(&mut Seat);
    let window: Cover = |seat| seat.app.perform(Action::OpenPalette);
    let menu: Cover = |seat| {
        let mut above = seat.down_on_room("Alpha");
        above.touched = None;
        seat.click(&above, MouseButton::Right);
    };
    // The rows of the window change, and are not drawn yet.
    let change = |seat: &mut Seat| {
        if let Some(Modal::Palette(palette)) = &mut seat.app.modal {
            palette.filtered.reverse();
        }
    };
    let rooms: Vec<String> = (0..12).map(|n| format!("Room {n}")).collect();
    let mut rooms: Vec<&str> = rooms.iter().map(String::as_str).collect();
    rooms.insert(0, "Alpha");
    for (what, cover) in [("window", window), ("menu", menu)] {
        for button in [MouseButton::Left, MouseButton::Right] {
            let mut seat = Seat::new(&rooms);
            let fingers = rooms.iter().map(|name| seat.down_on_room(name));
            let fingers: Vec<Finger> = fingers.collect();
            cover(&mut seat);
            seat.draw();
            let is_row = |finger: &&Finger| {
                let hit = seat.app.hits.at(finger.at.0, finger.at.1);
                matches!(hit, Some(HitId::Palette(_) | HitId::Menu(_)))
            };
            let finger = fingers.iter().find(is_row).expect("a row of it");
            let before = seat.terminal.backend().to_string();
            change(&mut seat);
            seat.click(finger, button);
            assert_eq!((seat.open(), seat.toast()), (None, None), "{what}");
            change(&mut seat);
            seat.draw();
            assert_eq!(seat.terminal.backend().to_string(), before, "{what}");

            // (A click that is no touch is told, at the same place.)
            if what == "window" && button == MouseButton::Left {
                change(&mut seat);
                let (at, touched) = (finger.at, None);
                seat.tap(&Finger { at, touched });
                assert_eq!(seat.toast(), Some(JUST_CHANGED));
            }
        }
    }
}

/// On a phone a chat takes the place of the room list, and the rooms bar goes with the chat: what
/// is there then has nothing to do with the room that the finger was put on.
#[test]
fn a_touch_on_a_room_does_nothing_once_its_list_has_gone() {
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::new(&ROOMS);
        let finger = seat.down_on_room("Beta");
        seat.app.open_room(seat.at("Alpha"));
        seat.draw();
        seat.click(&finger, button);
        assert_eq!((seat.open(), seat.toast()), (Some("Alpha"), None));
        assert!(seat.app.modal.is_none());

        let mut seat = Seat::new(&ROOMS);
        seat.app.rooms_bar = true;
        seat.app.open_room(seat.at("Alpha"));
        seat.draw();
        let finger = seat.down(HitId::BarRoom(seat.at("Beta")));
        seat.app.close_chat();
        seat.draw();
        seat.click(&finger, button);
        assert_eq!((seat.open(), seat.toast()), (None, None));
        assert!(seat.app.modal.is_none());
    }
}

/// The message box may come under a finger, and the key bar: Send would send what is written there,
/// and so would Enter.
#[test]
fn send_and_the_bars_keys_are_known_and_only_a_finger_put_on_them_presses_them() {
    let mut seat = Seat::new(&ROOMS);
    seat.app.set_platform(crate::platform::Platform::Browser);
    seat.app.set_key_bar(true);
    seat.app.open_room(seat.at("Alpha"));
    seat.app.composer.set_text("not finished yet");
    seat.draw();
    let enter = HitId::KeyBar(crate::keybar::BarKey::Enter);
    let send = seat.down(HitId::ComposerSend);
    let key = seat.down(enter);
    assert_eq!(send.on(), Some(&Touched::Send));
    assert_eq!(key.on(), Some(&Touched::Key));
    for at in [send.at, key.at] {
        for on in [Touched::Else(None), Touched::Room("!Beta".into())] {
            let touched = touch(on);
            seat.tap(&Finger { at, touched });
            assert_eq!(seat.app.composer.text(), "not finished yet", "{at:?}");
            assert_eq!(seat.open(), Some("Alpha"));
        }
    }
    // (So it would be.)
    seat.tap(&Finger {
        at: send.at,
        touched: None,
    });
    assert_eq!(seat.app.composer.text(), "");
}

/// Nor does a finger that was put on them do anything to what is there once they have gone.
#[test]
fn a_finger_put_on_send_or_on_a_key_does_nothing_else() {
    for on in [Touched::Key, Touched::Send] {
        let mut seat = Seat::new(&ROOMS);
        let mut finger = seat.down(HitId::RoomFilter);
        finger.touched = touch(on);
        seat.tap(&finger);
        assert!(!seat.app.sidebar.filter_active, "{:?}", finger.touched);
    }
}

/// Which room it is stays out of the logs, and what was seen there.
#[test]
fn what_a_finger_touched_is_not_printed() {
    let touched = [
        Touched::Room("!secret:example.org".into()),
        Touched::BarRoom("!secret:example.org".into()),
        Touched::Chat { is_seen: true },
        Touched::Key,
        Touched::Send,
        Seat::new(&ROOMS).app.touched_at(0, 0).on,
    ];
    assert_eq!(
        format!("{touched:?}"),
        "[Room, BarRoom, Chat, Key, Send, Else]"
    );
    let [secret, ..] = touched;
    let touch = format!("{:?}", touch(secret));
    assert_eq!(touch, "Some(Touch { on: Room, window: None })");
}
