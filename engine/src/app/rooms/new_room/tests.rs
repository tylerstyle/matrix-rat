use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::rooms::tests::{
    CHAT, ROOM, all_commands, answer, answer_opened, click_on, connected, ctrl, find, key,
    new_popup, public_preview, screen, sent, summary, type_text,
};
use crate::input::{InputEvent, KeyCode};
use crate::manage::{Click, NewPopup, Stage};
use crate::matrix::{DirectoryPage, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, RoomCategory};
use crate::modal::Modal;
use crate::model::RoomKind;
use crate::time::Instant;
use crate::ui::hit::{HitId, InputTarget};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

#[test]
fn chooser_by_keys_and_back() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_event(ctrl('n'));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    let text = screen(&mut app, &mut terminal);
    for needle in ["Join a room", "Start a direct chat", "Create a room"] {
        find(&text, needle);
    }
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(new_popup(&app).stage, Stage::Direct);
    // Esc goes back to the chooser, then closes.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    // A number past the last choice is none.
    app.on_event(key(KeyCode::Char('5')));
    assert_eq!(new_popup(&app).stage, Stage::Choose);
    app.on_event(key(KeyCode::Char('3')));
    assert_eq!(new_popup(&app).stage, Stage::Create);
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn joining_by_address_previews_reports_and_opens_the_room() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(new_popup(&app).stage, Stage::Browse);
    // Words are searched for in the list of public rooms; nothing is joined.
    type_text(&mut app, "not an address");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    // A pasted link, as it is: the room's preview first.
    app.on_event(ctrl('u'));
    app.on_event(InputEvent::Paste(
        "https://matrix.to/#/#new:example.org?via=example.org\n".into(),
    ));
    find(&screen(&mut app, &mut terminal), "Enter shows the room");
    app.on_event(key(KeyCode::Enter));
    let request = match sent(&mut commands).as_slice() {
        [
            ManageCmd::Preview {
                request,
                target,
                via,
            },
        ] => {
            assert_eq!(target, "#new:example.org");
            assert_eq!(via, &["example.org"]);
            *request
        }
        other => panic!("{other:?}"),
    };
    answer(
        &mut app,
        ManageEvent::Preview {
            request,
            result: Ok(Box::new(public_preview("#new:example.org"))),
        },
    );
    // Then its Join.
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands).as_slice() {
        [ManageCmd::Join { target, via, .. }] => {
            assert_eq!(target, "#new:example.org");
            assert_eq!(via, &["example.org"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(new_popup(&app).busy.is_some());
    find(&screen(&mut app, &mut terminal), "Joining…");
    // Locked while waiting: nothing is sent twice.
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "x");
    assert!(sent(&mut commands).is_empty());
    // The server's refusal is shown in the form, made safe.
    answer_opened(&mut app, Err("Could not join: not found".into()));
    assert!(new_popup(&app).busy.is_none());
    find(
        &screen(&mut app, &mut terminal),
        "Could not join: not found",
    );
    // Again; this time it works. The room is opened when the list has it.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    answer_opened(&mut app, Ok("!new:example.org".into()));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, ROOM);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary("!new:example.org", "New", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
    ]));
    assert_eq!(app.room().unwrap().id, "!new:example.org");
    assert_eq!(app.focus, Pane::Composer);
    // Only once: a later update of the list changes nothing.
    app.perform(Action::OpenRoom(0));
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary("!new:example.org", "New", RoomCategory::Room),
    ]));
    assert_eq!(app.room().unwrap().id, ROOM);
}

#[test]
fn a_person_in_join_a_room_opens_their_profile() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    all_commands(&mut commands);
    type_text(&mut app, "https://matrix.to/#/@carol:example.org");
    app.tick_dir_search();
    find(
        &screen(&mut app, &mut terminal),
        "A person's address: Enter shows their profile.",
    );
    app.on_event(key(KeyCode::Enter));
    // Their profile, where a chat starts; no chat is made and nothing is searched.
    assert!(matches!(&app.modal, Some(Modal::UserInfo(p)) if p.user_id == "@carol:example.org"));
    let cmds = all_commands(&mut commands);
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            MatrixCmd::FetchUserProfile { user_id, .. } if user_id == "@carol:example.org"
        )),
        "{cmds:?}"
    );
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, MatrixCmd::SearchDirectory { .. } | MatrixCmd::Manage(_))),
        "{cmds:?}"
    );
}

