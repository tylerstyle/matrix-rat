use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::older_retry_pause;
use crate::action::{Action, Pane};
use crate::app::tests::{
    alt, alt_up, click, connected, detached_timeline, drain, find, frame, key, marked_read, redraw,
    remote, screen_text, summary, timeline, toast_text, type_text,
};
use crate::app::{App, ComposeMode};
use crate::config::Config;
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, SyncStatus};
use crate::model::{ItemRef, Message, MsgKind, SendState};

#[test]
fn timeline_requests_and_stale_updates() {
    let (mut app, mut terminal, mut commands) = connected();
    // The first room list opens the first room and asks for its history.
    let seen = drain(&mut commands);
    assert!(seen.contains(&"OpenRoom(!a)".to_owned()), "{seen:?}");

    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    assert_eq!(app.rooms[0].messages.len(), 1);

    // An update from before the room switch must not land in the new room.
    let stale = timeline(&app, vec![remote("9", "ann", "late")]);
    app.open_room(1);
    assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));
    app.on_matrix(stale);
    assert!(app.rooms[1].messages.is_empty());
    // Same room id but an old generation is dropped too.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!b".into(),
        generation: app.generation - 1,
        messages: vec![remote("9", "ann", "late")],
        reached_start: false,
        detached: None,
    });
    assert!(app.rooms[1].messages.is_empty());
    redraw(&mut app, &mut terminal);
    find(&terminal, "Loading messages");
}

#[test]
fn history_is_requested_once_until_it_arrives() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    redraw(&mut app, &mut terminal);
    app.after_draw();
    let seen = drain(&mut commands);
    assert_eq!(
        seen.iter().filter(|c| *c == "Paginate(!a)").count(),
        1,
        "{seen:?}"
    );
    // Done, more exists: the next draw at the top asks again.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    // The start of the room was reached: no more requests.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: true,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
}

/// A page of older messages that could not be loaded is not the start of the
/// room (the worker said so before, and older history stayed out of reach until the
/// room was opened again). The view says it could not load them, does not ask again
/// at once (a server that is down would be asked over and over), and asks again once
/// the sync is back, or by itself after a pause that grows. An empty room says it
/// could not load its messages, not that it has none.
#[test]
fn a_failed_page_of_history_is_asked_again_and_never_reads_as_the_start() {
    let paginate = "Paginate(!a)".to_owned();
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));

    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    assert!(!app.timeline.reached_start && !app.timeline.loading_older);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&paginate), "not at once");
    find(&terminal, "could not");

    // The sync is back: asked again as soon as the top is on screen.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));
    redraw(&mut app, &mut terminal);
    find(&terminal, "loading older messages");

    // It fails again: the second pause is longer than the first.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    let failed = crate::time::Instant::now();
    app.older_retry_tick(failed + Duration::from_secs(14));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&paginate), "not before 15 s");
    app.older_retry_tick(failed + Duration::from_secs(16));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate), "after 15 s");
    // Loaded at last: the next failure waits the first pause again.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert_eq!(app.timeline.older_failures, 0);
    assert_eq!(older_retry_pause(1), Duration::from_secs(5));
    assert_eq!(older_retry_pause(3), Duration::from_secs(45));
    assert_eq!(older_retry_pause(u8::MAX), Duration::from_secs(60));

    // An empty room whose messages could not be loaded.
    app.open_room(1);
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!b".into(),
        generation: app.generation,
        messages: Vec::new(),
        reached_start: false,
        detached: None,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!b)".to_owned()));
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    redraw(&mut app, &mut terminal);
    find(&terminal, "Could not load the messages");
    assert!(
        !screen_text(&terminal).contains("No messages yet"),
        "an empty room it is not"
    );
}

/// On a phone the room list covers the chat: how far it is scrolled is only set right
/// when it is drawn again. PageUp before that still ends at the oldest message.
#[test]
fn jump_to_the_oldest_and_page_up_under_the_room_list_end_at_the_oldest_message() {
    let (mut app, _, _commands) = connected();
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let messages: Vec<Message> = (0..80)
        .map(|n| remote(&n.to_string(), "ann", &format!("message no. {n}.")))
        .collect();
    app.on_matrix(timeline(&app, messages));
    redraw(&mut app, &mut terminal);
    find(&terminal, "message no. 79.");
    app.set_focus(Pane::Sidebar);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("message no."));
    app.perform(Action::JumpToOldest);
    app.perform(Action::PageUp);
    app.set_focus(Pane::Composer);
    redraw(&mut app, &mut terminal);
    find(&terminal, "message no. 0.");
}

