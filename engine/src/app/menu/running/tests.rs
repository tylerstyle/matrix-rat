//! Entries that are run: they do what their keys do, for the message or the room the menu was
//! opened for, and nothing where that has changed meanwhile.

use super::*;
use crate::app::menu::tests::{
    ROOM, choose, connected, demo, key, labels, open_menu, remote, right_click, same_line, screen,
    sent, summary, timeline,
};
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, RoomCategory};
use crate::model::{RoomKind, SendState};

#[test]
fn entries_run_by_enter_and_by_click_as_their_keys_would() {
    let (mut app, mut terminal) = demo();
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    // Enter on the first entry: reply.
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.compose_mode, crate::app::ComposeMode::Reply(5));
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key(KeyCode::Esc));

    // A click on Edit.
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    choose(&mut app, &mut terminal, "Edit");
    assert!(app.modal.is_none());
    assert_eq!(app.compose_mode, crate::app::ComposeMode::Edit(5));
    assert_eq!(app.composer.text(), "Good to know, thanks.");
    app.on_event(key(KeyCode::Esc));

    // Down and Enter: the thread.
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(app.thread_open());
    app.perform(Action::CloseThread);

    // React opens the picker for that message; copy fills the clipboard.
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    choose(&mut app, &mut terminal, "React…");
    assert!(matches!(&app.modal, Some(Modal::Emoji(picker)) if picker.react_to.is_some()));
    app.on_event(key(KeyCode::Esc));
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    choose(&mut app, &mut terminal, "Copy text");
    assert_eq!(
        app.pending_copy.as_deref().map(String::as_str),
        Some("Good to know, thanks.")
    );

    // Delete, found by its letter; the letter alone does nothing.
    let count = app.messages().len();
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    app.on_event(key(KeyCode::Char('d')));
    assert_eq!(open_menu(&app).selected, 9);
    assert_eq!(app.messages().len(), count);
    // Enter asks, moving away takes the question back, Enter twice deletes.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.messages().len(), count);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("│ Again to delete "), "{text}");
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Down));
    assert!(!screen(&mut app, &mut terminal).contains("Again to delete"));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.messages().len(), count);
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.messages().len(), count - 1);

    // By mouse the same: the first click asks, the second on that row deletes.
    // Esc after the first leaves everything as it was. The key itself asks nothing.
    let (mut app, mut terminal) = demo();
    let count = app.messages().len();
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    choose(&mut app, &mut terminal, "Delete");
    assert!(app.modal.is_some());
    assert_eq!(app.messages().len(), count);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    choose(&mut app, &mut terminal, "Delete");
    choose(&mut app, &mut terminal, "Again to delete");
    assert!(app.modal.is_none());
    assert_eq!(app.messages().len(), count - 1);
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(1);
    app.rooms[0].messages[1].own = true;
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.messages().len(), count - 2);
}

#[test]
fn a_menu_that_outlived_its_message_does_nothing() {
    let (mut app, mut terminal, mut commands) = connected(vec![
        remote("1", "me", "first"),
        remote("2", "me", "second"),
    ]);
    right_click(&mut app, &mut terminal, "second");
    sent(&mut commands);
    // Changed behind the menu's back, without the check that follows an update.
    app.rooms[app.active].messages.remove(1);
    app.on_event(key(KeyCode::End));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(sent(&mut commands).is_empty());
    assert_eq!(app.messages().len(), 1);
}

#[test]
fn rooms_by_right_click_and_leaving_still_asks() {
    let (mut app, mut terminal, mut commands) = connected(vec![remote("1", "bob", "hello")]);
    sent(&mut commands);
    let text = right_click(&mut app, &mut terminal, "Beta");
    assert_eq!(
        labels(&app),
        [
            "Open",
            "Room info",
            "Media and files",
            "Threads",
            "Archive as Markdown…",
            "Mark as unread",
            "Add to favourites",
            "Move to low priority",
            "Notification mode…",
            "Leave…"
        ]
    );
    assert!(text.contains("╭ Beta "), "{text}");
    assert!(same_line(&text, "│ Room info ", " F4 │"), "{text}");
    // The room was not opened and the focus has not moved.
    assert_eq!(app.active, 0);
    assert_eq!(app.focus, Pane::Composer);

    // Leaving: the room info opens with its question; nothing is left yet.
    choose(&mut app, &mut terminal, "Leave…");
    let Some(Modal::RoomInfo(info)) = &app.modal else {
        panic!("no room info: {:?}", app.modal);
    };
    assert_eq!(info.room_id, "!b:example.org");
    assert_eq!(info.current(), Some(InfoRow::Leave));
    let seen = sent(&mut commands);
    assert!(
        seen.iter().all(|command| !command.contains("Leave")),
        "{seen:?}"
    );
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    sent(&mut commands);

    // Its media and files: that room's, not the open one's; the focus stays.
    let focus = app.focus;
    right_click(&mut app, &mut terminal, "Beta");
    choose(&mut app, &mut terminal, "Media and files");
    let Some(Modal::Gallery(gallery)) = &app.modal else {
        panic!("no gallery: {:?}", app.modal);
    };
    assert_eq!(gallery.room_id, "!b:example.org");
    assert_eq!(app.focus, focus);
    assert_eq!(app.active, 0);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    sent(&mut commands);

    // Favourite: for that room, not for the open one.
    right_click(&mut app, &mut terminal, "Beta");
    choose(&mut app, &mut terminal, "Add to favourites");
    assert_eq!(
        sent(&mut commands),
        ["Manage(SetFavourite(!b:example.org, true))"]
    );

    // Notifications: its row in the room info.
    right_click(&mut app, &mut terminal, "Beta");
    choose(&mut app, &mut terminal, "Notification mode…");
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        panic!("no room info: {:?}", app.modal);
    };
    assert_eq!(info.room_id, "!b:example.org");
    // The row is only there once the details are; it is selected then.
    assert_eq!(info.current(), Some(InfoRow::Favourite));
    info.set_details(crate::matrix::RoomDetails {
        notify: Some(crate::matrix::NotifyLevel::ALL[0]),
        ..Default::default()
    });
    assert_eq!(info.current(), Some(InfoRow::Notify));
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands);

    // Open.
    right_click(&mut app, &mut terminal, "Beta");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.active, 1);
    assert_eq!(app.focus, Pane::Composer);
}