#[test]
fn direct_chat_validates_and_reuses_what_is_there() {
    let (mut app, _terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Direct)));
    // Opened at the form: Esc closes instead of showing the chooser.
    assert!(new_popup(&app).single);
    for bad in ["bob", "@bob", "#room:example.org", "@me:example.org"] {
        app.on_event(ctrl('u'));
        type_text(&mut app, bad);
        app.on_event(key(KeyCode::Enter));
        assert!(new_popup(&app).error.is_some(), "{bad}");
        assert!(sent(&mut commands).is_empty(), "{bad}");
    }
    app.on_event(ctrl('u'));
    type_text(&mut app, "bob:example.org");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::DirectChat { user_id, .. }] if user_id == "@bob:example.org"
    ));
    // The worker found the existing chat: it is in the list already and opens.
    answer_opened(&mut app, Ok(CHAT.into()));
    assert!(app.modal.is_none());
    assert_eq!(app.room().unwrap().id, CHAT);
    app.perform(Action::Manage(Click::Stage(Stage::Direct)));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn creating_private_and_public_rooms() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Create)));
    // No name, no room.
    for _ in 0..NewPopup::BUTTON + 1 {
        app.on_event(key(KeyCode::Enter));
    }
    assert!(sent(&mut commands).is_empty());
    assert_eq!(
        new_popup(&app).error.as_deref(),
        Some("Give the room a name.")
    );
    // Private and encrypted unless said otherwise.
    click_on(&mut app, &mut terminal, "Name");
    type_text(&mut app, " Rat plans ");
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "what next");
    click_on(&mut app, &mut terminal, " Create room ");
    match sent(&mut commands).as_slice() {
        [
            ManageCmd::Create {
                name,
                topic,
                alias: None,
                encrypted: true,
                ..
            },
        ] => {
            assert_eq!(name, "Rat plans");
            assert_eq!(topic.as_deref(), Some("what next"));
        }
        other => panic!("{other:?}"),
    }
    answer_opened(
        &mut app,
        Err("Could not create the room: not allowed".into()),
    );
    // Public: needs an address, and only its first part.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Up));
    assert_eq!(new_popup(&app).focus, NewPopup::ACCESS);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(new_popup(&app).public);
    find(&screen(&mut app, &mut terminal), "Address");
    click_on(&mut app, &mut terminal, " Create room ");
    assert!(sent(&mut commands).is_empty());
    click_on(&mut app, &mut terminal, "Address");
    type_text(&mut app, "#rats:example.org");
    click_on(&mut app, &mut terminal, " Create room ");
    assert!(sent(&mut commands).is_empty());
    assert!(new_popup(&app).error.as_ref().unwrap().contains("colon"));
    click_on(&mut app, &mut terminal, "Address");
    app.on_event(ctrl('u'));
    type_text(&mut app, "rat-plans");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands).as_slice() {
        [
            ManageCmd::Create {
                alias: Some(alias),
                encrypted: false,
                ..
            },
        ] => assert_eq!(alias, "rat-plans"),
        other => panic!("{other:?}"),
    }
    // Switching a private room's encryption off is possible, by the switch.
    answer_opened(&mut app, Err("no".into()));
    click_on(&mut app, &mut terminal, "Public");
    assert!(!new_popup(&app).public);
    click_on(&mut app, &mut terminal, "Encryption");
    assert!(!new_popup(&app).encrypted);
    click_on(&mut app, &mut terminal, " Create room ");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Create {
            alias: None,
            encrypted: false,
            ..
        }]
    ));
}

