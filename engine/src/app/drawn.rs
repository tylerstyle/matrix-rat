//! What was drawn stays what is clicked on.
//!
//! Every clickable place of a frame is known by the position its message or room had in its list
//! ([`crate::ui::hit`]). News can change such a list before the next frame: the line "new" is put
//! above a message, older messages come in at the top, a room moves up in the room list. Until that
//! frame the user still sees, and clicks on, what the last one showed. So whenever one of the two
//! lists is replaced, the places of the last frame are moved along with it: each one keeps standing
//! for the message or the room that is seen there. A place whose message or room is gone is taken
//! out, and the click falls on the pane behind it.

use std::collections::HashMap;

use super::*;
use crate::model::ItemRef;

/// Where the messages of a list are, by what tells them apart.
struct Places<'a> {
    by_id: HashMap<&'a str, usize>,
    by_item: HashMap<&'a ItemRef, usize>,
}

impl<'a> Places<'a> {
    /// `by_id`: whether the ids of the messages may be compared with those of the list before.
    fn of(messages: &'a [Message], by_id: bool) -> Self {
        let mut places = Self {
            by_id: HashMap::new(),
            by_item: HashMap::new(),
        };
        for (at, message) in messages.iter().enumerate() {
            if by_id && !message.id.is_empty() {
                places.by_id.entry(&message.id).or_insert(at);
            }
            if let Some(item) = &message.item {
                places.by_item.entry(item).or_insert(at);
            }
        }
        places
    }

    fn find(&self, message: &Message) -> Option<usize> {
        let by_item = || self.by_item.get(message.item.as_ref()?);
        self.by_id
            .get(message.id.as_str())
            .or_else(by_item)
            .copied()
    }
}

impl App {
    /// Called when the messages of the open conversation were `before` until now, and
    /// [`App::messages`] has the new ones. `same_timeline` as in `App::apply_timeline`: the ids of
    /// the messages mean something only within one timeline.
    pub(super) fn places_follow_messages(&mut self, before: &[Message], same_timeline: bool) {
        if !same_timeline {
            self.ids_of += 1;
        }
        // Mostly the list only grew at its end, or all of them moved by as many places. The
        // whole list is looked through only where that does not hold, and once.
        let mut shift = 0;
        let mut places = None;
        let mut moved = Vec::new();
        for at in self.hits.messages() {
            let now = before.get(at).and_then(|was| {
                let by_id = same_timeline && !was.id.is_empty();
                if !by_id && was.item.is_none() {
                    return None;
                }
                let same = |message: &Message| {
                    (by_id && message.id == was.id)
                        || (was.item.is_some() && message.item == was.item)
                };
                at.checked_add_signed(shift)
                    .filter(|&guess| self.messages().get(guess).is_some_and(same))
                    .or_else(|| {
                        places
                            .get_or_insert_with(|| Places::of(self.messages(), same_timeline))
                            .find(was)
                    })
            });
            if let Some(now) = now {
                shift = now.cast_signed() - at.cast_signed();
            }
            if now != Some(at) {
                moved.push((at, now));
            }
        }
        self.hits.move_messages(&moved);
    }

    /// The message at `index` was taken out of the open conversation's list.
    pub(super) fn places_close_gap(&mut self, index: usize) {
        let moved: Vec<_> = self
            .hits
            .messages()
            .into_iter()
            .filter(|&at| at >= index)
            .map(|at| (at, (at > index).then(|| at - 1)))
            .collect();
        self.hits.move_messages(&moved);
    }

    /// Where the message is now that had this id of the timeline's own, and was this item. The id
    /// stays as the message is sent, and its item gets another name then. In another timeline
    /// (`ids_of`, [`App::ids_of`]) it is the other way round.
    pub(super) fn message_now(
        &self,
        ids_of: u64,
        id: &str,
        item: Option<&ItemRef>,
    ) -> Option<usize> {
        let has_id = |message: &Message| message.id == id;
        let same = ids_of == self.ids_of && !id.is_empty();
        let found = same.then(|| self.messages().iter().position(has_id));
        found.flatten().or_else(|| self.position_of(item?))
    }

    /// The conversation on the screen is not the open one any more: no place of the last frame
    /// stands for a message of the one that is.
    pub(super) fn places_leave_messages(&mut self) {
        self.ids_of += 1;
        let gone: Vec<_> = self
            .hits
            .messages()
            .into_iter()
            .map(|at| (at, None::<usize>))
            .collect();
        self.hits.move_messages(&gone);
    }

