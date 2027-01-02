use crate::app::App;
use crate::app::big_upload::tests::{
    big, commands, connected, key, remote, stand_in, timeline, update,
};
use crate::input::KeyCode;
use crate::matrix::{BigUploadState, MatrixEvent};

/// The message menu of a stand-in offers only what can be done with it.
#[test]
fn a_stand_ins_menu_offers_cancel_or_try_again() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    let facts = crate::menu::MessageFacts {
        connected: true,
        ..Default::default()
    };
    let labels = |app: &App| {
        let message = app.messages().last().unwrap();
        crate::menu::message_items(message, facts, &app.keymap)
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&app), ["Cancel upload"]);
    app.on_matrix(update(1, 1, BigUploadState::Failed("x".into())));
    assert_eq!(labels(&app), ["Try sending again", "Discard"]);
}

/// A stand-in shows in its own conversation only: a thread's in the thread (its
/// start goes there), a room's in the room; in another room nothing of it shows,
/// and its bar leads back to its room.
#[test]
fn a_stand_in_shows_in_its_own_conversation_only() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    assert!(stand_in(&app, 1).is_some());
    app.show_room(1);
    timeline(&mut app, vec![remote("other")]);
    assert!(stand_in(&app, 1).is_none());
    assert!(app.rooms[0].messages.iter().all(|m| m.local.is_none()));
    assert!(matches!(app.upload_progress(), Some((_, Some(0)))));
    app.click_status_upload();
    assert_eq!(app.open_index(), Some(0));
    assert!(
        stand_in(&app, 1).is_some(),
        "shown before the room's timeline comes"
    );
    timeline(&mut app, vec![remote("one")]);
    assert!(stand_in(&app, 1).is_some());
    // A detached slice around an older message is not the conversation's end.
    let generation = app.generation;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![remote("old")],
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$old".into(),
            thread_root: None,
            reached_end: false,
        }),
    });
    assert!(stand_in(&app, 1).is_none());
}

/// A stand-in is dated by the day its upload started, as the messages
/// around it are by theirs. Beside one of the same day it gets no day line of its
/// own (nor a header of its own after one of ours), and once the day is over both
/// are dated, under one day line.
#[test]
fn a_stand_in_shares_its_day_with_the_messages_beside_it_and_moves_on_with_them() {
    let today = jiff::civil::date(2026, 12, 16);
    let (mut app, _commands) = connected();
    app.date_clock = crate::dates::Clock::Fixed(today);
    app.on_tick();
    let mut earlier = remote("one");
    earlier.time = "09:00".to_owned();
    earlier.date = Some(today);
    earlier.day = "Today".to_owned();
    timeline(&mut app, vec![earlier]);
    app.on_files(vec![big("holiday.mp4")]);
    key(&mut app, KeyCode::Enter);
    assert_eq!(stand_in(&app, 1).and_then(|m| m.date), Some(today));
    let screen = |app: &mut App| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    };
    let lines = |shown: &str, label: &str| {
        shown
            .lines()
            .filter(|line| line.contains(&format!("─ {label} ─")))
            .count()
    };
    let shown = screen(&mut app);
    assert_eq!(lines(&shown, "Today"), 1, "{shown}");
    app.date_clock = crate::dates::Clock::Fixed(today.tomorrow().unwrap());
    app.on_tick();
    let shown = screen(&mut app);
    assert_eq!(lines(&shown, "Today"), 0, "{shown}");
    assert_eq!(lines(&shown, "Yesterday"), 1, "{shown}");
    // Both headers, ann's and ours, with the date.
    assert_eq!(shown.matches(" - 16 Dec").count(), 2, "{shown}");
}

/// The stand-in of a large file is made anew with each step of its upload.
#[test]
fn a_file_on_its_way_follows_the_time_zone() {
    let zone = crate::time::given::GivenZone::hours_east(1);
    let (mut app, _commands) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("holiday.mp4")]);
    key(&mut app, KeyCode::Enter);
    let sent_at = stand_in(&app, 1).and_then(|m| m.sent_at).expect("sent");
    let shown = |app: &App| stand_in(app, 1).map(|m| (m.time.clone(), m.date.unwrap()));
    let there = crate::model::time_and_day(sent_at);
    assert_eq!(shown(&app), there);
    zone.goes(9);
    let here = crate::model::time_and_day(sent_at);
    assert_ne!(there, here);
    app.on_tick();
    assert_eq!(shown(&app), here);
    app.show_big_uploads();
    assert_eq!(shown(&app), here);
}