#[test]
fn browse_public_rooms_debounce_pagination_errors_and_redaction() {
    use crate::matrix::{PreviewJoinRule, PreviewMembership, PublicRoom, RoomPreview};

    let (mut app, mut terminal, mut commands) = connected();
    all_commands(&mut commands);

    // Choosing option 4 opens Browse with own HS hint and searches immediately.
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.stage, Stage::Browse);
            assert_eq!(popup.dir_default_server.as_deref(), Some("example.org"));
            assert!(popup.dir_searching);
        }
        other => panic!("expected Browse modal, got {other:?}"),
    }
    let cmds = all_commands(&mut commands);
    assert!(matches!(
        cmds.as_slice(),
        [MatrixCmd::SearchDirectory { query, server: None, generation: g }]
            if query.is_empty() && *g > 0
    ));
    let g0 = app.dir_search_gen;

    // Typing cancels the active worker search, arms 250 ms debounce, and ignores stale results.
    type_text(&mut app, "rust");
    let cmds = all_commands(&mut commands);
    assert!(matches!(
        cmds.as_slice(),
        [MatrixCmd::CancelDirectorySearch]
    ));
    assert!(app.dir_search_debounce.is_some());
    let g1 = app.dir_search_gen;
    assert!(g1 > g0);

    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g0,
        append: false,
        rooms: vec![PublicRoom {
            room_id: "!stale:example.org".into(),
            name: Some("Stale".into()),
            alias: None,
            topic: None,
            avatar: None,
            joined_members: 1,
            world_readable: false,
            knock: false,
            joined: false,
        }],
        has_more: false,
    }));
    if let Some(Modal::New(popup)) = &app.modal {
        assert!(popup.dir_results.is_empty());
    }

    // Elapsed debounce dispatches the new search query.
    app.dir_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
    app.tick_dir_search();
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: None, generation }]
            if query == "rust" && *generation == g1
    ));

    let page1 = DirectoryPage {
        generation: g1,
        append: false,
        rooms: vec![
            PublicRoom {
                room_id: ROOM.into(),
                name: Some("Rats".into()),
                alias: Some("#rats:example.org".into()),
                topic: Some("Already here".into()),
                avatar: None,
                joined_members: 42,
                world_readable: true,
                knock: false,
                joined: true,
            },
            PublicRoom {
                room_id: "!secret:example.org".into(),
                name: Some("Secret Club".into()),
                alias: Some("#club:example.org".into()),
                topic: Some("Ask politely to enter".into()),
                avatar: None,
                joined_members: 15,
                world_readable: false,
                knock: true,
                joined: false,
            },
            PublicRoom {
                room_id: "!a:example.org".into(),
                name: Some("Alpha".into()),
                alias: None,
                topic: None,
                avatar: None,
                joined_members: 5,
                world_readable: false,
                knock: false,
                joined: false,
            },
            PublicRoom {
                room_id: "!b:example.org".into(),
                name: Some("Beta".into()),
                alias: None,
                topic: None,
                avatar: None,
                joined_members: 4,
                world_readable: false,
                knock: false,
                joined: false,
            },
        ],
        has_more: true,
    };
    app.on_matrix(MatrixEvent::DirectoryResults(page1.clone()));
    insta::assert_snapshot!("directory_browse", screen(&mut app, &mut terminal));

    // Stepping near the bottom triggers pagination cleanly once and deduplicates.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::DirectoryNextPage { generation }] if *generation == g1
    ));
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g1,
        append: true,
        rooms: vec![
            // Duplicate room ID must not be inserted twice.
            PublicRoom {
                room_id: "!b:example.org".into(),
                name: Some("Beta".into()),
                alias: None,
                topic: None,
                avatar: None,
                joined_members: 4,
                world_readable: false,
                knock: false,
                joined: false,
            },
            PublicRoom {
                room_id: "!c:example.org".into(),
                name: Some("Gamma".into()),
                alias: None,
                topic: Some("Third page entry".into()),
                avatar: None,
                joined_members: 3,
                world_readable: false,
                knock: false,
                joined: false,
            },
        ],
        has_more: false,
    }));
    if let Some(Modal::New(popup)) = &app.modal {
        assert_eq!(popup.dir_results.len(), 5);
        assert!(!popup.dir_has_more);
    }

    // Switching to Server field + error + Enter retries; Enter on joined room opens it directly.
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "other.org");
    app.dir_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
    app.tick_dir_search();
    let g2 = app.dir_search_gen;
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: Some(s), generation }]
            if query == "rust" && s == "other.org" && *generation == g2
    ));
    let err_event = MatrixEvent::DirectoryError {
        generation: g2,
        message: "other.org does not share a public room directory.".into(),
    };
    app.on_matrix(err_event);
    let err_screen = screen(&mut app, &mut terminal);
    find(&err_screen, "does not share a public room directory");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { server: Some(s), .. }] if s == "other.org"
    ));

    // Deliver joined entry and hit Enter -> closes popup and switches to ROOM directly.
    let g3 = app.dir_search_gen;
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g3,
        append: false,
        rooms: vec![page1.rooms[0].clone()],
        has_more: false,
    }));
    app.open_room(1); // start in CHAT so switching to ROOM proves navigation
    all_commands(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.room().map(|r| r.id.as_str()), Some(ROOM));

    // Redacting Debug checks.
    let secret_preview = RoomPreview {
        room_id: "!topsecret:other.org".into(),
        canonical_alias: Some("#hidden-alias:other.org".into()),
        name: Some("Private Name".into()),
        topic: Some("Confidential Topic".into()),
        avatar: Some("mxc://other.org/abc".into()),
        joined_members: 9,
        join_rule: PreviewJoinRule::Knock,
        encrypted: None,
        world_readable: false,
        membership: PreviewMembership::None,
        via: vec!["other.org".into()],
        space: false,
    };
    for dbg in [
        format!("{page1:?}"),
        format!("{:?}", page1.rooms[0]),
        format!("{secret_preview:?}"),
        format!(
            "{:?}",
            MatrixCmd::SearchDirectory {
                query: "secretquery".into(),
                server: Some("secret.org".into()),
                generation: 1
            }
        ),
        format!(
            "{:?}",
            MatrixEvent::DirectoryError {
                generation: 1,
                message: "secret error body".into(),
            }
        ),
        format!(
            "{:?}",
            ManageCmd::Knock {
                request: 1,
                target: "#club:example.org".into(),
                via: vec!["example.org".into()],
                reason: Some("secret reason".into()),
            }
        ),
        format!("{:?}", NewPopup::new(Stage::Browse)),
    ] {
        for leaked in [
            "Rats",
            "Already here",
            "topsecret",
            "hidden-alias",
            "Private Name",
            "Confidential Topic",
            "secretquery",
            "secret.org",
            "secret error",
            "#club:example.org",
            "secret reason",
        ] {
            assert!(!dbg.contains(leaked), "leaked {leaked:?} in {dbg}");
        }
    }
}