/// In a room with more than a screen of messages, older history that could not be
/// loaded keeps its note while its place is on screen (the pause alone asks nothing
/// there: scrolling up does), is asked for again once the sync is back, and its note
/// is not drawn over newer messages once scrolled down.
#[test]
fn a_failed_page_in_a_full_room_keeps_its_note_and_is_asked_again_when_the_sync_is_back() {
    let paginate = "Paginate(!a)".to_owned();
    let (mut app, mut terminal, mut commands) = connected();
    let messages: Vec<Message> = (0..80)
        .map(|n| remote(&n.to_string(), "ann", &format!("message {n}")))
        .collect();
    app.on_matrix(timeline(&app, messages));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(app.timeline.view_full);
    drain(&mut commands);
    // Up to the oldest: asked for.
    app.perform(Action::JumpToOldest);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    redraw(&mut app, &mut terminal);
    find(&terminal, "could not");

    // The pause is over: in a full view nothing is asked by itself, and the note stays.
    app.older_retry_tick(crate::time::Instant::now() + Duration::from_secs(6));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&paginate));
    find(&terminal, "could not");

    // The sync is back: asked again at once.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));

    // It fails again; scrolled down to the newest, the note is not drawn.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    app.perform(Action::JumpToNewest);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("could not"));
}

/// The start of the room was reached, then the SDK cleared it and kept only its
/// latest messages (a sync that missed some): the worker says so before the timeline
/// that follows, which is not empty, and the app asks for older messages again. A
/// reset of another room or opening is not this one's.
#[test]
fn a_reset_timeline_asks_for_older_messages_again() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: vec![remote("1", "ann", "hello")],
        reached_start: true,
        detached: None,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

    // Not this opening's, nor this room's: nothing changes.
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation - 1,
    });
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!b".into(),
        generation: app.generation,
    });
    // A timeline short of the start alone says nothing of what was loaded.
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    assert!(app.timeline.reached_start);

    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(&app, vec![remote("9", "ann", "after the gap")]));
    assert!(!app.timeline.reached_start);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    // And the start, once loaded again, is known again.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: true,
    });
    assert!(app.timeline.reached_start);
}

/// A slice around an event that the SDK reloads is back to its first window: the
/// reset forgets the end as well as the start, and the slice after it (whose
/// flags the worker forgot too) leaves both unreached.
#[test]
fn a_reset_slice_around_an_event_forgets_its_end_too() {
    let (mut app, _terminal, _commands) = connected();
    let slice = |app: &App, reached_end: bool| {
        let mut event = detached_timeline(
            "!a",
            app.generation,
            "$5",
            None,
            reached_end,
            vec![remote("5", "ann", "the event")],
        );
        if let MatrixEvent::Timeline { reached_start, .. } = &mut event {
            *reached_start = reached_end;
        }
        event
    };
    app.on_matrix(slice(&app, true));
    assert!(app.timeline.detached);
    assert!(app.timeline.reached_start && app.timeline.reached_end);
    app.timeline.empty_batches = 3;
    app.timeline.empty_forward_batches = 2;
    app.timeline.loading_older = true;
    app.timeline.loading_newer = true;

    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    assert!(!app.timeline.reached_start && !app.timeline.reached_end);
    assert_eq!(app.timeline.empty_batches, 0);
    assert_eq!(app.timeline.empty_forward_batches, 0);
    assert!(!app.timeline.loading_older && !app.timeline.loading_newer);
    app.on_matrix(slice(&app, false));
    assert!(app.timeline.detached);
    assert!(!app.timeline.reached_start && !app.timeline.reached_end);
}

#[test]
fn failed_pagination_stops_auto_fill_without_overflow_or_false_start() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    let _ = drain(&mut commands);
    // Unfilled viewport auto-fills once on draw.
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    assert!(app.timeline.loading_older);

    // Pagination error stops auto-fill without setting reached_start.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    assert!(!app.timeline.loading_older);
    assert!(!app.timeline.reached_start);
    assert!(app.timeline.auto_fill_failed);

    // Drawing again MUST NOT auto-fill in a loop.
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

    // Explicit user retry (arming older pagination) sends Paginate; an empty answer
    // afterward does not overflow `empty_batches` and keeps auto-fill paused.
    app.timeline.older_armed = true;
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert!(!app.timeline.reached_start);
    assert!(app.timeline.auto_fill_failed);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

    // Once a later retry actually grows the timeline, auto-fill re-arms cleanly.
    app.timeline.older_armed = true;
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    app.on_matrix(timeline(
        &app,
        vec![remote("0", "ann", "older"), remote("1", "ann", "hello")],
    ));
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert!(!app.timeline.auto_fill_failed);
}

