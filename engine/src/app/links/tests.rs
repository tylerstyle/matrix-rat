use std::time::Duration;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::tests::{
    click, connected, drain, drawn, find, key, redraw, remote, summary, toast_text,
};
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, MatrixHandle, Recovered, RoomCategory, SyncStatus};
use crate::modal::Modal;

#[test]
fn links_open_by_click_and_key() {
    let (mut app, mut terminal) = drawn();
    let last = app.rooms[0].messages.len() - 1;
    app.rooms[0].messages[last].html =
        Some("see <a href=\"https://example.org/x\">the page</a> now".into());
    app.timeline_rev += 1;
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "the page");
    app.on_event(click(col + 2, row));
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Opening https://example.org/x"
    );
    assert_eq!(app.timeline.selected, Some(last));
    // Clicking beside the link selects the message without opening anything.
    app.on_event(key(KeyCode::Esc));
    app.toast = None;
    app.on_event(click(col - 3, row));
    assert!(app.toast.is_none());
    assert_eq!(app.timeline.selected, Some(last));
    app.on_event(key(KeyCode::Char('o')));
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Opening https://example.org/x"
    );
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('o')));
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Nothing to open in this message"
    );
}

#[test]
fn opening_links_handles_event_room_user_broken_and_http() {
    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].alias = Some("#alpha:example.org".into());
    app.rooms[0].messages = vec![remote("1", "ann", "already here")];
    app.rooms[1].id = "!b:example.org".into();
    drain(&mut commands);

    // 1. Joined event by room ID -> OpenEvent.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org/%24old"));
    let jump1_gen = app.next_gen;
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!b:example.org, generation {jump1_gen})")]
    );
    assert!(app.take_opened().is_empty());

    // 2. Joined event by room alias ($ev1 loaded in room 0 -> selects locally and cancels prior jump).
    assert!(app.try_open_matrix_link("matrix:r/alpha:example.org/e/ev1"));
    assert_eq!(
        drain(&mut commands),
        [format!("CancelOpenEvent(generation {jump1_gen})")]
    );
    assert_eq!(app.timeline.selected, Some(0));

    // 3. Event in an unjoined room -> toast, never OpenEvent or browser.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21unknown:example.org/%24ev"));
    assert_eq!(
        toast_text(&app),
        Some("Join this room before jumping to a message in it")
    );
    assert!(drain(&mut commands).is_empty());
    assert!(app.take_opened().is_empty());

    // 4. Joined room link -> switches room.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org"));
    assert_eq!(app.active, 1);
    drain(&mut commands);

    // 5. Unjoined room with ?via= -> Stage::Preview (never joins sight unseen).
    assert!(
        app.try_open_matrix_link(
            "https://matrix.to/#/%23public:example.org?via=one.org&via=two.org"
        )
    );
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.stage, crate::manage::Stage::Preview);
            assert_eq!(popup.preview_target, "#public:example.org");
            assert_eq!(
                popup.preview_via,
                vec!["one.org".to_owned(), "two.org".to_owned()]
            );
            assert!(popup.preview_loading);
        }
        other => panic!("expected Preview modal, got {other:?}"),
    }
    assert_eq!(
        drain(&mut commands),
        vec!["Manage(Preview(request 1, via 2 servers))".to_owned()]
    );
    app.modal = None;

    // 6. User link -> UserInfo modal for that user.
    assert!(app.try_open_matrix_link("matrix:u/carol:example.org"));
    match &app.modal {
        Some(Modal::UserInfo(popup)) => {
            assert_eq!(popup.user_id, "@carol:example.org");
        }
        other => panic!("expected UserInfo modal, got {other:?}"),
    }
    app.modal = None;

    // 7. Broken Matrix link -> toast, never launches browser.
    assert!(app.try_open_matrix_link("https://matrix.to/#/not-valid"));
    assert!(app.toast.is_some());
    assert!(app.take_opened().is_empty());

    // 8. Normal HTTP link inside a selected message -> opens external browser.
    let web = remote("2", "ann", "see https://example.com/docs");
    app.rooms[app.active].messages.push(web);
    app.timeline.selected = Some(app.rooms[app.active].messages.len() - 1);
    app.set_focus(Pane::Timeline);
    app.perform(Action::Open);
    assert_eq!(app.take_opened(), ["https://example.com/docs"]);
}