#[test]
fn browse_takes_a_room_address_and_says_where_else_to_look() {
    let (mut app, mut terminal, mut commands) = connected();
    all_commands(&mut commands);
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    let g = app.dir_search_gen;
    all_commands(&mut commands);

    // This server lists nothing: matrix.org's list is asked, once, for the same words.
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g,
        append: false,
        rooms: Vec::new(),
        has_more: false,
    }));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: Some(server), generation }]
            if query.is_empty() && server == "matrix.org" && *generation == g
    ));
    find(
        &screen(&mut app, &mut terminal),
        "Nothing on this server; searching matrix.org…",
    );
    // matrix.org cannot be asked (a server that does not federate): quietly, this
    // server's empty list is what is shown, and the hint names another server and
    // pasting an address.
    app.on_matrix(MatrixEvent::DirectoryError {
        generation: g,
        message: "Could not search: not allowed".into(),
    });
    assert!(all_commands(&mut commands).is_empty());
    let view = screen(&mut app, &mut terminal);
    assert!(!view.contains("not allowed"), "{view}");
    assert!(
        view.contains("This server lists no public rooms."),
        "{view}"
    );
    assert!(view.contains("for example matrix.org"), "{view}");
    assert!(view.contains("#room:server"), "{view}");

    // An address does not go to the directory as a search term; Browse offers the room.
    type_text(&mut app, "#rust:matrix.org");
    app.tick_dir_search();
    let cmds = all_commands(&mut commands);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, MatrixCmd::SearchDirectory { .. })),
        "{cmds:?}"
    );
    assert!(app.dir_search_debounce.is_none());
    assert!(matches!(&app.modal, Some(Modal::New(p)) if !p.dir_searching));
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("A room's address: Enter shows the room."),
        "{view}"
    );
    assert!(view.contains("#rust:matrix.org"), "{view}");
    assert!(view.contains("Enter or a click shows this room"), "{view}");
    assert!(!view.contains("lists no public rooms"), "{view}");

    // Enter previews it, Esc comes back to Browse with the address still there.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Preview && p.preview_from_browse
    ));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#rust:matrix.org" && via.is_empty()
    ));
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Browse && p.dir_query.as_str() == "#rust:matrix.org"
    ));

    // A click on the room does the same; a room id brings its server along.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup
            .dir_query
            .set("https://matrix.to/#/!abc:other.org?via=third.org");
    }
    app.on_dir_search_input_changed();
    app.perform(Action::Manage(Click::BrowseAddress));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "!abc:other.org" && via == &["third.org".to_owned(), "other.org".to_owned()]
    ));

    // The address of a room we are in opens it.
    app.on_event(key(KeyCode::Esc));
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.dir_query.set(ROOM);
    }
    app.on_dir_search_input_changed();
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.open_room_id(), Some(ROOM));
}