#[test]
fn selection_and_reply_follow_their_message_when_history_loads() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(
        &app,
        vec![remote("1", "ann", "first"), remote("2", "me", "second")],
    ));
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(0));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(1));

    // Older history arrives in front, with a system line mixed in, and the SDK's
    // read marker, which is not shown: nothing was unread when the room was
    // opened (see `unread` for the line that is shown when something was).
    let system = Message {
        id: "s".into(),
        kind: MsgKind::System,
        body: "ann joined".into(),
        ..Message::default()
    };
    let marker = Message {
        id: "m".into(),
        kind: MsgKind::ReadMarker,
        ..Message::default()
    };
    app.on_matrix(timeline(
        &app,
        vec![
            remote("0", "ann", "older"),
            system,
            remote("1", "ann", "first"),
            marker,
            remote("2", "me", "second"),
        ],
    ));
    assert_eq!(app.timeline.selected, Some(3));
    assert_eq!(app.compose_mode, ComposeMode::Reply(2));
    // Moving up skips the system line.
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(2));
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(0));

    // Send the reply: it names the right event and clears the draft.
    app.on_event(key(KeyCode::Esc));
    drain(&mut commands);
    type_text(&mut app, "**hi**");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).contains(&"Send(!a)".to_owned()));
    assert!(app.composer.is_empty());
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // (EditLast edits our latest message.)
    app.perform(Action::EditLast);
    assert_eq!(app.composer.text(), "second");
    app.on_matrix(timeline(&app, vec![remote("0", "ann", "older")]));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());
}

#[test]
fn view_stays_put_when_messages_arrive_while_reading_history() {
    let (mut app, mut terminal, _commands) = connected();
    let many = |n: usize| -> Vec<Message> {
        (0..n)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect()
    };
    app.on_matrix(timeline(&app, many(60)));
    redraw(&mut app, &mut terminal);
    // Scroll up, note what is at the top of the view.
    app.timeline.scroll = 20;
    redraw(&mut app, &mut terminal);
    let before = format!("{}", terminal.backend());
    app.on_matrix(timeline(&app, many(63)));
    redraw(&mut app, &mut terminal);
    assert_eq!(format!("{}", terminal.backend()), before);
    // At the bottom, new messages are shown as they arrive.
    app.timeline.scroll = 0;
    app.on_matrix(timeline(&app, many(64)));
    redraw(&mut app, &mut terminal);
    find(&terminal, "message 63");
}

#[test]
fn read_receipts_only_for_what_was_really_seen() {
    let (mut app, mut terminal, mut commands) = connected();
    let many = |n: usize| -> Vec<Message> {
        (0..n)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect()
    };
    app.timeline.reached_start = true;
    drain(&mut commands);

    // Arriving alone marks nothing; being drawn at the newest message does, once.
    app.on_matrix(timeline(&app, many(50)));
    assert_eq!(marked_read(&mut commands), 0);
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);
    // The same messages again (a profile loaded, a reaction): nothing new to mark.
    app.on_matrix(timeline(&app, many(50)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);

    // Not while a popup covers the messages...
    app.on_event(key(KeyCode::F(1)));
    app.on_matrix(timeline(&app, many(51)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);
    // ...but as soon as it is closed.
    app.on_event(key(KeyCode::Esc));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // Not while the terminal window is in the background.
    app.on_event(InputEvent::FocusLost);
    app.on_matrix(timeline(&app, many(52)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);
    app.on_event(InputEvent::FocusGained);
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // Not while reading older messages; yes after scrolling back down.
    app.on_event(key(KeyCode::PageUp));
    frame(&mut app, &mut terminal);
    app.on_matrix(timeline(&app, many(53)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);
    app.on_event(key(KeyCode::PageDown));
    app.on_event(key(KeyCode::PageDown));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // Not when the room list hides the messages in a narrow window.
    let mut narrow = Terminal::new(TestBackend::new(50, 20)).unwrap();
    app.on_event(alt('1'));
    app.on_matrix(timeline(&app, many(54)));
    frame(&mut app, &mut narrow);
    assert_eq!(marked_read(&mut commands), 0);
}

#[test]
fn history_loading_cannot_spin() {
    let (mut app, mut terminal, mut commands) = connected();
    let paginations = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .iter()
            .filter(|c| c.starts_with("Paginate"))
            .count()
    };
    let generation = app.generation;
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    drain(&mut commands);
    // A view that is not full keeps asking, but gives up when requests bring
    // nothing to show.
    let mut asked = 0;
    for _ in 0..20 {
        frame(&mut app, &mut terminal);
        asked += paginations(&mut commands);
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
    }
    assert_eq!(asked, 5);
    // The user scrolling up asks once more.
    app.on_event(key(KeyCode::PageUp));
    frame(&mut app, &mut terminal);
    assert_eq!(paginations(&mut commands), 1);
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });

    // A full view asks only when the user scrolls to the top.
    let many: Vec<Message> = (0..80)
        .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
        .collect();
    app.on_matrix(timeline(&app, many.clone()));
    for _ in 0..5 {
        frame(&mut app, &mut terminal);
    }
    assert_eq!(paginations(&mut commands), 0);
    app.timeline.scroll = usize::MAX / 2;
    app.timeline.older_armed = true;
    frame(&mut app, &mut terminal);
    assert_eq!(paginations(&mut commands), 1);
    // Finishing does not start the next one by itself, even at the top.
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    for _ in 0..5 {
        frame(&mut app, &mut terminal);
    }
    assert_eq!(paginations(&mut commands), 0);

    // A snapshot that contains the start of the room ends all loading.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: many,
        reached_start: true,
        detached: None,
    });
    app.on_event(key(KeyCode::PageUp));
    frame(&mut app, &mut terminal);
    assert_eq!(paginations(&mut commands), 0);
}

