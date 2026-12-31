//! Reminders that come due, one or many at once: what is told and what is not, how long the text is
//! waited for, and where a click on a notification leads.

use super::*;
use crate::action::Action;
use crate::app::saved::tests::{
    ROOM, answer, click, connected, fetches, find, later, popup, save_with_reminder, saved_ids,
    screen, text_of, toast, with_reminder,
};
use crate::matrix::MatrixEvent;
use crate::model::{Room, RoomKind};
use crate::notify::NotifyMode;
use crate::saved::tests::friday;
use crate::saved::{SavedStore, Stage};

#[test]
fn a_due_reminder_notifies_with_the_text_and_shows_in_the_status_line() {
    let (mut app, mut terminal, mut commands) = with_reminder();
    later(&mut app, 3599);
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());
    assert_eq!(app.reminders_due(), 0);

    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(toast(&app), "A reminder is due");
    assert_eq!(app.reminders_due(), 1);
    // The text is asked for; the notification waits for it.
    let asked = fetches(&mut commands);
    assert_eq!(asked[0].1, [(ROOM.to_owned(), "$e1".to_owned())]);
    assert!(app.bookmarks.notices.is_empty());
    answer(
        &mut app,
        asked[0].0,
        vec![text_of("$e1", "Bob", "the shed key is under the pot")],
    );
    assert_eq!(app.bookmarks.notices.len(), 1);
    let (title, text) = crate::notify::reminder_title_and_text(&app.bookmarks.notices[0], true);
    assert_eq!(title, "Reminder: Garden");
    assert_eq!(text, "Bob: the shed key is under the pot");
    // Once.
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 1);
    assert!(fetches(&mut commands).is_empty());

    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("1 reminder due"), "{text}");
    // In the list it is marked due.
    app.perform(Action::OpenSaved);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("due since today 15:30"), "{text}");
}

#[test]
fn with_previews_off_the_notification_holds_nothing_of_the_message() {
    let (mut app, _terminal, mut commands) = with_reminder();
    app.notification_preview = false;
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    // Not even asked for.
    assert!(fetches(&mut commands).is_empty());
    assert_eq!(app.bookmarks.notices.len(), 1);
    let notice = &app.bookmarks.notices[0].notice;
    assert!(notice.body.is_empty() && notice.sender.is_empty());
    let ready = app.take_notices_with_icons();
    assert!(!ready.preview);
    assert_eq!(ready.reminders.len(), 1);
    let (title, text) = crate::notify::reminder_title_and_text(&ready.reminders[0].0, false);
    assert_eq!(
        (title.as_str(), text.as_str()),
        ("matrix-rat", "A reminder is due")
    );
    assert!(app.bookmarks.notices.is_empty());
}

#[test]
fn do_not_disturb_and_notifications_off_hold_the_notification_back_but_not_the_entry() {
    for quiet in [true, false] {
        let (mut app, mut terminal, mut commands) = with_reminder();
        if quiet {
            app.do_not_disturb = true;
        } else {
            app.notify_mode = NotifyMode::Off;
        }
        later(&mut app, 4000);
        app.saved_tick(TEXT_WAIT);
        assert!(fetches(&mut commands).is_empty());
        assert!(app.bookmarks.notices.is_empty());
        assert_eq!(app.reminders_due(), 1);
        app.toast = None;
        let text = screen(&mut app, &mut terminal);
        // Beside "do not disturb" there is room for the short form only.
        let shown = if quiet {
            "disturb  1 due"
        } else {
            "1 reminder due"
        };
        assert!(text.contains(shown), "{text}");
    }
}

#[test]
fn do_not_disturb_turned_on_while_the_text_is_awaited_holds_the_notification_back() {
    let (mut app, _terminal, mut commands) = with_reminder();
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    app.do_not_disturb = true;
    answer(&mut app, asked[0].0, vec![text_of("$e1", "Bob", "text")]);
    assert!(app.bookmarks.notices.is_empty());
}