#[test]
fn marking_a_room_as_read_is_about_that_room() {
    let (mut app, mut terminal, mut commands) = connected(vec![remote("1", "bob", "hello")]);
    let mut beta = summary("!b:example.org", "Beta", RoomCategory::Room);
    beta.unread = true;
    beta.notifications = 3;
    beta.mention = true;
    beta.mentions = 2;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Alpha", RoomCategory::Room),
        beta,
    ]));
    sent(&mut commands);
    assert_eq!(app.rooms[1].mention_count(), 2);
    right_click(&mut app, &mut terminal, "Beta");
    choose(&mut app, &mut terminal, "Mark as read");
    assert_eq!(sent(&mut commands), ["MarkRead(!b:example.org)"]);
    assert_eq!(app.rooms[1].unread, 0);
    assert!(!app.rooms[1].bold);
    // Its mentions are read too: the status line's `@` no longer counts them.
    assert_eq!(app.rooms[1].mention_count(), 0);
    // Read now, so the other way round is offered: unread, by hand.
    right_click(&mut app, &mut terminal, "Beta");
    assert!(!labels(&app).contains(&"Mark as read".to_owned()));
    choose(&mut app, &mut terminal, "Mark as unread");
    assert_eq!(sent(&mut commands), ["SetUnread(!b:example.org, true)"]);
    assert!(app.rooms[1].marked_unread && !app.rooms[1].bold);
    assert_eq!(app.rooms[1].unread, 0);
    // ...and back, which also takes the mark from the server (the worker does
    // that along with the receipt).
    right_click(&mut app, &mut terminal, "Beta");
    assert!(!labels(&app).contains(&"Mark as unread".to_owned()));
    choose(&mut app, &mut terminal, "Mark as read");
    assert_eq!(sent(&mut commands), ["MarkRead(!b:example.org)"]);
    assert!(!app.rooms[1].bold && !app.rooms[1].marked_unread);
    // An invitation is neither.
    let invite = crate::model::Room::new("!i:example.org", "Invited", RoomKind::Invite);
    let offered = menu::room_items(&invite, &menu::RoomSpaces::default(), &app.keymap);
    assert!(offered.iter().all(|item| !item.label.starts_with("Mark")));
    // With previews a room takes two lines; the second belongs to it as well.
    app.room_previews = true;
    app.rooms[1].preview = Some("bob: the second line".into());
    right_click(&mut app, &mut terminal, "bob: the");
    assert_eq!(
        open_menu(&app).target,
        Target::Room {
            id: "!b:example.org".into(),
            kind: RoomKind::Room,
        }
    );
    app.on_event(key(KeyCode::Esc));
    // Nothing left to mark.
    right_click(&mut app, &mut terminal, "Beta");
    assert!(!labels(&app).contains(&"Mark as read".to_owned()));
    // The room leaves the list while its menu is open.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        ROOM,
        "Alpha",
        RoomCategory::Room,
    )]));
    assert!(app.modal.is_none());
}

#[test]
fn a_message_that_was_sent_meanwhile_is_not_discarded_or_replied_to() {
    // On its way: "Discard" takes it out of the queue, without a question.
    let mut sending = remote("2", "me", "on its way");
    sending.item = Some(ItemRef::Transaction("txn".into()));
    sending.state = SendState::Sending;
    let first = remote("1", "bob", "first");
    let (mut app, mut terminal, mut commands) = connected(vec![first.clone(), sending]);
    sent(&mut commands);
    right_click(&mut app, &mut terminal, "on its way");
    assert_eq!(
        labels(&app),
        ["Edit", "Copy text", "Message details", "Discard"]
    );
    // The server confirms it while the menu is open: same id, now an event.
    // The menu, made for something unsent, closes.
    timeline(
        &mut app,
        vec![first.clone(), remote("2", "me", "on its way")],
    );
    assert!(app.modal.is_none());
    assert!(sent(&mut commands).is_empty());
    // Its menu now asks before deleting.
    right_click(&mut app, &mut terminal, "on its way");
    assert_eq!(labels(&app).last().unwrap(), "Delete with a reason…");
    app.on_event(key(KeyCode::End));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));

    // The same change behind the menu's back (no update came through the usual
    // way): the entry is checked again when it is run, and does nothing.
    let mut failed = remote("3", "me", "did not make it");
    failed.item = Some(ItemRef::Transaction("txn3".into()));
    failed.state = SendState::Failed;
    timeline(&mut app, vec![first.clone(), failed]);
    right_click(&mut app, &mut terminal, "did not make it");
    assert_eq!(
        labels(&app),
        [
            "Try sending again",
            "Edit",
            "Copy text",
            "Message details",
            "Discard"
        ]
    );
    let active = app.active;
    app.rooms[active].messages[1] = remote("3", "me", "did not make it");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    // Neither retried nor turned into a reply.
    assert!(sent(&mut commands).is_empty());
    assert_eq!(app.compose_mode, crate::app::ComposeMode::Normal);
    right_click(&mut app, &mut terminal, "did not make it");
    app.rooms[active].messages[1].state = SendState::Sending;
    app.on_event(key(KeyCode::End));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
}
