//! The archive: its question, how far it is, giving it up, a file that the browser downloads, and
//! what may not run beside it.

use super::*;
use crate::action::Action;
use crate::app::collect::tests::{
    app, archive_stage, asked, flat, key, screen, to_beta, with_command,
};
use crate::input::KeyCode;
use crate::matrix::CollectEvent;

#[test]
fn the_archive_asks_first_and_warns_that_it_is_text_only() {
    let (mut app, mut commands) = app();
    app.perform(Action::ArchiveRoom);
    assert!(*archive_stage(&app) == ArchiveStage::Asking);
    // Nothing is asked of the worker before the user says so.
    assert!(asked(&mut commands).is_empty());
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("Archive Alpha Plans"), "{shown}");
    for row in [
        "What is loaded now",
        "The last 7 days",
        "The last 30 days",
        "As far back as it goes, at most 5,000 messages",
    ] {
        assert!(shown.contains(row), "{row} in {shown}");
    }
    assert!(shown.contains("Text only"), "{shown}");
    assert!(shown.contains("not included"), "{shown}");
    assert!(shown.contains("/tmp/matrix-rat-never-written"), "{shown}");
    assert!(shown.contains("never overwritten"), "{shown}");

    // Esc: nothing happened.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn enter_starts_the_archive_of_the_chosen_stretch_and_shows_how_far_it_is() {
    let (mut app, mut commands) = app();
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    let sent = commands.try_recv().unwrap();
    assert_eq!(
        sent.describe(),
        "Collect(Archive(request 1, !a:example.org, Days(7)))"
    );
    assert!(
        matches!(
            &sent,
            MatrixCmd::Collect(CollectCmd::Archive {
                to: SaveTo::Dir(dir),
                ..
            }) if dir == &app.download_dir()
        ),
        "terminal archive must target download_dir, got {}",
        sent.describe()
    );
    assert!(asked(&mut commands).is_empty());
    // A second Enter starts nothing more.
    app.on_event(key(KeyCode::Enter));
    assert!(asked(&mut commands).is_empty());

    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Progress {
            request: 1,
            loaded: 300,
        },
    ));
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("300"), "{shown}");
    assert!(shown.contains("Esc"), "{shown}");

    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 1,
            result: Ok(Archived {
                saved: Saved::Path(
                    "/tmp/matrix-rat-never-written/Alpha-Plans-2026-11-20.md".into(),
                ),
                messages: 280,
                cut: Some(Cut::Limit),
            }),
        },
    ));
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("280 messages"), "{shown}");
    assert!(shown.contains("Alpha-Plans-2026-11-20.md"), "{shown}");
    assert!(shown.contains("the room has more"), "{shown}");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
}

#[test]
fn esc_gives_a_running_archive_up_and_a_late_answer_is_dropped() {
    let (mut app, mut commands) = app();
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(
        asked(&mut commands),
        [
            "Collect(Archive(request 1, !a:example.org, Loaded))",
            "Collect(Cancel)"
        ]
    );
    app.toast = None;
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 1,
            result: Err("late".into()),
        },
    ));
    assert!(app.toast.is_none());
}

#[test]
fn a_file_that_was_written_before_the_archive_was_given_up_is_still_told() {
    let (mut app, _commands) = app();
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.toast.clone().unwrap().0, "The archive was given up");
    // The worker had published the file already: it is there, so its place is said.
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 1,
            result: Ok(Archived {
                saved: Saved::Path("/tmp/matrix-rat-never-written/Alpha.md".into()),
                messages: 4,
                cut: None,
            }),
        },
    ));
    assert_eq!(
        app.toast.clone().unwrap().0,
        "Archived 4 messages to /tmp/matrix-rat-never-written/Alpha.md"
    );
    assert!(app.modal.is_none());
}