/// The status line and the list of saved messages tell of it at once, so it can be dealt
/// with before the notification is out.
#[test]
fn a_reminder_dealt_with_while_its_text_is_awaited_is_not_notified_of() {
    type Deals = fn(&mut SavedStore);
    let due = friday().timestamp().as_second() + 3600;
    let deals: [(&str, Deals); 3] = [
        ("removed", |store| {
            store.remove(ROOM, "$e1");
        }),
        ("set to another time", |store| {
            store.set_reminder(ROOM, "$e1", Some(friday().timestamp().as_second() + 7200));
        }),
        ("done", |store| {
            store.visited(ROOM, "$e1", friday().timestamp().as_second() + 3600);
        }),
    ];
    for (what, deal) in deals {
        for comes in [true, false] {
            let (mut app, _terminal, mut commands) = with_reminder();
            later(&mut app, 3600);
            app.saved_tick(TEXT_WAIT);
            let asked = fetches(&mut commands);
            assert_eq!(app.bookmarks.store.due(due).count(), 1);
            deal(&mut app.bookmarks.store);
            assert_eq!(app.bookmarks.store.due(due).count(), 0, "{what}");
            if comes {
                answer(&mut app, asked[0].0, vec![text_of("$e1", "Bob", "text")]);
            }
            app.saved_tick(Duration::ZERO);
            assert!(app.bookmarks.notices.is_empty(), "{what}, text: {comes}");
        }
    }
}

#[test]
fn a_text_that_does_not_come_does_not_hold_the_notification_back_for_ever() {
    let (mut app, _terminal, mut commands) = with_reminder();
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(fetches(&mut commands).len(), 1);
    assert!(app.bookmarks.notices.is_empty());
    // The wait is over.
    app.saved_tick(Duration::ZERO);
    assert_eq!(app.bookmarks.notices.len(), 1);
    assert!(app.bookmarks.notices[0].notice.body.is_empty());
    let (title, text) = crate::notify::reminder_title_and_text(&app.bookmarks.notices[0], true);
    assert_eq!(title, "Reminder: Garden");
    assert_eq!(text, "A saved message is due");
    // A late answer does not notify again.
    answer(&mut app, 1, vec![text_of("$e1", "Bob", "late")]);
    assert_eq!(app.bookmarks.notices.len(), 1);
}

#[test]
fn a_message_that_cannot_be_read_gives_no_text_to_the_notification() {
    let (mut app, _terminal, mut commands) = with_reminder();
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    let mut deleted = text_of("$e1", "Bob", "[message deleted]");
    deleted.text = SavedText::Redacted;
    answer(&mut app, asked[0].0, vec![deleted]);
    assert!(app.bookmarks.notices[0].notice.body.is_empty());
    assert!(app.bookmarks.notices[0].notice.sender.is_empty());
}

#[test]
fn a_click_on_the_status_line_goes_to_the_message_and_the_reminder_is_done() {
    let (mut app, mut terminal, _commands) = with_reminder();
    app.timeline.selected = Some(2);
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "1 reminder due");
    app.on_event(click(col + 2, row));
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(app.reminders_due(), 0);
    assert!(app.bookmarks.store.items()[0].done);
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("reminder due"), "{text}");
    // It stays in the list, as done, until removed.
    app.perform(Action::OpenSaved);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("done"), "{text}");
    assert_eq!(saved_ids(&app), ["$e1"]);
}

#[test]
fn with_several_due_the_status_line_opens_the_list_at_a_due_one() {
    let (mut app, mut terminal, _commands) = with_reminder();
    for (index, at) in [(0, 100), (2, 5000)] {
        app.timeline.selected = Some(index);
        app.perform(Action::SaveForLater);
        let event = format!("$e{index}");
        app.bookmarks
            .store
            .set_reminder(ROOM, &event, Some(friday().timestamp().as_second() + at));
    }
    // Newest saved first: $e2 (waits), $e0 (due), $e1 (due).
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "2 reminders due");
    app.on_event(click(col + 2, row));
    assert_eq!(popup(&app).place.selected, 1);
}

fn clicked(app: &mut App, room_id: &str, event: Option<&str>) {
    app.on_matrix(MatrixEvent::NoticeClicked {
        room_id: room_id.into(),
        event: event.map(|event_id| (event_id.to_owned(), None)),
    });
}

fn news(app: &mut App) {
    app.on_matrix(MatrixEvent::Notice(Notice {
        room_id: ROOM.into(),
        room: "Garden".into(),
        sender: "Ann".into(),
        body: "news".into(),
        highlight: false,
        thread: None,
    }));
}