#[test]
fn browse_asks_matrix_org_when_this_server_has_nothing() {
    use crate::matrix::PublicRoom;

    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    // The typing pause is over: the search goes out (or does not), with what it sent.
    let fire = |app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>| {
        all_commands(commands);
        app.dir_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_dir_search();
        (app.dir_search_gen, all_commands(commands))
    };
    let page = |app: &mut App, generation: u64, rooms: Vec<PublicRoom>, has_more: bool| {
        app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
            generation,
            append: false,
            rooms,
            has_more,
        }));
    };
    let room = |room_id: &str, name: &str| PublicRoom {
        room_id: room_id.into(),
        name: Some(name.into()),
        alias: None,
        topic: None,
        avatar: None,
        joined_members: 5,
        world_readable: false,
        knock: false,
        joined: false,
    };

    // Words this server's list has nothing for: matrix.org's is asked for them, once.
    type_text(&mut app, "rust");
    let (g, sent_now) = fire(&mut app, &mut commands);
    assert!(matches!(
        sent_now.as_slice(),
        [MatrixCmd::SearchDirectory { query, server: None, .. }] if query == "rust"
    ));
    page(&mut app, g, Vec::new(), false);
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::SearchDirectory { query, server: Some(server), generation }]
            if query == "rust" && server == "matrix.org" && *generation == g
    ));
    page(
        &mut app,
        g,
        vec![
            room("!rust:Matrix.org", "Rust"),
            room("!tools:other.org", "Rust tools"),
        ],
        true,
    );
    assert!(all_commands(&mut commands).is_empty());
    find(
        &screen(&mut app, &mut terminal),
        "2+ public rooms on matrix.org (none on this server)",
    );

    // A room from that list is asked about through matrix.org (server names are not
    // case-sensitive: the room id's server is the same one).
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "!rust:Matrix.org" && via == &["matrix.org".to_owned()]
    ));
    app.on_event(key(KeyCode::Esc));
    find(
        &screen(&mut app, &mut terminal),
        "on matrix.org (none on this server)",
    );

    // Nothing there either: said so; the hint still names the Server field.
    app.on_event(ctrl('u'));
    type_text(&mut app, "zzz");
    let (g, _) = fire(&mut app, &mut commands);
    page(&mut app, g, Vec::new(), false);
    assert_eq!(all_commands(&mut commands).len(), 1);
    page(&mut app, g, Vec::new(), false);
    assert!(all_commands(&mut commands).is_empty());
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("No matching public rooms here or on matrix.org."),
        "{view}"
    );
    assert!(view.contains("under Server (Tab)"), "{view}");
    assert!(!view.contains("for example matrix.org"), "{view}");

    // An address pasted while a search runs: the search is called off, and its late
    // answer is not shown.
    app.on_event(ctrl('u'));
    type_text(&mut app, "tea");
    let (g, _) = fire(&mut app, &mut commands);
    app.on_event(ctrl('u'));
    app.on_event(InputEvent::Paste("#tea:example.org".into()));
    assert!(
        all_commands(&mut commands)
            .iter()
            .any(|c| matches!(c, MatrixCmd::CancelDirectorySearch))
    );
    page(&mut app, g, vec![room("!late:example.org", "Late")], false);
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("#tea:example.org") && !view.contains("Late"),
        "{view}"
    );

    // A server typed in while Search holds an address: nothing is searched; the server
    // is asked about the room too.
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "Example.org");
    let (_, sent_now) = fire(&mut app, &mut commands);
    assert!(sent_now.is_empty(), "{sent_now:?}");
    app.perform(Action::Manage(Click::BrowseAddress));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#tea:example.org" && via == &["Example.org".to_owned()]
    ));
    app.on_event(key(KeyCode::Esc));

    // A server asked for by name is not swapped for matrix.org; its empty list is its own.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.dir_query.set("");
        popup.dir_server.set("other.org");
    }
    app.on_dir_search_input_changed();
    let (g, sent_now) = fire(&mut app, &mut commands);
    assert!(matches!(
        sent_now.as_slice(),
        [MatrixCmd::SearchDirectory { server: Some(server), .. }] if server == "other.org"
    ));
    page(&mut app, g, Vec::new(), false);
    assert!(all_commands(&mut commands).is_empty());
    let view = screen(&mut app, &mut terminal);
    assert!(
        view.contains("That server lists no public rooms."),
        "{view}"
    );
    assert!(!view.contains("Each server lists"), "{view}");
}