#[test]
fn what_is_loaded_is_offered_for_the_open_room_only_and_says_how_much_that_is() {
    let (mut app, mut commands) = app();
    app.rooms[0].messages = vec![
        crate::model::Message::default(),
        crate::model::Message {
            kind: MsgKind::ReadMarker,
            ..Default::default()
        },
        crate::model::Message::default(),
    ];
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    let sent = commands.try_recv().unwrap();
    assert!(
        matches!(
            sent,
            MatrixCmd::Collect(CollectCmd::Archive {
                span: Span::Loaded,
                ..
            })
        ),
        "{}",
        sent.describe()
    );
    app.on_event(key(KeyCode::Esc));

    // A room that is not on screen has nothing "loaded now" to see.
    to_beta(&mut app);
    app.perform(Action::ArchiveRoom);
    let shown = flat(&screen(&mut app));
    assert!(!shown.contains("What is loaded now"), "{shown}");
    assert!(shown.contains("● The last 7 days"), "{shown}");
    for _ in 0..5 {
        app.on_event(key(KeyCode::Down));
    }
    let Some(Modal::Collect(Popup::Archive(popup))) = &app.modal else {
        panic!("no archive popup");
    };
    assert!(popup.span() == Span::Everything);
}

#[test]
fn while_an_archive_runs_without_its_popup_nothing_else_is_collected() {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    asked(&mut commands);
    // Another popup took its place; the worker is still at it.
    app.modal = None;
    to_beta(&mut app);
    for action in [Action::CatchUp, Action::ArchiveRoom] {
        app.toast = None;
        app.perform(action);
        assert!(app.modal.is_none());
        assert!(app.toast.clone().unwrap().0.contains("still being written"));
    }
    // Nothing reached the worker, which would have ended the archive for it.
    assert!(asked(&mut commands).is_empty());
    // No request was counted for what did not start.
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 1,
            result: Err("no space".into()),
        },
    ));
    assert!(app.toast.clone().unwrap().0.contains("no space"));
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        asked(&mut commands),
        ["Collect(Archive(request 2, !b:example.org, Days(7)))"]
    );
}

#[test]
fn an_archive_whose_popup_made_way_still_tells_its_end_and_a_failure_is_shown() {
    let (mut app, _commands) = app();
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    app.modal = None;
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 1,
            result: Ok(Archived {
                saved: Saved::Path("/tmp/matrix-rat-never-written/Alpha.md".into()),
                messages: 1,
                cut: None,
            }),
        },
    ));
    let toast = app.toast.clone().unwrap().0;
    assert_eq!(
        toast,
        "Archived 1 message to /tmp/matrix-rat-never-written/Alpha.md"
    );

    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 2,
            result: Err("could not write the file: no space".into()),
        },
    ));
    assert!(matches!(archive_stage(&app), ArchiveStage::Failed(_)));
    assert!(flat(&screen(&mut app)).contains("no space"));
}

#[test]
fn the_archive_is_of_the_room_under_the_cursor_in_the_room_list() {
    let (mut app, mut commands) = app();
    to_beta(&mut app);
    let target = app.rooms[app.cursor_room().unwrap()].id.clone();
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        asked(&mut commands),
        [format!("Collect(Archive(request 1, {target}, Days(7)))")]
    );
}