#[test]
fn a_click_goes_where_its_own_notification_pointed_whatever_came_after_it() {
    // A message's notification and a reminder's for the same room, shown in
    // either order and clicked in either order, with and without previews.
    for case in 0..8 {
        let (preview, reminder_first, click_reminder_first) =
            (case & 1 == 0, case & 2 == 0, case & 4 == 0);
        let (mut app, _terminal, mut commands) = with_reminder();
        app.notification_preview = preview;
        app.window_focused = false;
        app.timeline.selected = Some(2);
        if !reminder_first {
            news(&mut app);
        }
        later(&mut app, 3600);
        app.saved_tick(TEXT_WAIT);
        if preview {
            let asked = fetches(&mut commands);
            answer(&mut app, asked[0].0, vec![text_of("$e1", "Bob", "text")]);
        }
        if reminder_first {
            news(&mut app);
        }
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), 1, "case {case}");
        assert_eq!(ready.reminders.len(), 1, "case {case}");
        // What each notification is given to carry.
        let due = &ready.reminders[0].0;
        assert_eq!(due.notice.room_id, ROOM);
        assert_eq!(due.event, Some(("$e1".to_owned(), None)));

        let done = |app: &App| app.bookmarks.store.items()[0].done;
        if click_reminder_first {
            clicked(&mut app, ROOM, Some("$e1"));
            assert_eq!(app.timeline.selected, Some(1), "case {case}");
            assert!(done(&app), "case {case}");
            app.timeline.selected = Some(2);
            clicked(&mut app, ROOM, None);
            assert_eq!(app.timeline.selected, Some(2), "case {case}");
        } else {
            clicked(&mut app, ROOM, None);
            assert_eq!(app.timeline.selected, Some(2), "case {case}");
            assert!(!done(&app), "case {case}");
            clicked(&mut app, ROOM, Some("$e1"));
            assert_eq!(app.timeline.selected, Some(1), "case {case}");
            assert!(done(&app), "case {case}");
        }
    }
}

#[test]
fn two_reminders_in_one_room_each_go_to_their_own_message() {
    for preview in [true, false] {
        let (mut app, _terminal, mut commands) = with_reminder();
        app.notification_preview = preview;
        app.timeline.selected = Some(0);
        app.perform(Action::SaveForLater);
        app.bookmarks
            .store
            .set_reminder(ROOM, "$e0", Some(friday().timestamp().as_second() + 100));
        app.timeline.selected = Some(2);
        later(&mut app, 3600);
        app.saved_tick(TEXT_WAIT);
        if preview {
            // One question for both.
            let asked = fetches(&mut commands);
            assert_eq!(asked.len(), 1);
            answer(
                &mut app,
                asked[0].0,
                vec![text_of("$e0", "Ann", "a"), text_of("$e1", "Bob", "b")],
            );
        }
        let ready = app.take_notices_with_icons();
        let mut events: Vec<String> = ready
            .reminders
            .iter()
            .filter_map(|(due, _)| due.event.clone())
            .map(|(event_id, _)| event_id)
            .collect();
        events.sort();
        assert_eq!(events, ["$e0", "$e1"]);
        let done = |app: &App, event: &str| app.bookmarks.store.get(ROOM, event).unwrap().done;
        // The later one first.
        clicked(&mut app, ROOM, Some("$e1"));
        assert_eq!(app.timeline.selected, Some(1));
        assert!(done(&app, "$e1") && !done(&app, "$e0"));
        clicked(&mut app, ROOM, Some("$e0"));
        assert_eq!(app.timeline.selected, Some(0));
        assert!(done(&app, "$e0"));
    }
}

#[test]
fn a_click_on_the_notification_of_a_message_that_is_saved_no_more_opens_its_room() {
    let (mut app, _terminal, _commands) = with_reminder();
    app.notification_preview = false;
    app.timeline.selected = Some(2);
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    app.bookmarks.store.remove(ROOM, "$e1");
    clicked(&mut app, ROOM, Some("$e1"));
    assert_eq!(app.timeline.selected, Some(2));
    assert!(app.modal.is_none());
}