#[test]
fn preview_and_knock_flow_and_pending_withdraw() {
    use crate::matrix::{PreviewJoinRule, PreviewMembership, PublicRoom, RoomPreview};

    let (mut app, mut terminal, mut commands) = connected();
    all_commands(&mut commands);

    // Browse -> Enter on unjoined knock room -> Preview -> Esc back to Browse -> Re-enter -> Knock.
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Char('1')));
    let g = app.dir_search_gen;
    all_commands(&mut commands);
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g,
        append: false,
        rooms: vec![PublicRoom {
            room_id: "!club:other.org".into(),
            name: Some("Tea Club".into()),
            alias: Some("#club:other.org".into()),
            topic: Some("Warm tea discussions".into()),
            avatar: None,
            joined_members: 18,
            world_readable: false,
            knock: true,
            joined: false,
        }],
        has_more: false,
    }));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Preview && p.preview_loading && p.preview_from_browse
    ));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#club:other.org" && via == &["other.org".to_owned()]
    ));

    let req = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req,
            result: Ok(Box::new(RoomPreview {
                room_id: "!club:other.org".into(),
                canonical_alias: Some("#club:other.org".into()),
                name: Some("Tea Club".into()),
                topic: Some("Warm tea discussions".into()),
                avatar: None,
                joined_members: 18,
                join_rule: PreviewJoinRule::Knock,
                encrypted: None,
                world_readable: false,
                membership: PreviewMembership::None,
                via: vec!["other.org".into()],
                space: false,
            })),
        },
    );
    insta::assert_snapshot!("room_preview_knock", screen(&mut app, &mut terminal));

    // Esc goes back to Browse preserving directory results; Enter opens Preview again.
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p)) if p.stage == Stage::Browse && p.dir_results.len() == 1
    ));
    app.on_event(key(KeyCode::Enter));
    sent(&mut commands);
    let req2 = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req2,
            result: Ok(Box::new(RoomPreview {
                room_id: "!club:other.org".into(),
                canonical_alias: Some("#club:other.org".into()),
                name: Some("Tea Club".into()),
                topic: Some("Warm tea discussions".into()),
                avatar: None,
                joined_members: 18,
                join_rule: PreviewJoinRule::Knock,
                encrypted: None,
                world_readable: false,
                membership: PreviewMembership::None,
                via: vec!["other.org".into()],
                space: false,
            })),
        },
    );

    // Move to Reason, type reason, Enter advances to Ask to join, Enter sends Knock.
    app.on_event(key(KeyCode::BackTab));
    type_text(&mut app, "I love oolong");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Knock { target, reason: Some(r), .. }]
            if target == "#club:other.org" && r == "I love oolong"
    ));

    let knock_req = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Knocked {
            request: knock_req,
            result: Ok("!club:other.org".into()),
        },
    );
    assert!(app.modal.is_none());

    // Pending knock appears in sidebar and blocks member-only actions cleanly.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!club:other.org", "Tea Club", RoomCategory::Knock),
    ]));
    assert_eq!(app.room().map(|r| r.id.as_str()), Some("!club:other.org"));
    assert_eq!(app.room().map(|r| r.kind), Some(RoomKind::Knock));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Pending knocks");
    find(&text, "asked to join this room");
    find(&text, "Withdraw");
    app.after_a_pause();

    // Trying to invite / toggle favourite / open search on pending knock is refused.
    app.open_new(Stage::Invite);
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.as_ref().map(|t| t.0.as_str()),
        Some("Wait for your join request to be accepted first")
    );
    app.manage_click(Click::Favourite);
    assert!(sent(&mut commands).is_empty());

    // Palette labels Leave as "Withdraw join request for Tea Club…" and Room info uses Withdraw confirm.
    app.on_event(ctrl('p'));
    let pal_text = screen(&mut app, &mut terminal);
    assert!(
        !pal_text.contains("Decline the invitation"),
        "unexpected Invite copy in palette:\n{pal_text}"
    );
    app.on_event(key(KeyCode::Esc));

    app.on_event(key(KeyCode::F(4)));
    sent(&mut commands);
    app.on_event(key(KeyCode::Enter)); // first Enter on Leave -> "Withdraw request" confirm
    assert!(screen(&mut app, &mut terminal).contains("Enter again to withdraw"));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    sent(&mut commands);

    // The timeline's Withdraw pill asks there too (`crate::app::again` has what answers it).
    all_commands(&mut commands);
    app.perform(Action::WithdrawKnock);
    assert!(screen(&mut app, &mut terminal).contains("Enter again to withdraw"));
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::Info { room_id })] if room_id == "!club:other.org"
    ));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // Accepting our knock server-side promotes the room and triggers timeline load.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!club:other.org", "Tea Club", RoomCategory::Room),
    ]));
    assert_eq!(app.room().map(|r| r.kind), Some(RoomKind::Room));
    let cmds = all_commands(&mut commands);
    assert!(
        cmds.iter().any(
            |c| matches!(c, MatrixCmd::OpenRoom { room_id, .. } if room_id == "!club:other.org")
        )
    );
    assert!(
        cmds.iter().any(
            |c| matches!(c, MatrixCmd::FetchMembers { room_id } if room_id == "!club:other.org")
        )
    );
}