#[test]
fn browser_archives_into_memory_and_emits_a_download() {
    let (mut app, mut commands) = app();
    app.set_platform(crate::platform::Platform::Browser);

    app.perform(Action::ArchiveRoom);
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("Downloaded as Markdown"), "{shown}");
    assert!(shown.contains("Download archive"), "{shown}");
    assert!(!shown.contains("readable only by you"), "{shown}");
    // Browser download names include local HHMM (`<room>-<YYYY-MM-DD>-<HHMM>.md`),
    // whereas terminal archives keep `<room>-<YYYY-MM-DD>.md` (with ` (1)` dedup).
    let browser_name = match &app.modal {
        Some(Modal::Collect(Popup::Archive(p))) => p.file_name.clone(),
        other => panic!("expected archive popup, got {other:?}"),
    };
    assert!(
        browser_name.starts_with("Alpha-Plans-")
            && browser_name.ends_with(".md")
            && browser_name.len() == "Alpha-Plans-2026-11-28-1405.md".len(),
        "browser archive name must include -HHMM: {browser_name}"
    );
    let (mut term_app, _) = self::app();
    term_app.perform(Action::ArchiveRoom);
    let term_name = match &term_app.modal {
        Some(Modal::Collect(Popup::Archive(p))) => p.file_name.clone(),
        other => panic!("expected terminal archive popup, got {other:?}"),
    };
    assert!(
        term_name.starts_with("Alpha-Plans-")
            && term_name.ends_with(".md")
            && term_name.len() == "Alpha-Plans-2026-11-28.md".len(),
        "terminal archive name must keep YYYY-MM-DD: {term_name}"
    );

    // Dialog's exact file_name goes to the worker (single source of truth even if
    // the clock ticks across a minute boundary before Enter is pressed).
    let dialog_file_name = "Alpha-Plans-2026-11-29-1405.md";
    if let Some(Modal::Collect(Popup::Archive(p))) = &mut app.modal {
        p.file_name = dialog_file_name.into();
    }
    app.on_event(key(KeyCode::Enter));
    let sent = commands.try_recv().unwrap();
    assert!(
        matches!(
            &sent,
            MatrixCmd::Collect(CollectCmd::Archive {
                request: 1,
                to: SaveTo::Download,
                file_name,
                ..
            }) if file_name == dialog_file_name
        ),
        "{}",
        sent.describe()
    );
    let running = flat(&screen(&mut app));
    assert!(
        running.contains("download starts when they are all there"),
        "{running}"
    );

    let markdown = b"# Alpha\n\nhello\n".to_vec();
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 1,
            result: Ok(Archived {
                saved: Saved::Bytes {
                    name: "../Alpha-2026-11-28.md".into(),
                    mime: "text/markdown".into(),
                    data: markdown.clone().into(),
                },
                messages: 2,
                cut: Some(Cut::Size),
            }),
        },
    ));
    assert_eq!(
        app.take_os_requests(),
        [OsRequest::Download {
            name: "Alpha-2026-11-28.md".into(),
            mime: "text/markdown".into(),
            content: markdown.clone().into(),
        }]
    );
    let done = flat(&screen(&mut app));
    assert!(
        done.contains("Archived 2 messages") && done.contains("Alpha-2026-11-28.md"),
        "{done}"
    );
    // Cut by its size: said so, and not as the limit on events.
    assert!(
        done.contains(
            "Not complete: an archive in the browser holds at most 100 MB; these are the \
             newest."
        ),
        "{done}"
    );
    assert!(!done.contains("One archive takes"), "{done}");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());

    // Popup made way while running: still starts the download and shows a toast.
    app.perform(Action::ArchiveRoom);
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    let _ = commands.try_recv();
    app.modal = None;
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 2,
            result: Ok(Archived {
                saved: Saved::Bytes {
                    name: "Alpha-2026-11-28.md".into(),
                    mime: "text/markdown".into(),
                    data: markdown.clone().into(),
                },
                messages: 1,
                cut: None,
            }),
        },
    ));
    assert_eq!(
        app.take_os_requests(),
        [OsRequest::Download {
            name: "Alpha-2026-11-28.md".into(),
            mime: "text/markdown".into(),
            content: markdown.clone().into(),
        }]
    );
    assert_eq!(
        app.toast.clone().unwrap().0,
        "Archived 1 message — downloading Alpha-2026-11-28.md"
    );

    // Esc gives up a running archive: late bytes are dropped without starting a download.
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    let _ = commands.try_recv();
    app.on_event(key(KeyCode::Esc));
    let _ = commands.try_recv();
    app.toast = None;
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 3,
            result: Ok(Archived {
                saved: Saved::Bytes {
                    name: "Alpha-2026-11-28.md".into(),
                    mime: "text/markdown".into(),
                    data: markdown.clone().into(),
                },
                messages: 1,
                cut: None,
            }),
        },
    ));
    assert!(app.take_os_requests().is_empty());
    assert!(app.toast.is_none());

    // Logging out while an archive is running closes its popup and drops its late
    // bytes too.
    app.perform(Action::ArchiveRoom);
    app.on_event(key(KeyCode::Enter));
    let _ = commands.try_recv();
    app.reset_session();
    assert!(app.modal.is_none());
    let _ = app.take_os_requests();
    app.toast = None;
    app.on_matrix(crate::matrix::MatrixEvent::Collect(
        CollectEvent::Archived {
            request: 4,
            result: Ok(Archived {
                saved: Saved::Bytes {
                    name: "Alpha-2026-11-28.md".into(),
                    mime: "text/markdown".into(),
                    data: markdown.into(),
                },
                messages: 1,
                cut: None,
            }),
        },
    ));
    assert!(app.take_os_requests().is_empty());
    assert!(app.toast.is_none());
}