    /// The rooms of the last frame, each with its position in the room list. Asked before the
    /// list is replaced, for [`App::places_follow_rooms`].
    pub(super) fn drawn_rooms(&self) -> Vec<(usize, Option<String>)> {
        self.hits
            .rooms()
            .into_iter()
            .map(|at| (at, self.rooms.get(at).map(|room| room.id.clone())))
            .collect()
    }

    /// Called when the room list was replaced, with what [`App::drawn_rooms`] said before.
    pub(super) fn places_follow_rooms(&mut self, drawn: Vec<(usize, Option<String>)>) {
        let moved: Vec<_> = drawn
            .into_iter()
            .filter_map(|(at, id)| {
                let Some(id) = id else {
                    return Some((at, None));
                };
                if self.rooms.get(at).is_some_and(|room| room.id == id) {
                    return None;
                }
                Some((at, self.rooms.iter().position(|room| room.id == id)))
            })
            .collect();
        self.hits.move_rooms(&moved);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::super::global_search::PendingJump;
    use super::super::samples::room;
    use super::super::*;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{DetachedTimeline, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::model::{ItemRef, MsgKind};
    use crate::ui;

    struct Seat {
        app: App,
        terminal: Terminal<TestBackend>,
        _commands: UnboundedReceiver<MatrixCmd>,
    }

    fn said(id: &str, body: &str) -> Message {
        Message {
            id: id.into(),
            item: Some(ItemRef::Event(format!("$ev{id}"))),
            sender: "ann".into(),
            time: "12:00".into(),
            body: body.into(),
            ..Message::default()
        }
    }

    /// A room with nothing new in it: no line "new" is put among its messages.
    fn read(name: &str) -> RoomSummary {
        RoomSummary {
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            ..room(&format!("!{name}"), name, RoomCategory::Room)
        }
    }

    impl Seat {
        fn new(messages: Vec<Message>) -> Self {
            let mut app = App::demo();
            let (handle, commands) = MatrixHandle::for_test();
            app.rooms.clear();
            app.matrix = Some(handle);
            app.sync = Some(SyncStatus::Synced);
            let terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let mut seat = Self {
                app,
                terminal,
                _commands: commands,
            };
            seat.rooms(&["Alpha", "Beta", "Gamma"]);
            seat.messages(messages);
            seat.draw();
            seat
        }

        fn rooms(&mut self, names: &[&str]) {
            let rooms = names.iter().map(|name| read(name));
            self.app.on_matrix(MatrixEvent::Rooms(rooms.collect()));
        }

        fn messages(&mut self, messages: Vec<Message>) {
            self.app.on_matrix(MatrixEvent::Timeline {
                room_id: self.app.room_id().unwrap(),
                generation: self.app.generation,
                messages,
                reached_start: true,
                detached: None,
            });
        }

        fn draw(&mut self) {
            self.terminal
                .draw(|frame| ui::draw(frame, &mut self.app))
                .unwrap();
        }

        /// Clicks where `text` stands in the last frame.
        fn click(&mut self, text: &str) {
            let screen = self.terminal.backend().to_string();
            let (row, column) = screen
                .lines()
                .enumerate()
                .find_map(|(row, line)| Some((row, line.find(text)?, line)))
                .map(|(row, byte, line)| (row, crate::text::width(&line[..byte]) - 1))
                .unwrap_or_else(|| panic!("{text:?} is not on the screen:\n{screen}"));
            self.app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: u16::try_from(column).unwrap(),
                row: u16::try_from(row).unwrap(),
                modifiers: KeyModifiers::NONE,
            }));
        }