#[test]
fn selection_never_lands_on_system_lines_and_clicks_do_not_yank_the_view() {
    let (mut app, mut terminal, _commands) = connected();
    let system = |id: &str| Message {
        id: id.into(),
        kind: MsgKind::System,
        body: "bob joined".into(),
        ..Message::default()
    };
    let mut messages: Vec<Message> = (0..60)
        .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
        .collect();
    messages.push(system("s1"));
    app.on_matrix(timeline(&app, messages));
    redraw(&mut app, &mut terminal);

    // End / jump to newest picks the newest real message, not the system line.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::End));
    assert_eq!(app.timeline.selected, Some(59));

    // Reading older messages, a click on the pane's empty area or a system line
    // focuses it without scrolling back to the bottom.
    app.on_event(key(KeyCode::Esc));
    app.timeline.scroll = 30;
    redraw(&mut app, &mut terminal);
    let before = app.timeline.scroll;
    app.on_event(click(app.screen.width - 3, 0));
    assert_eq!(app.focus, Pane::Timeline);
    redraw(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, before);
}

#[test]
fn unloaded_detached_jump_banner_and_return_to_live_paths() {
    let (mut app, mut terminal, mut commands) = connected();
    app.rooms[0].messages = (40..50)
        .map(|i| remote(&i.to_string(), "ann", &format!("live {i}")))
        .collect();
    drain(&mut commands);

    // Jump to an unloaded message in the active room.
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!a, generation {generation})")]
    );

    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    assert!(app.timeline.detached);
    assert!(!app.timeline.reached_end);
    assert_eq!(app.timeline.selected, Some(5));
    assert_eq!(app.focus, Pane::Timeline);
    redraw(&mut app, &mut terminal);
    let text = screen_text(&terminal);
    assert!(text.contains("viewing older messages"), "{text}");

    // End (JumpToNewest) clears detached mode and asks for the live timeline.
    app.on_event(key(KeyCode::End));
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
    app.on_matrix(timeline(&app, vec![remote("50", "ann", "live 50")]));
    assert!(!app.timeline.detached);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("viewing older messages"));

    // Clicking the detached banner returns to live too.
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "viewing older messages");
    app.on_event(click(col + 1, row));
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");

    // Sending a text message while detached returns to the live timeline.
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    app.set_focus(Pane::Composer);
    type_text(&mut app, "back to present");
    app.on_event(key(KeyCode::Enter));
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
    assert!(cmds.iter().any(|c| c == "Send(!a)"), "{cmds:?}");

    // Sending attachments while detached returns to live too.
    let note =
        std::env::temp_dir().join(format!("matrix-rat-jump-note-{}.txt", std::process::id()));
    std::fs::write(&note, b"hello attachment").unwrap();
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    app.attach.pending.insert(
        ("!a".to_owned(), None),
        vec![crate::upload::Chosen {
            source: note.clone().into(),
            name: "note.txt".to_owned(),
            size: 16,
        }],
    );
    redraw(&mut app, &mut terminal);
    app.set_focus(Pane::Composer);
    app.on_event(key(KeyCode::Enter));
    let _ = std::fs::remove_file(&note);
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
    assert!(
        cmds.iter().any(|c| c == "SendFiles(!a, 1 files)"),
        "{cmds:?}"
    );

    // Returning to live inside a detached thread sends OpenThread instead of OpenRoom.
    app.jump_to_event("!a".into(), "$ev2".into(), Some("$root".into()));
    let generation = app.next_gen;
    drain(&mut commands);
    let thread_slice = vec![
        remote("1", "bob", "older reply 1"),
        remote("2", "bob", "older reply 2"),
    ];
    app.on_matrix(detached_timeline(
        "!a",
        generation,
        "$ev2",
        Some("$root"),
        false,
        thread_slice,
    ));
    assert!(app.thread_open());
    assert!(app.timeline.detached);
    app.after_a_pause();
    app.on_event(key(KeyCode::End));
    assert!(app.thread_open());
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(
        cmds.iter().any(|c| c == "OpenThread(!a, $root)"),
        "{cmds:?}"
    );
}

