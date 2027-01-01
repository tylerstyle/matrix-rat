use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::model::{ItemRef, Message, ReadBy, Reader, Room, RoomKind, ThreadSummary};
use crate::time::Zone;
use crate::time::given::{GivenClock, GivenZone};

/// 2026-12-16, 22:50 UTC.
const LATE: u64 = 1_797_461_400_000;
const MINUTE: u64 = 60_000;

/// An app with a worker and two rooms, the first one open and showing `messages`.
fn app_with(messages: Vec<Message>) -> App {
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms = vec![
        Room::new("!a", "Alpha", RoomKind::Room),
        Room::new("!b", "Beta", RoomKind::Room),
    ];
    app.active = 0;
    arrive(&mut app, messages);
    app
}

/// The worker's news of the open room come in.
fn arrive(app: &mut App, messages: Vec<Message>) {
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".to_owned(),
        generation: app.generation,
        messages,
        reached_start: true,
        detached: None,
    });
}

/// A message of `sent_at` as the worker makes it now, with somebody who read it a minute later.
fn message(id: &str, sent_at: u64) -> Message {
    let now = Zone::Local.now();
    let mut message = Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "ann".to_owned(),
        body: "hello".to_owned(),
        sent_at: Some(sent_at),
        seen_on: Some((now.date(), Zone::Local.offsets(&now))),
        read_by: ReadBy {
            readers: vec![Reader {
                name: "bob".to_owned(),
                at: Some(sent_at + MINUTE),
                ..Reader::default()
            }],
            total: 1,
        },
        ..Message::default()
    };
    message.tell_times(&now);
    message
}

fn times(messages: &[Message]) -> Vec<(&str, i8)> {
    messages
        .iter()
        .map(|message| (message.time.as_str(), message.date.expect("a date").day()))
        .collect()
}

fn screen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

/// Nothing comes from the worker. Two messages on either side of midnight are of one day
/// further east: their times change, and the line between them goes.
#[test]
fn the_times_and_day_lines_of_a_quiet_room_follow_the_time_zone() {
    let zone = GivenZone::hours_east(1);
    let mut app = app_with(vec![
        message("one", LATE),
        message("two", LATE + 20 * MINUTE),
    ]);
    app.rooms[1].messages = vec![message("three", LATE)];
    app.on_tick();
    let before = screen(&mut app);
    assert!(before.contains("ann  23:50"), "{before}");
    assert!(before.contains("ann  00:10"), "{before}");
    assert!(before.contains("Wed 16 Dec 2026"), "{before}");
    assert!(before.contains("Thu 17 Dec 2026"), "{before}");

    zone.goes(9);
    app.take_dirty();
    app.on_tick();
    assert!(app.take_dirty(), "another zone is drawn");
    assert_eq!(times(app.messages()), [("07:50", 17), ("08:10", 17)]);
    assert_eq!(times(&app.rooms[1].messages), [("07:50", 17)]);
    let read = &app.messages()[0].read_by.readers[0];
    assert!(read.time.ends_with(" 07:51"), "{}", read.time);
    let after = screen(&mut app);
    assert!(after.contains("ann  07:50"), "{after}");
    assert!(!after.contains("16 Dec"), "{after}");
    assert!(after.contains("Thu 17 Dec 2026"), "{after}");
    app.on_tick();
    assert!(!app.take_dirty(), "only once");
}

#[test]
fn the_room_under_an_open_thread_follows_the_time_zone_too() {
    let zone = GivenZone::hours_east(1);
    let begins = Message {
        thread: Some(ThreadSummary::default()),
        ..message("one", LATE)
    };
    let mut app = app_with(vec![begins]);
    app.open_thread(0);
    zone.goes(9);
    app.on_tick();
    assert_eq!(times(app.messages()), [("07:50", 17)], "the thread");
    let open = app.open_index().unwrap();
    assert_eq!(times(app.room_messages_of(open)), [("07:50", 17)]);
}

/// The worker says nothing at midnight where nothing happens.
#[test]
fn what_was_read_yesterday_says_so_from_midnight_on_also_in_a_quiet_room() {
    let _zone = GivenZone::hours_east(0);
    let clock = GivenClock::start();
    let noon = u64::try_from(Zone::Local.now().timestamp().as_millisecond()).unwrap();
    let begins = Message {
        thread: Some(ThreadSummary::default()),
        ..message("one", noon - 5 * MINUTE)
    };
    let mut app = app_with(vec![begins]);
    app.rooms[1].messages = vec![message("two", noon - 3 * MINUTE)];
    app.open_thread(0);
    app.on_tick();
    let read = |messages: &[Message]| messages[0].read_by.readers[0].time.clone();
    let open = app.open_index().unwrap();
    assert_eq!(read(app.room_messages_of(open)), "11:56");

    clock.pass(Duration::from_secs(13 * 60 * 60));
    app.take_dirty();
    app.on_tick();
    assert!(app.take_dirty(), "a new day is drawn");
    assert_eq!(read(app.room_messages_of(open)), "Yesterday 11:56");
    assert_eq!(read(&app.rooms[1].messages), "Yesterday 11:58");
    app.on_tick();
    assert!(!app.take_dirty(), "only once");
}

/// The worker made them a moment before the app saw the change, and nothing comes after them.
#[test]
fn messages_that_were_on_their_way_as_the_time_zone_changed_come_in_with_the_new_times() {
    let zone = GivenZone::hours_east(1);
    let mut app = app_with(vec![message("one", LATE)]);
    let on_their_way = vec![message("one", LATE), message("two", LATE + 20 * MINUTE)];
    assert_eq!(times(&on_their_way), [("23:50", 16), ("00:10", 17)]);
    zone.goes(9);
    app.on_tick();
    arrive(&mut app, on_their_way);
    assert_eq!(times(app.messages()), [("07:50", 17), ("08:10", 17)]);
    let read = &app.messages()[1].read_by.readers[0];
    assert!(read.time.ends_with("08:11"), "{}", read.time);
}

#[test]
fn messages_that_were_on_their_way_at_midnight_say_that_they_were_read_yesterday() {
    let _zone = GivenZone::hours_east(0);
    let clock = GivenClock::start();
    let noon = u64::try_from(Zone::Local.now().timestamp().as_millisecond()).unwrap();
    let mut app = app_with(Vec::new());
    let on_their_way = vec![message("one", noon - 5 * MINUTE)];
    clock.pass(Duration::from_secs(13 * 60 * 60));
    app.on_tick();
    arrive(&mut app, on_their_way);
    let read = &app.messages()[0].read_by.readers[0];
    assert_eq!(read.time, "Yesterday 11:56");
}