        fn selected(&self) -> Option<&str> {
            let at = self.app.timeline.selected?;
            Some(self.app.messages()[at].body.as_str())
        }
    }

    /// What came between the last frame and a click on "second" does not lead the click to
    /// another message.
    #[test]
    fn a_click_selects_the_message_that_is_seen_there() {
        let (first, second, third) = (
            || said("1", "first"),
            || said("2", "second"),
            || said("3", "third"),
        );
        let news = [
            ("nothing", vec![first(), second(), third()]),
            (
                "one between",
                vec![first(), said("4", "late"), second(), third()],
            ),
            (
                "older ones",
                vec![
                    said("8", "older"),
                    said("9", "old"),
                    first(),
                    second(),
                    third(),
                ],
            ),
            ("one less above", vec![second(), third()]),
            ("another order", vec![third(), first(), second()]),
            (
                "one more below",
                vec![first(), second(), third(), said("4", "fourth")],
            ),
        ];
        for (what, messages) in news {
            let mut seat = Seat::new(vec![first(), second(), third()]);
            seat.messages(messages);
            seat.click("second");
            assert_eq!(seat.selected(), Some("second"), "{what}");
            // And all the same once it is drawn.
            seat.draw();
            seat.click("second");
            assert_eq!(seat.selected(), Some("second"), "{what}, drawn");
        }
    }

    /// As it can go right after a login: the room was opened before the session had caught up,
    /// the line "new" is put into it once it has, and the click comes before the next frame.
    #[test]
    fn a_click_is_right_as_the_line_comes_into_a_room_that_was_opened_early() {
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.app.unread.session_begins();
        let beta = room("!Beta", "Beta", RoomCategory::Room);
        assert_eq!((beta.notifications, beta.unread), (2, true));
        seat.app
            .on_matrix(MatrixEvent::Rooms(vec![read("Alpha"), beta]));
        seat.app.open_room(1);
        seat.messages(vec![
            said("1", "first"),
            said("2", "second"),
            said("3", "third"),
        ]);
        seat.draw();
        let line = |app: &App| {
            let is_line = |message: &Message| message.kind == MsgKind::ReadMarker;
            app.messages().iter().position(is_line)
        };
        assert_eq!(line(&seat.app), None);
        seat.app.unread.settle_immediately();
        seat.app.settle_unread_line();
        assert_eq!(line(&seat.app), Some(1));
        seat.click("third");
        assert_eq!(seat.selected(), Some("third"));
    }

    /// Each timeline gives its messages ids of its own: in another one, the id of the message
    /// that is seen may be a neighbour's. There the event tells them apart, for the room's
    /// messages read anew and for a jump to a message.
    #[test]
    fn a_click_is_right_also_where_the_ids_of_the_messages_are_new() {
        let renamed = |id: &str, message: Message| Message {
            id: id.into(),
            ..message
        };
        for jump in [false, true] {
            let mut seat = Seat::new(vec![
                said("1", "first"),
                said("2", "second"),
                said("3", "third"),
            ]);
            let generation = seat.app.allocate_gen();
            if jump {
                seat.app.pending_jump = Some(PendingJump {
                    generation,
                    room_id: "!Alpha".into(),
                    event_id: "$ev3".into(),
                    thread_root: None,
                });
            } else {
                seat.app.generation = generation;
            }
            seat.app.on_matrix(MatrixEvent::Timeline {
                room_id: "!Alpha".into(),
                generation,
                messages: vec![
                    renamed("1", said("8", "older")),
                    renamed("2", said("9", "old")),
                    renamed("3", said("1", "first")),
                    renamed("4", said("2", "second")),
                    renamed("5", said("3", "third")),
                ],
                reached_start: true,
                detached: jump.then(|| DetachedTimeline {
                    target_event: "$ev3".into(),
                    thread_root: None,
                    reached_end: false,
                }),
            });
            assert!(seat.app.pending_jump.is_none());
            seat.click("second");
            assert_eq!(seat.selected(), Some("second"), "a jump: {jump}");
        }
    }

    /// Several changes before one frame: each is followed from where the one before it led.
    #[test]
    fn a_click_follows_through_several_changes() {
        let mut seat = Seat::new(vec![said("1", "first"), said("2", "second")]);
        seat.messages(vec![
            said("9", "old"),
            said("1", "first"),
            said("2", "second"),
        ]);
        seat.messages(vec![
            said("8", "older"),
            said("9", "old"),
            said("1", "first"),
            said("2", "second"),
        ]);
        seat.click("first");
        assert_eq!(seat.selected(), Some("first"));
        seat.click("second");
        assert_eq!(seat.selected(), Some("second"));
    }

    /// A click on a message that is gone goes to no other one's place: the timeline has the
    /// focus, which selects its newest message, as a click beside the messages does.
    #[test]
    fn a_click_on_a_message_that_is_gone_is_one_beside_the_messages() {
        let mut seat = Seat::new(vec![
            said("1", "first"),
            said("2", "second"),
            said("3", "third"),
            said("4", "fourth"),
        ]);
        seat.messages(vec![
            said("1", "first"),
            said("3", "third"),
            said("4", "fourth"),
        ]);
        seat.click("second");
        assert_eq!(seat.selected(), Some("fourth"));
        assert_eq!(seat.app.focus, Pane::Timeline);
    }

    /// A room that moved in the list since the last frame is opened where it is seen.
    #[test]
    fn a_click_opens_the_room_that_is_seen_there() {
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.rooms(&["Gamma", "Alpha", "Beta"]);
        seat.click("Beta");
        assert_eq!(seat.app.room_id().as_deref(), Some("!Beta"));

        // Gone from the list: the click is one beside the rooms.
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.rooms(&["Alpha", "Gamma"]);
        seat.click("Beta");
        assert_eq!(seat.app.room_id().as_deref(), Some("!Alpha"));
    }

    /// The open room is gone and another one is open before the next frame: a click on a message
    /// of the first selects none of the second.
    #[test]
    fn a_click_on_a_message_of_a_room_that_is_gone_selects_none_by_its_place() {
        let mut seat = Seat::new(vec![said("1", "first"), said("2", "second")]);
        let others = vec![said("5", "one"), said("6", "two"), said("7", "three")];
        for room in &mut seat.app.rooms {
            if room.id == "!Beta" {
                room.messages = others.clone();
            }
        }
        seat.rooms(&["Beta", "Gamma"]);
        assert_eq!(seat.app.room_id().as_deref(), Some("!Beta"));
        seat.click("first");
        assert_ne!(seat.selected(), Some("one"));
        assert!(seat.app.hits.messages().is_empty());
    }
    /// Another conversation in the same place: a click on what the last frame showed selects
    /// nothing in it by the position. (The timeline gets the focus and selects by itself.)
    fn goes_to_no_message(seat: &mut Seat, what: &str) {
        assert!(seat.app.hits.messages().is_empty(), "{what}");
    }

    #[test]
    fn a_thread_and_the_room_behind_it_take_no_places_from_each_other() {
        let mut seat = Seat::new(vec![said("1", "first"), said("2", "second")]);
        seat.app.open_thread(1);
        assert!(seat.app.thread_open());
        goes_to_no_message(&mut seat, "the thread is open");
        seat.draw();
        assert!(!seat.app.hits.messages().is_empty());
        seat.app.close_thread();
        goes_to_no_message(&mut seat, "back in the room");

        seat.draw();
        seat.app.enter_thread_from_jump("$ev2".into());
        goes_to_no_message(&mut seat, "a jump into the thread");
    }

    #[test]
    fn a_closed_chat_and_another_room_leave_no_places() {
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.app.close_chat();
        goes_to_no_message(&mut seat, "the chat is closed");
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.app.open_room(1);
        goes_to_no_message(&mut seat, "another room");
    }

    /// The app's first pick gives way to the room that the server's first answer has on top.
    #[test]
    fn the_first_room_that_gives_way_leaves_no_places() {
        let mut seat = Seat::new(vec![said("1", "first"), said("2", "second")]);
        assert_eq!(seat.app.room_id().as_deref(), Some("!Alpha"));
        assert!(!seat.app.hits.messages().is_empty());
        // Another was picked, and may still change.
        seat.app.active = 2;
        seat.app.caught_up = true;
        seat.app.unread.settle_later();
        seat.app.auto_opened = true;
        seat.app.first_room = first_room::FirstRoom::Open(Instant::now());
        seat.app.follow_first_room();
        assert_eq!(seat.app.room_id().as_deref(), Some("!Alpha"));
        goes_to_no_message(&mut seat, "the topmost room");
    }

    #[test]
    fn a_message_deleted_in_the_demo_closes_the_gap() {
        let mut seat = Seat::new(vec![
            said("1", "first"),
            said("2", "second"),
            said("3", "third"),
        ]);
        seat.app.remove_demo_message(0);
        seat.click("third");
        assert_eq!(seat.selected(), Some("third"));
        assert_eq!(seat.app.hits.messages(), [0, 1]);
    }

    /// Nothing of the last frame outlives the session it was drawn for.
    #[test]
    fn a_session_that_ended_leaves_no_places() {
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.app.reset_session();
        assert!(seat.app.hits.messages().is_empty() && seat.app.hits.rooms().is_empty());
    }

    /// A place without a room (there is none in a frame) goes, and is not left for a later one.
    #[test]
    fn a_place_behind_the_end_of_the_room_list_goes() {
        let mut seat = Seat::new(vec![said("1", "first")]);
        seat.app.places_follow_rooms(vec![(0, None)]);
        assert_eq!(seat.app.hits.rooms(), [1, 2]);
    }
}