#[test]
fn return_to_live_and_timeline_reset_remap_compose_and_selection_by_event_id() {
    let with_id = |id: &str, event: &str, sender: &str, body: &str| Message {
        id: id.into(),
        item: Some(ItemRef::Event(event.into())),
        sender: sender.into(),
        own: sender == "me",
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };

    // 1. Reply and selection started in a detached slice (prefix `t2-`) survive
    //    "back to live" when the live timeline (`t1-`) carries the same event id.
    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].messages = vec![with_id("t1-0", "$ev_live", "ann", "live")];
    drain(&mut commands);

    app.jump_to_event("!a".into(), "$ev_target".into(), None);
    let jump_gen = app.next_gen;
    drain(&mut commands);
    app.on_matrix(detached_timeline(
        "!a",
        jump_gen,
        "$ev_target",
        None,
        false,
        vec![
            with_id("t2-0", "$ev_earlier", "bob", "earlier"),
            with_id("t2-1", "$ev_target", "bob", "target"),
        ],
    ));
    assert!(app.timeline.detached);
    assert_eq!(app.timeline.selected, Some(1));
    app.compose_mode = ComposeMode::Reply(1);

    // Return to live; the live list has different timeline ids (`t1-*`) and `$ev_target`
    // now sits at index 0.
    app.return_to_live();
    drain(&mut commands);
    app.on_matrix(timeline(
        &app,
        vec![
            with_id("t1-0", "$ev_target", "bob", "target"),
            with_id("t1-1", "$ev_newest", "ann", "newest"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    assert_eq!(app.timeline.selected, Some(0));

    // 2. Edit started in a detached slice cancels cleanly when the event is absent
    //    from the live timeline, even if local ids happen to collide.
    app.jump_to_event("!a".into(), "$ev_old_mine".into(), None);
    let jump_gen = app.next_gen;
    drain(&mut commands);
    app.on_matrix(detached_timeline(
        "!a",
        jump_gen,
        "$ev_old_mine",
        None,
        false,
        vec![with_id("0", "$ev_old_mine", "me", "old mine")],
    ));
    app.composer.set_text("unsent draft");
    app.begin_edit(0, "old mine");
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));

    app.return_to_live();
    drain(&mut commands);
    app.toast = None;
    app.on_matrix(timeline(
        &app,
        vec![with_id("0", "$ev_other_mine", "me", "other mine")],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "unsent draft");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("Edit cancelled")),
        "expected cancel toast, got {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );

    // 3. A timeline rebuilt after `TimelineReset` (new prefix `t3-`) also keeps reply
    //    and selection on the same event id (with a newer message after it so index 1
    //    cannot pass via the last-message fallback).
    app.compose_mode = ComposeMode::Reply(0);
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(0);
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![
            with_id("t3-0", "$ev_before", "ann", "before"),
            with_id("t3-1", "$ev_other_mine", "me", "other mine"),
            with_id("t3-2", "$ev_after", "bob", "after"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Reply(1));
    assert_eq!(app.timeline.selected, Some(1));
}

#[test]
fn timeline_reset_keeps_transaction_target_and_toasts_on_cancel() {
    let remote_msg = |id: &str, event: &str, body: &str| Message {
        id: id.into(),
        item: Some(ItemRef::Event(event.into())),
        sender: "ann".into(),
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };
    let sending_msg = |id: &str, txn: &str, body: &str| Message {
        id: id.into(),
        item: Some(ItemRef::Transaction(txn.into())),
        sender: "me".into(),
        own: true,
        state: SendState::Sending,
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };

    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].messages = vec![
        sending_msg("t1-0", "txn-sending", "still sending"),
        remote_msg("t1-1", "$ev_after", "after"),
    ];
    app.timeline.generation = Some(app.generation);
    app.composer.set_text("saved draft");
    app.begin_edit(0, "still sending");
    type_text(&mut app, " revised");
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(0);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    drain(&mut commands);

    // TimelineReset + rebuilt timeline (`t2-*`): edit, edited text, and selection all
    // stay on `txn-sending` at index 1 (not last index 2).
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![
            remote_msg("t2-0", "$ev_before", "before"),
            sending_msg("t2-1", "txn-sending", "still sending"),
            remote_msg("t2-2", "$ev_after", "after"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Edit(1));
    assert_eq!(app.composer.text(), "still sending revised");
    assert_eq!(app.timeline.selected, Some(1));

    // Reply on the same `Transaction` target also survives a reset.
    app.cancel_compose();
    app.compose_mode = ComposeMode::Reply(1);
    app.timeline.selected = Some(1);
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![
            sending_msg("t3-0", "txn-sending", "still sending"),
            remote_msg("t3-1", "$ev_after", "after"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    assert_eq!(app.timeline.selected, Some(0));

    // When the reply target vanishes across a reset, cancelling shows a toast.
    app.toast = None;
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![remote_msg("t4-0", "$ev_after", "after")],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("Reply cancelled")),
        "expected reply-cancel toast, got {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );
}

#[test]
fn jump_failure_toasts_without_touching_active_view() {
    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].messages = vec![remote("1", "ann", "first"), remote("2", "bob", "second")];
    app.timeline.selected = Some(1);
    app.timeline.scroll = 4;
    app.composer.set_text("draft in progress");
    let saved_gen = app.generation;
    drain(&mut commands);

    app.jump_to_event("!b".into(), "$missing".into(), None);
    let jump_gen = app.next_gen;
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!b, generation {jump_gen})")]
    );

    // Stale JumpFailed for another generation is ignored.
    app.on_matrix(MatrixEvent::JumpFailed {
        generation: jump_gen.saturating_sub(1),
        reason: "stale failure".into(),
    });
    assert!(app.toast.is_none());
    assert!(app.pending_jump.is_some());

    app.on_matrix(MatrixEvent::JumpFailed {
        generation: jump_gen,
        reason: "Message not found".into(),
    });
    assert!(app.pending_jump.is_none());
    assert_eq!(toast_text(&app), Some("Message not found"));
    assert_eq!(app.active, 0);
    assert_eq!(app.generation, saved_gen);
    assert_eq!(app.rooms[0].messages.len(), 2);
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(app.timeline.scroll, 4);
    assert_eq!(app.composer.text(), "draft in progress");
}