#[test]
fn link_opens_preview_and_membership_variants() {
    use crate::manage::PreviewButton;
    use crate::matrix::{PreviewJoinRule, PreviewMembership, RoomPreview};

    let (mut app, _terminal, mut commands) = connected();
    all_commands(&mut commands);
    assert!(app.try_open_matrix_link("https://matrix.to/#/#club:other.org"));
    assert!(matches!(
        &app.modal,
        Some(Modal::New(p))
            if p.stage == Stage::Preview
                && p.preview_loading
                && !p.preview_from_browse
                && p.preview_target == "#club:other.org"
    ));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Preview { target, via, .. }]
            if target == "#club:other.org" && via.is_empty()
    ));

    let mut base_preview = RoomPreview {
        room_id: "!club:other.org".into(),
        canonical_alias: Some("#club:other.org".into()),
        name: Some("Tea Club".into()),
        topic: None,
        avatar: None,
        joined_members: 4,
        join_rule: PreviewJoinRule::Knock,
        encrypted: Some(true),
        world_readable: false,
        membership: PreviewMembership::None,
        via: vec![],
        space: false,
    };

    let cases = [
        (
            PreviewMembership::Joined,
            vec![PreviewButton::Open, PreviewButton::Cancel],
        ),
        (
            PreviewMembership::Invited,
            vec![PreviewButton::Accept, PreviewButton::Cancel],
        ),
        (
            PreviewMembership::Knocked,
            vec![PreviewButton::Withdraw, PreviewButton::Cancel],
        ),
        (PreviewMembership::Banned, vec![PreviewButton::Cancel]),
    ];
    for (membership, expected) in cases {
        assert!(app.try_open_matrix_link("matrix:r/club:other.org"));
        sent(&mut commands);
        let req = app.manage.requests;
        let mut p = base_preview.clone();
        p.membership = membership;
        answer(
            &mut app,
            ManageEvent::Preview {
                request: req,
                result: Ok(Box::new(p)),
            },
        );
        let Some(Modal::New(popup)) = &app.modal else {
            panic!("expected Preview modal for {membership:?}");
        };
        assert_eq!(popup.preview_buttons(), expected);
    }

    // PreviewButton::Open on an already-known local room switches straight to it without re-joining.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary("!club:other.org", "Tea Club", RoomCategory::Room),
    ]));
    app.open_room(0);
    all_commands(&mut commands);
    assert!(app.try_open_matrix_link("https://matrix.to/#/#club:other.org"));
    sent(&mut commands);
    let req = app.manage.requests;
    base_preview.membership = PreviewMembership::Joined;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req,
            result: Ok(Box::new(base_preview)),
        },
    );
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.room().map(|r| r.id.as_str()), Some("!club:other.org"));
    assert!(sent(&mut commands).is_empty());

    // Preview failure still allows falling back to Join / Ask to join / Cancel.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21broken:other.org"));
    sent(&mut commands);
    let req = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::Preview {
            request: req,
            result: Err("unreachable".into()),
        },
    );
    let Some(Modal::New(popup)) = &app.modal else {
        panic!("expected fallback Preview modal");
    };
    assert_eq!(
        popup.preview_buttons(),
        vec![
            PreviewButton::Join,
            PreviewButton::Knock,
            PreviewButton::Cancel
        ]
    );
}