#[test]
fn many_reminders_due_together_give_one_toast_and_one_notification_that_names_none() {
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..5 {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 10);
    }
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(toast(&app), "5 reminders are due");
    // Nothing is asked: nothing of the messages is shown.
    assert!(fetches(&mut commands).is_empty());
    assert_eq!(app.bookmarks.notices.len(), 1);
    let due = &app.bookmarks.notices[0];
    assert_eq!((due.count, due.event.clone()), (5, None));
    assert!(due.notice.room_id.is_empty() && due.notice.room.is_empty());
    let (title, text) = crate::notify::reminder_title_and_text(due, true);
    assert_eq!(
        (title.as_str(), text.as_str()),
        ("matrix-rat", "5 reminders are due")
    );
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 1);
    // A click on it opens the list, at a due one.
    clicked(&mut app, "", None);
    assert!(matches!(popup(&app).stage, Stage::List));
}

#[test]
fn a_reminder_is_told_without_its_text_where_the_connection_stops() {
    let (mut app, _terminal, mut commands) = connected();
    save_with_reminder(&mut app, "$x1", ROOM, 10);
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(fetches(&mut commands).len(), 1);
    app.on_worker_crashed(true);
    app.saved_tick(TEXT_WAIT);
    assert!(app.bookmarks.notices.is_empty(), "it waits as long as ever");
    app.saved_tick(Duration::ZERO);
    assert_eq!(app.bookmarks.notices.len(), 1);

    // There is nobody to ask now, and nothing to wait for.
    save_with_reminder(&mut app, "$x2", ROOM, 70);
    later(&mut app, 120);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 2);
}

#[test]
fn a_few_reminders_due_together_are_asked_about_in_one_question() {
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..3 {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 10);
    }
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(toast(&app), "3 reminders are due");
    let asked = fetches(&mut commands);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.len(), 3);
    // The worker answers message by message.
    answer(&mut app, asked[0].0, vec![text_of("$x1", "Ann", "one")]);
    assert_eq!(app.bookmarks.notices.len(), 1);
    assert_eq!(app.bookmarks.notices[0].notice.body, "one");
    assert_eq!(app.bookmarks.waiting.len(), 1);
    answer(
        &mut app,
        asked[0].0,
        vec![text_of("$x0", "Ann", "zero"), text_of("$x2", "Ann", "two")],
    );
    assert_eq!(app.bookmarks.notices.len(), 3);
    assert!(app.bookmarks.waiting.is_empty());
    // An answer said twice notifies once.
    answer(&mut app, asked[0].0, vec![text_of("$x1", "Ann", "one")]);
    assert_eq!(app.bookmarks.notices.len(), 3);
    // Those the worker never answers for go out without text when the wait is over.
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..2 {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 10);
    }
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    answer(&mut app, asked[0].0, vec![text_of("$x1", "Ann", "one")]);
    app.saved_tick(Duration::ZERO);
    assert_eq!(app.bookmarks.notices.len(), 2);
    assert!(app.bookmarks.notices[1].notice.body.is_empty());
    assert_eq!(
        app.bookmarks.notices[1].event,
        Some(("$x0".to_owned(), None))
    );
}

#[test]
fn a_reminder_of_a_room_that_is_gone_stays_due_when_going_there_fails() {
    let (mut app, _terminal, _commands) = connected();
    save_with_reminder(&mut app, "$gone", "!left:example.org", 10);
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    app.click_due_reminder();
    assert!(
        toast(&app).contains("no longer available"),
        "{}",
        toast(&app)
    );
    assert_eq!(app.reminders_due(), 1);
    assert!(!app.bookmarks.store.items()[0].done);

    // An invited room refuses the jump too, and keeps the reminder due.
    app.rooms
        .push(Room::new("!left:example.org", "Invited", RoomKind::Invite));
    app.click_due_reminder();
    assert!(toast(&app).contains("Join this room"), "{}", toast(&app));
    assert_eq!(app.reminders_due(), 1);
    assert!(!app.bookmarks.store.items()[0].done);
}

#[test]
fn a_reminders_notification_sanitises_the_room_name() {
    let (mut app, _terminal, _commands) = with_reminder();
    app.rooms[0].name = "Garden\n\x1b[31mEvil\r\tRoom".to_owned();
    app.notification_preview = false;
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 1);
    let room = &app.bookmarks.notices[0].notice.room;
    assert!(
        !room.contains('\n') && !room.contains('\x1b') && !room.contains('\r'),
        "{room:?}"
    );
    assert!(room.contains("Garden") && room.contains("Room"), "{room:?}");
}