#[test]
fn detached_view_blocks_read_receipts_and_keeps_live_unreads_intact() {
    let (mut app, mut terminal, mut commands) = connected();
    app.rooms[0].messages = vec![remote("10", "ann", "recent")];
    redraw(&mut app, &mut terminal);
    drain(&mut commands);

    app.jump_to_event("!a".into(), "$ev2".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..5)
        .map(|i| remote(&i.to_string(), "bob", &format!("slice {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev2", None, false, slice,
    ));
    redraw(&mut app, &mut terminal);
    app.after_draw();

    // Reading a historical slice never marks the live room read.
    let cmds = drain(&mut commands);
    assert!(!cmds.iter().any(|c| c.contains("MarkRead")), "{cmds:?}");
    assert!(app.timeline.marked_read.is_none());

    // Sidebar unread counters continue updating while detached.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 3),
        summary("!b", "Beta", RoomCategory::Room, 2),
    ]));
    assert_eq!(app.rooms[0].unread, 3);
    assert_eq!(app.rooms[1].unread, 2);

    // Returning to live and redrawing resumes read receipts cleanly.
    app.on_event(key(KeyCode::End));
    drain(&mut commands);
    app.on_matrix(timeline(&app, vec![remote("11", "ann", "newest")]));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "MarkRead(!a)"), "{cmds:?}");
}

#[test]
fn detached_forward_pagination_anchors_view_and_stops_at_end() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);

    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice: Vec<Message> = (0..25)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));

    // Scroll down to the bottom of the slice (`scroll == 0`), triggering forward pagination.
    for _ in 0..8 {
        app.on_event(key(KeyCode::PageDown));
    }
    assert_eq!(app.timeline.scroll, 0);
    frame(&mut app, &mut terminal);
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);
    assert!(app.timeline.loading_newer);
    redraw(&mut app, &mut terminal);
    assert!(screen_text(&terminal).contains("loading newer messages"));

    // Deliver newer messages; viewport anchor keeps bottom visible line above the new messages.
    let mut expanded: Vec<Message> = (0..32)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: expanded.clone(),
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$ev5".into(),
            thread_root: None,
            reached_end: false,
        }),
    });
    app.on_matrix(MatrixEvent::PaginatedForwards {
        generation: app.generation,
        reached_end: false,
    });
    assert!(!app.timeline.loading_newer);
    redraw(&mut app, &mut terminal);
    let text = screen_text(&terminal);
    assert!(
        app.timeline.scroll > 0,
        "anchor should hold above newer items"
    );
    assert!(text.contains("msg 24"), "{text}");

    // Scroll down again to reach the bottom, then hit the end of the timeline.
    for _ in 0..8 {
        app.on_event(key(KeyCode::PageDown));
    }
    assert_eq!(app.timeline.scroll, 0);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);

    expanded.push(remote("32", "bob", "msg 32"));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: expanded,
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$ev5".into(),
            thread_root: None,
            reached_end: true,
        }),
    });
    app.on_matrix(MatrixEvent::PaginatedForwards {
        generation: app.generation,
        reached_end: true,
    });
    assert!(app.timeline.reached_end);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.contains("PaginateForwards"))
    );
}