#[test]
fn jump_to_reply_supports_loaded_unloaded_quote_click_menu_and_non_replies() {
    let (mut app, mut terminal, mut commands) = connected();
    let m0 = remote("0", "ann", "root question");
    let mut m1 = remote("1", "bob", "loaded reply");
    m1.reply_to = Some(("ann".into(), "root question".into()));
    m1.reply_event = Some("$ev0".into());
    let mut m2 = remote("2", "bob", "unloaded reply");
    m2.reply_to = Some(("ann".into(), "an earlier message".into()));
    m2.reply_event = Some("$ev_old".into());
    app.rooms[0].messages = vec![m0, m1, m2];
    drain(&mut commands);

    // Loaded reply via `p` key selects target locally.
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(1);
    app.on_event(key(KeyCode::Char('p')));
    assert_eq!(app.timeline.selected, Some(0));
    assert!(drain(&mut commands).is_empty());

    // Clicking the quote line jumps to m0 too.
    app.timeline.selected = Some(1);
    redraw(&mut app, &mut terminal);
    let (col, quote_row) = find(&terminal, "┃ ann: root question");
    app.on_event(click(col, quote_row));
    assert_eq!(app.timeline.selected, Some(0));

    // Message context menu offers "Go to replied message" for replies.
    app.timeline.selected = Some(1);
    app.perform(Action::ContextMenu);
    match &app.modal {
        Some(Modal::Menu(menu)) => {
            assert!(
                menu.items
                    .iter()
                    .any(|item| item.label == "Go to replied message"),
                "{:?}",
                menu.items
                    .iter()
                    .map(|item| &item.label)
                    .collect::<Vec<_>>()
            );
        }
        other => panic!("expected message menu, got {other:?}"),
    }
    app.modal = None;

    // Unloaded reply via `p` dispatches OpenEvent.
    app.timeline.selected = Some(2);
    app.on_event(key(KeyCode::Char('p')));
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!a, generation {})", app.next_gen)]
    );

    // Non-reply message via `p` shows a clear toast.
    app.cancel_pending_jump();
    app.timeline.selected = Some(0);
    app.on_event(key(KeyCode::Char('p')));
    assert_eq!(toast_text(&app), Some("That message is not a reply"));
}

#[test]
fn a_start_link_to_a_room_that_arrives_late_opens_the_room_not_a_preview() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.user_id = Some("@me:example.org".into());
    app.startup_room_wait = Duration::from_secs(3600);
    app.startup_target = Some("!late:example.org".into());

    // Synced, with a first list that does not have the room yet: nothing is decided.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!a:example.org",
        "Alpha",
        RoomCategory::Room,
        0,
    )]));
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    app.on_tick();
    assert!(app.startup_target.is_some());
    assert!(app.modal.is_none());

    // The room arrives: it is opened.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!late:example.org", "Late", RoomCategory::Room, 0),
    ]));
    assert!(app.startup_target.is_none());
    assert!(app.modal.is_none());
    assert_eq!(app.room_id().as_deref(), Some("!late:example.org"));
    drain(&mut commands);

    // A popup in the way stops the wait; it starts again afterwards.
    app.startup_target = Some("!behind:example.org".into());
    app.startup_missing_since = None;
    app.on_tick();
    assert!(app.startup_missing_since.is_some());
    app.perform(Action::OpenEmoji);
    assert!(app.modal.is_some());
    app.on_tick();
    assert!(app.startup_missing_since.is_none());
    app.modal = None;
    app.startup_target = None;

    // A room that never arrives is previewed once the wait is over.
    app.startup_target = Some("!never:example.org".into());
    app.startup_missing_since = None;
    app.on_tick();
    assert!(app.startup_target.is_some());
    app.startup_room_wait = Duration::ZERO;
    app.on_tick();
    assert!(app.startup_target.is_none());
    assert!(app.modal.is_some());
}

#[test]
fn cli_startup_target_waits_for_sync_and_recovery_and_fires_once() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.startup_target = Some("https://matrix.to/#/%21b:example.org/%24start".into());

    // NeedLogin must not drop startup_target.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.startup_target.is_some());
    assert!(drain(&mut commands).is_empty());

    // LoggedIn + Recovery(NeedsKey) opens recovery and keeps target deferred.
    app.modal = None;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Recovery(
        crate::matrix::RecoveryStatus::NeedsKey,
    ));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    let pre_cmds = drain(&mut commands);
    assert!(
        !pre_cmds.iter().any(|c| c.starts_with("OpenEvent")),
        "{pre_cmds:?}"
    );

    // Unlocking recovery executes startup_target once and clears it.
    app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
    assert!(app.modal.is_none());
    assert!(app.startup_target.is_none());
    let cmds = drain(&mut commands);
    assert_eq!(
        cmds,
        [format!(
            "OpenEvent(!b:example.org, generation {})",
            app.next_gen
        )]
    );

    // Further room updates never re-trigger the consumed startup_target.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    assert!(drain(&mut commands).is_empty());

    // Startup link in demo mode works without a worker.
    let mut demo = App::demo();
    demo.startup_target = Some("https://matrix.to/#/@alice:example.org".into());
    demo.maybe_open_startup_target();
    assert!(demo.startup_target.is_none());
    assert!(matches!(
        &demo.modal,
        Some(Modal::UserInfo(popup)) if popup.user_id == "@alice:example.org"
    ));
}