#[test]
fn wheel_in_browse_respects_busy() {
    use crate::matrix::PublicRoom;

    let (mut app, _terminal, mut commands) = connected();
    let _ = all_commands(&mut commands);
    app.open_new_with(Stage::Browse, |_| {});
    let g = match all_commands(&mut commands).as_slice() {
        [MatrixCmd::SearchDirectory { generation, .. }] => *generation,
        other => panic!("expected SearchDirectory, got {other:?}"),
    };
    let rooms: Vec<PublicRoom> = (0..6)
        .map(|i| PublicRoom {
            room_id: format!("!r{i}:example.org"),
            name: Some(format!("Room {i}")),
            alias: None,
            topic: None,
            avatar: None,
            joined_members: 1,
            world_readable: false,
            knock: false,
            joined: false,
        })
        .collect();
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation: g,
        append: false,
        rooms,
        has_more: true,
    }));
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.dir_place.page = 3;
        popup.busy = Some("Joining…");
    }
    app.on_event(InputEvent::Scroll {
        column: 40,
        row: 12,
        lines: 6,
    });
    if let Some(Modal::New(popup)) = &app.modal {
        assert_eq!(
            popup.dir_place.scroll, 0,
            "busy browse popup must not scroll"
        );
        assert!(!popup.dir_loading_more);
    }
    assert!(
        all_commands(&mut commands).is_empty(),
        "busy browse popup must not request DirectoryNextPage"
    );

    // Once no longer busy, wheel scrolling near the end scrolls and loads the next page.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.busy = None;
    }
    app.on_event(InputEvent::Scroll {
        column: 40,
        row: 12,
        lines: 6,
    });
    assert!(matches!(
        all_commands(&mut commands).as_slice(),
        [MatrixCmd::DirectoryNextPage { generation }] if *generation == g
    ));
}

/// A phone on its side has no row for the button of a new room while the name has the focus. A swipe
/// brings it into sight, and there it stays as it is pressed and refused. The name comes back with
/// another swipe, or as something is typed.
#[test]
fn a_swipe_brings_the_button_of_a_new_room_into_sight() {
    const CREATE: HitId = HitId::Do(Action::Manage(Click::Submit));
    const NAME: HitId = HitId::Input(InputTarget::NewField(NewPopup::NAME));
    const REASON: &str = "The server refused it.";
    let is_seen = |app: &App, hit| app.hits.rect_of(hit).is_some();
    let mut out_of_sight = 0;
    for height in 7..=16 {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(100, height)).unwrap();
        let swipe = |app: &mut App, terminal: &mut Terminal<TestBackend>, lines| {
            for _ in 0..NewPopup::BUTTON {
                let (column, row) = (50, height / 2);
                app.on_event(InputEvent::Scroll { column, row, lines });
            }
            screen(app, terminal)
        };
        app.perform(Action::Manage(Click::Stage(Stage::Create)));
        type_text(&mut app, "Rat plans");
        for refused in [false, true] {
            let text = screen(&mut app, &mut terminal);
            assert!(is_seen(&app, NAME), "{height} rows:\n{text}");
            assert_eq!(text.contains(REASON), refused, "{text}");
            if !is_seen(&app, CREATE) {
                out_of_sight += 1;
                let text = swipe(&mut app, &mut terminal, 1);
                assert!(is_seen(&app, CREATE), "{height} rows:\n{text}");
            }
            click_on(&mut app, &mut terminal, " Create room ");
            let asked = sent(&mut commands);
            assert!(matches!(asked.as_slice(), [ManageCmd::Create { .. }]));
            screen(&mut app, &mut terminal);
            answer_opened(&mut app, Err(REASON.into()));
            let text = screen(&mut app, &mut terminal);
            find(&text, REASON);
            assert!(is_seen(&app, CREATE), "{height} rows:\n{text}");
            // Back to the name, to write another one.
            swipe(&mut app, &mut terminal, -1);
            click_on(&mut app, &mut terminal, "Rat plans");
            assert_eq!(new_popup(&app).focus, NewPopup::NAME);
        }
        swipe(&mut app, &mut terminal, 1);
        type_text(&mut app, "s");
        let text = screen(&mut app, &mut terminal);
        assert!(is_seen(&app, NAME), "{height} rows:\n{text}");
    }
    assert!(out_of_sight > 1, "no window was low enough");
}