/// A page of newer messages of a detached slice that could not be loaded is not its
/// end: the pill goes, and scrolling down asks again.
#[test]
fn a_failed_page_of_newer_messages_is_not_the_end_of_the_slice() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice: Vec<Message> = (0..25)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    for _ in 0..8 {
        app.on_event(key(KeyCode::PageDown));
    }
    frame(&mut app, &mut terminal);
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);

    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: true,
    });
    assert!(!app.timeline.loading_newer && !app.timeline.reached_end);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("loading newer messages"));
    app.on_event(key(KeyCode::PageDown));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);
}

/// A short slice whose newer page fails asks once, not again and again by itself:
/// filling it starts again when the sync is back, or after a restart.
#[test]
fn a_short_slice_whose_newer_page_fails_asks_once_until_the_sync_is_back() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice: Vec<Message> = (0..3)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    let forwards = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .iter()
            .filter(|c| c.starts_with("PaginateForwards"))
            .count()
    };
    let mut asked = 0;
    for _ in 0..6 {
        frame(&mut app, &mut terminal);
        asked += forwards(&mut commands);
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: true,
        });
    }
    frame(&mut app, &mut terminal);
    asked += forwards(&mut commands);
    assert!(!app.timeline.view_full, "the slice is short");
    assert_eq!(asked, 1, "one request, not one after each failure");

    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    frame(&mut app, &mut terminal);
    assert_eq!(
        forwards(&mut commands),
        1,
        "asked again when the sync is back"
    );

    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: true,
    });
    app.clear_in_flight_for_restart();
    assert_eq!(
        app.timeline.empty_forward_batches, 0,
        "a restart starts afresh"
    );
    // The refusal of a request that went out before the restart comes late: it
    // stops nothing (no request is in flight).
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: true,
    });
    assert_eq!(app.timeline.empty_forward_batches, 0, "a late refusal");
}

#[test]
fn detached_banner_counts_new_messages_and_ignores_notices_when_detached() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, mut terminal, mut commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    app.rooms[0].messages = vec![remote("1", "ann", "live msg")];
    drain(&mut commands);

    let notice = |room: &str, thread: Option<&str>| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: "Alpha".into(),
            sender: "bob".into(),
            body: "ping".into(),
            highlight: false,
            thread: thread.map(str::to_owned),
        })
    };

    // Live view at bottom & focused: notice suppressed because message is on screen.
    app.on_matrix(notice("!a", None));
    assert!(app.take_notices().0.is_empty());

    // Jump to an unloaded message: detached slice opens at generation `g`.
    app.jump_to_event("!a".into(), "$old1".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    app.on_matrix(detached_timeline(
        "!a",
        generation,
        "$old1",
        None,
        false,
        vec![
            remote("1", "bob", "old one"),
            Message {
                item: Some(crate::model::ItemRef::Event("$old1".into())),
                ..remote("2", "bob", "old target")
            },
        ],
    ));
    assert!(app.timeline.detached);
    assert_eq!(app.timeline.scroll, 0);

    // Even with scroll == 0 and window focused, a new live message triggers a notice
    // when viewing a detached slice (`!detached` is required for watching).
    app.on_matrix(notice("!a", None));
    assert_eq!(app.take_notices().0.len(), 1);

    // Stale generation DetachedNew is ignored; matching generation updates banner.
    app.on_matrix(MatrixEvent::DetachedNew {
        generation: generation - 1,
        count: 9,
    });
    assert_eq!(app.timeline.detached_new, 0);
    app.on_matrix(MatrixEvent::DetachedNew {
        generation,
        count: 3,
    });
    assert_eq!(app.timeline.detached_new, 3);
    redraw(&mut app, &mut terminal);
    find(&terminal, "viewing older messages · 3 new · End");

    // Pagination within the same detached slice preserves detached_new.
    app.on_matrix(detached_timeline(
        "!a",
        generation,
        "$old1",
        None,
        false,
        vec![remote("0", "bob", "older still")],
    ));
    assert_eq!(app.timeline.detached_new, 3);

    // Works identically inside a detached thread.
    app.jump_to_event("!a".into(), "$reply_old".into(), Some("$root".into()));
    let tgen = app.next_gen;
    app.on_matrix(detached_timeline(
        "!a",
        tgen,
        "$reply_old",
        Some("$root"),
        false,
        vec![Message {
            item: Some(crate::model::ItemRef::Event("$reply_old".into())),
            ..remote("3", "bob", "old reply")
        }],
    ));
    app.on_matrix(MatrixEvent::DetachedNew {
        generation: tgen,
        count: 2,
    });
    redraw(&mut app, &mut terminal);
    find(&terminal, "viewing older messages · 2 new · End");

    // Returning to live clears detached_new.
    app.perform(Action::JumpToNewest);
    assert_eq!(app.timeline.detached_new, 0);
}

#[test]
fn jump_to_date_action_and_date_event_handling() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        RoomSummary {
            id: "!a:example.org".into(),
            name: "Alpha".into(),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        },
        RoomSummary {
            id: "!inv:example.org".into(),
            name: "Invite".into(),
            category: crate::matrix::RoomCategory::Invite,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        },
    ]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:example.org".into(),
        generation: app.generation,
        messages: vec![Message {
            id: "m1".into(),
            item: Some(ItemRef::Event("$ev1:example.org".into())),
            sender: "Alice".into(),
            body: "hello".into(),
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}

    // Refuses while editing.
    app.compose_mode = ComposeMode::Edit(0);
    app.perform(Action::JumpToDate);
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Finish or cancel the edit first")
    );
    app.compose_mode = ComposeMode::Normal;

    // Refuses in an invite room (not joined).
    app.show_room(1);
    app.perform(Action::JumpToDate);
    assert_ne!(app.composer.text(), "/goto ");
    app.show_room(0);
    while commands.try_recv().is_ok() {}

    // Stashes non-empty non-slash draft + marks, sets `/goto `, Esc restores draft + marks.
    app.composer.set_text("hello Bob");
    app.complete.marks =
        vec![crate::complete::MentionMark::user("Bob", "@bob:example.org").with_at(Some(6))];
    app.set_focus(Pane::Timeline);
    app.perform(Action::JumpToDate);
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.composer.text(), "/goto ");
    assert!(app.complete.marks.is_empty());

    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "hello Bob");
    assert_eq!(app.complete.marks.len(), 1);

    // Palette lists JumpToDate even unbound.
    let pal = crate::palette::Palette::open(app.palette_context());
    let jump_entry = pal
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::JumpToDate))
        .expect("JumpToDate in palette");
    assert!(jump_entry.enabled);
    assert_eq!(jump_entry.title, "Jump to date");
    assert_eq!(jump_entry.hint, None);

    // Submit `/goto 2024-01-15`: sends EventByTimestamp, clears composer, restores draft.
    app.perform(Action::JumpToDate);
    app.composer.set_text("/goto 2024-01-15");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "hello Bob");
    assert_eq!(app.complete.marks.len(), 1);
    let (req_id, sent_room) = match commands.try_recv() {
        Ok(MatrixCmd::EventByTimestamp {
            request, room_id, ..
        }) => (request, room_id),
        other => panic!("expected EventByTimestamp, got {other:?}"),
    };
    assert_eq!(sent_room, "!a:example.org");
    assert!(format!("{app:?}").contains("pending_date_jump: true"));

    // Stale request is ignored.
    app.on_matrix(MatrixEvent::DateEvent {
        request: req_id + 99,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::NotFound),
    });
    assert!(app.pending_date_jump.is_some());

    // Ok(event_id) jumps to the event (selects loaded event or sends OpenEvent).
    app.on_matrix(MatrixEvent::DateEvent {
        request: req_id,
        room_id: "!a:example.org".into(),
        result: Ok("$ev1:example.org".into()),
    });
    assert!(app.pending_date_jump.is_none());
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(0));

    // NotFound, Unsupported, and Failed toasts.
    app.pending_date_jump = Some((500, "!a:example.org".into()));
    app.on_matrix(MatrixEvent::DateEvent {
        request: 500,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::NotFound),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("No messages on or after that date")
    );

    app.pending_date_jump = Some((502, "!a:example.org".into()));
    app.on_matrix(MatrixEvent::DateEvent {
        request: 502,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::Unsupported),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Homeserver does not support jumping that far back by date")
    );

    app.pending_date_jump = Some((501, "!a:example.org".into()));
    app.on_matrix(MatrixEvent::DateEvent {
        request: 501,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::Failed),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Could not look up that date")
    );
}
