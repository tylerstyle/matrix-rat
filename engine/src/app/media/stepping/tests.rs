use super::MAX_DIG;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    VIEWER_DELETED, VIEWER_DIG_NEWER_PAUSED, VIEWER_DIG_PAUSED, VIEWER_LOAD_FAILED,
    VIEWER_LOAD_NEWER_FAILED, VIEWER_LOOKING, VIEWER_LOOKING_NEWER, VIEWER_NO_NEWER,
    VIEWER_NO_NEWER_LOADED, VIEWER_NO_OLDER, VIEWER_RESET_DIG, VIEWER_RESET_NEWER_DIG,
};
use crate::app::App;
use crate::app::media::ViewerNav;
use crate::app::media::tests::{
    app_with, click, count_paginates, fetches, frame, key, named_image, picture, saved_files,
    screen, take_redacts, text, viewer_toast,
};
#[cfg(not(target_family = "wasm"))]
use crate::images::Graphics;
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{Attachment, ItemRef, MediaKind, MsgKind, Room, RoomKind};

fn media_file(key: &str, name: &str, kind: MediaKind) -> Attachment {
    Attachment {
        key: key.to_owned(),
        name: name.to_owned(),
        size: Some(4_096),
        kind,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            matrix_sdk::ruma::OwnedMxcUri::from(key),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    }
}

#[test]
fn timeline_viewer_steps_through_pictures_only_saves_current_and_esc_returns_to_chat() {
    let mut sticker_info = named_image("mxc://example.org/stick", "wave.png");
    sticker_info.sticker = true;

    let mut video = text("3", "🎞  clip.mp4");
    video.file = Some(media_file(
        "mxc://example.org/vid",
        "clip.mp4",
        MediaKind::Video,
    ));
    video.image = Some(named_image("mxc://example.org/vposter", "poster.jpg"));

    let mut doc = text("5", "📎 report.pdf");
    doc.file = Some(media_file(
        "mxc://example.org/doc",
        "report.pdf",
        MediaKind::File,
    ));

    let mut audio = text("6", "🔊 tune.ogg");
    audio.file = Some(media_file(
        "mxc://example.org/aud",
        "tune.ogg",
        MediaKind::Audio,
    ));

    let mut voice = text("7", "🎤 voice.ogg");
    voice.file = Some(media_file(
        "mxc://example.org/vox",
        "voice.ogg",
        MediaKind::Voice,
    ));

    let mut redacted = picture("8", named_image("mxc://example.org/red", "gone.png"));
    redacted.kind = MsgKind::Redacted;

    let mut undecryptable = picture("9", named_image("mxc://example.org/und", "lock.png"));
    undecryptable.kind = MsgKind::Undecryptable;

    let messages = vec![
        text("0", "hello"),
        picture("1", named_image("mxc://example.org/p1", "first.png")),
        picture("2", sticker_info),
        video,
        picture("4", named_image("mxc://example.org/p2", "second.jpg")),
        doc,
        audio,
        voice,
        redacted,
        undecryptable,
        picture("10", named_image("mxc://example.org/p3", "third.png")),
    ];
    let (mut app, mut terminal, mut commands) = app_with(Graphics::halfblocks(), messages);
    app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
    let _ = fetches(&mut commands);

    // Open middle picture (index 4: "second.jpg") -> 2/3, Esc returns to chat (not gallery).
    assert!(app.open_image(4));
    assert!(app.images.viewer_open());
    assert!(app.gallery_behind.is_none());
    assert_eq!(app.timeline.selected, Some(4));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 2,
            of: 3,
            older: true,
            newer: true,
            video: false,
            from_gallery: false,
        })
    );
    frame(&mut app, &mut terminal);
    let shown = screen(&terminal);
    assert!(shown.contains("2/3 · second.jpg"), "{shown}");
    assert!(shown.contains("Esc close"), "{shown}");
    assert!(!shown.contains("Esc back"), "{shown}");
    assert!(!shown.contains("▶ Play"), "{shown}");

    // Save on second.jpg saves second.jpg.
    app.on_event(key(KeyCode::Char('s')));
    assert_eq!(
        saved_files(&mut commands),
        vec![(
            "mxc://example.org/p2".to_owned(),
            "second.jpg".to_owned(),
            false
        )]
    );

    // Left / ← steps to OLDER picture (first.png, index 1, skipping video and sticker!).
    app.on_event(key(KeyCode::Left));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 1,
            of: 3,
            older: false,
            newer: true,
            video: false,
            from_gallery: false,
        })
    );
    // Save on first.png saves first.png.
    app.on_event(key(KeyCode::Char('s')));
    assert_eq!(
        saved_files(&mut commands),
        vec![(
            "mxc://example.org/p1".to_owned(),
            "first.png".to_owned(),
            false
        )]
    );
    // Stepping left at the oldest picture stays and shows the boundary toast.
    app.on_event(key(KeyCode::Left));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(viewer_toast(&app), "No older pictures");

    // Right / → (and vim `l`, browser swipe `ShellCommand::ViewerStep(false)`) step NEWER.
    app.on_event(key(KeyCode::Char('l')));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    assert_eq!(app.timeline.selected, Some(4));
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
        false,
    )));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p3")
    );
    assert_eq!(app.timeline.selected, Some(10));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 3,
            of: 3,
            older: true,
            newer: false,
            video: false,
            from_gallery: false,
        })
    );
    app.on_event(key(KeyCode::Char('s')));
    assert_eq!(
        saved_files(&mut commands),
        vec![(
            "mxc://example.org/p3".to_owned(),
            "third.png".to_owned(),
            false
        )]
    );
    // Stepping right at the newest picture stays and shows the boundary toast.
    app.on_event(key(KeyCode::Right));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p3")
    );
    assert_eq!(viewer_toast(&app), "This is the newest picture");

    // On-screen side click (`‹` = older) steps back to second.jpg (index 4).
    frame(&mut app, &mut terminal);
    assert_eq!(
        app.hits.at(2, 15),
        Some(crate::ui::hit::HitId::ViewerStep(true))
    );
    assert_eq!(
        app.hits.at(77, 15),
        Some(crate::ui::hit::HitId::ViewerStep(false))
    );
    app.on_event(click(2, 15));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    assert_eq!(app.timeline.selected, Some(4));

    // Privacy: Debug of App with TimelineViewer active never exposes room/event/url/filename.
    let dbg = format!("{app:?}");
    for secret in ["!a", "$ev4", "mxc://example.org/p2", "second.jpg"] {
        assert!(!dbg.contains(secret), "leaked {secret} in {dbg}");
    }

    // Esc closes viewer straight back to chat (never opens Gallery!), with last shown selected.
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    assert!(app.modal.is_none());
    assert!(app.gallery_behind.is_none());
    assert_eq!(app.timeline.selected, Some(4));

    // Opening a sticker directly opens standalone with no stepping arrows or nav.
    assert!(app.open_image(2));
    assert!(app.images.viewer_open());
    assert_eq!(app.viewer_nav(), None);
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
}

#[test]
fn timeline_viewer_inside_thread_steps_only_through_that_threads_pictures() {
    let (mut app, mut terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![
            picture("r1", named_image("mxc://example.org/room1", "room-old.png")),
            text("root", "thread starter"),
            picture("r2", named_image("mxc://example.org/room2", "room-new.png")),
        ],
    );
    // Open thread on message 1 ("$evroot").
    app.open_thread(1);
    assert!(app.thread_open());
    let generation = app.generation;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            text("root", "thread starter"),
            picture("t1", named_image("mxc://example.org/th1", "thread-1.png")),
            {
                let mut v = text("tv", "🎞  thread-clip.mp4");
                v.file = Some(media_file(
                    "mxc://example.org/thvid",
                    "thread-clip.mp4",
                    MediaKind::Video,
                ));
                v
            },
            picture("t2", named_image("mxc://example.org/th2", "thread-2.png")),
        ],
        reached_start: true,
        detached: None,
    });
    let _ = fetches(&mut commands);

    // Open newest thread picture (index 3: thread-2.png).
    assert!(app.open_image(3));
    assert_eq!(app.timeline.selected, Some(3));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 2,
            of: 2,
            older: true,
            newer: false,
            video: false,
            from_gallery: false,
        })
    );
    // Step older -> thread-1.png (index 1, skipping thread video).
    app.on_event(key(KeyCode::Left));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/th1")
    );
    assert_eq!(app.timeline.selected, Some(1));
    // Another Left stays at thread-1.png — NEVER jumps into main room's room-old.png!
    app.on_event(key(KeyCode::Left));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/th1")
    );
    assert_eq!(viewer_toast(&app), "No older pictures");

    // Step newer -> thread-2.png; another Right NEVER jumps to room-new.png!
    app.on_event(key(KeyCode::Right));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/th2")
    );
    assert_eq!(app.timeline.selected, Some(3));
    app.on_event(key(KeyCode::Right));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/th2")
    );
    assert_eq!(viewer_toast(&app), "This is the newest picture");
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("2/2 · thread-2.png"));

    // Step back to thread-1.png, then Esc returns straight to the open thread with
    // thread-1.png (index 1) selected!
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    assert!(app.thread_open());
    assert!(app.modal.is_none());
    assert_eq!(app.timeline.selected, Some(1));
}

#[test]
fn timeline_viewer_handles_live_updates_redaction_edits_and_room_switch_safely() {
    let (mut app, _terminal, _commands) = app_with(
        Graphics::halfblocks(),
        vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            picture("p2", named_image("mxc://example.org/p2", "two.png")),
        ],
    );
    app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
    let generation = app.generation;

    assert!(app.open_image(1));
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.newer)),
        Some((2, 2, false))
    );

    // 1. New picture arrives while viewer is open -> counter grows and → becomes enabled.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            picture("p2", named_image("mxc://example.org/p2", "two.png")),
            picture("p3", named_image("mxc://example.org/p3", "three.png")),
        ],
        reached_start: true,
        detached: None,
    });
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.newer)),
        Some((2, 3, true))
    );
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );

    // 2. Current picture is edited in-place -> viewer reloads with updated media/name.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            picture(
                "p2",
                named_image("mxc://example.org/p2-v2", "two-edited.png"),
            ),
            picture("p3", named_image("mxc://example.org/p3", "three.png")),
        ],
        reached_start: true,
        detached: None,
    });
    assert_eq!(
        app.images
            .viewer_info()
            .map(|i| (i.key.as_str(), i.name.as_str())),
        Some(("mxc://example.org/p2-v2", "two-edited.png"))
    );

    // 3. Current picture (p2) is redacted in place -> moves cleanly to older neighbor (p1)
    //    and moves timeline selection to p1 (index 0) with toast.
    let mut redacted_p2 = text("p2", "Message deleted");
    redacted_p2.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            redacted_p2.clone(),
            picture("p3", named_image("mxc://example.org/p3", "three.png")),
        ],
        reached_start: true,
        detached: None,
    });
    assert!(app.images.viewer_open());
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));
    assert_eq!(viewer_toast(&app), "That message was deleted or changed");

    // 4. Oldest picture (p1) is redacted in place -> moves to newer neighbor (p3, index 2);
    //    now 1 picture left at room start (no nav arrows).
    let mut redacted_p1 = text("p1", "Message deleted");
    redacted_p1.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            redacted_p1.clone(),
            redacted_p2.clone(),
            picture("p3", named_image("mxc://example.org/p3", "three.png")),
        ],
        reached_start: true,
        detached: None,
    });
    assert!(app.images.viewer_open());
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p3")
    );
    assert_eq!(app.timeline.selected, Some(2));
    assert_eq!(app.viewer_nav(), None);

    // 5. Last picture (p3) is redacted in place -> viewer closes cleanly with toast.
    let mut redacted_p3 = text("p3", "Message deleted");
    redacted_p3.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![redacted_p1, redacted_p2, redacted_p3],
        reached_start: true,
        detached: None,
    });
    assert!(!app.images.viewer_open());
    assert_eq!(viewer_toast(&app), "That message was deleted or changed");

    // 6. Switching rooms while timeline viewer is open closes it cleanly.
    app.rooms[0].messages = vec![
        picture("p1", named_image("mxc://example.org/p1", "one.png")),
        picture("p2", named_image("mxc://example.org/p2", "two.png")),
    ];
    assert!(app.open_image(0));
    assert!(app.images.viewer_open());
    app.open_room(1);
    assert!(!app.images.viewer_open());
    assert!(app.timeline_viewer.is_none());
}

#[test]
fn timeline_viewer_pages_back_on_demand_at_oldest_loaded_picture_and_stops_at_start() {
    let (mut app, mut terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![
            picture("p2", named_image("mxc://example.org/p2", "second.png")),
            picture("p3", named_image("mxc://example.org/p3", "third.png")),
        ],
    );
    app.timeline.reached_start = false;
    let generation = app.generation;
    let _ = count_paginates(&mut commands);

    // Open oldest currently loaded picture (p2, index 0): `‹` stays LIVE while !reached_start!
    assert!(app.open_image(0));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 1,
            of: 2,
            older: true,
            newer: true,
            video: false,
            from_gallery: false,
        })
    );

    // Pressing `←` at oldest loaded picture asks worker for older history and shows looking state.
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    assert!(app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_LOOKING);
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains(VIEWER_LOOKING));
    // Even after the toast expires, the ongoing pagination keeps showing the notice.
    app.toast = None;
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains(VIEWER_LOOKING));

    // The first page brings only text -> viewer automatically digs another page!
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            text("t0", "chat only"),
            picture("p2", named_image("mxc://example.org/p2", "second.png")),
            picture("p3", named_image("mxc://example.org/p3", "third.png")),
        ],
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    assert_eq!(count_paginates(&mut commands), 1);
    assert!(app.viewer_loading_older());

    // The second page brings an older picture (p1) -> viewer steps straight into p1, moves
    // selection to p1 (index 0), and clears the loading state!
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            picture("p1", named_image("mxc://example.org/p1", "first.png")),
            text("t0", "chat only"),
            picture("p2", named_image("mxc://example.org/p2", "second.png")),
            picture("p3", named_image("mxc://example.org/p3", "third.png")),
        ],
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    assert_eq!(count_paginates(&mut commands), 0);
    assert!(!app.viewer_loading_older());
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older)),
        Some((1, 3, true))
    );

    // Exhausting MAX_DIG text-only pages pauses digging without looping forever.
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    for round in 1..MAX_DIG {
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
        assert_eq!(
            count_paginates(&mut commands),
            1,
            "expected paginate on round {round}"
        );
        assert!(app.viewer_loading_older());
    }
    // Final round completes with no picture found -> pauses with clear hint.
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    assert_eq!(count_paginates(&mut commands), 0);
    assert!(!app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_DIG_PAUSED);

    // Pressing `←` again digs again; when room start is reached -> "No older pictures" and ‹ greys!
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert!(!app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((1, 3, false, true))
    );
}

#[test]
fn timeline_viewer_with_single_loaded_picture_pages_back_and_reports_ends() {
    let (mut app, mut terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![picture(
            "only",
            named_image("mxc://example.org/only", "solo.png"),
        )],
    );
    app.timeline.reached_start = false;
    let generation = app.generation;
    let _ = count_paginates(&mut commands);

    // Only 1 picture loaded, but !reached_start -> `‹` is live and swipe/keys try paging back!
    assert!(app.open_image(0));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 1,
            of: 1,
            older: true,
            newer: false,
            video: false,
            from_gallery: false,
        })
    );
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
        true,
    )));
    assert_eq!(count_paginates(&mut commands), 1);
    assert!(app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_LOOKING);

    // If room start is reached with no older picture -> says "No older pictures" and hides arrows.
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert!(!app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
    assert_eq!(app.viewer_nav(), None);
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("solo.png"));

    // Keys and swipe still report clear end toasts even with 1 picture at room start.
    app.toast = None;
    app.on_event(key(KeyCode::Left));
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
    app.on_event(key(KeyCode::Right));
    assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER);

    // Detached timeline (`!reached_end`) reports "in the loaded messages" on newest end.
    app.timeline.detached = true;
    app.timeline.reached_end = false;
    app.on_event(key(KeyCode::Right));
    assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER_LOADED);

    // When 1 loaded picture pages back and DOES find an older picture, it steps straight into it!
    app.timeline.detached = false;
    app.timeline.reached_start = false;
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            picture(
                "earlier",
                named_image("mxc://example.org/earlier", "old.png"),
            ),
            picture("only", named_image("mxc://example.org/only", "solo.png")),
        ],
        reached_start: true,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/earlier")
    );
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));

    // Stepping away clears the detached-newest end toast.
    app.on_event(key(KeyCode::Right));
    app.timeline.detached = true;
    app.timeline.reached_end = false;
    app.on_event(key(KeyCode::Right));
    assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER_LOADED);
    app.on_event(key(KeyCode::Left));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/earlier")
    );
    assert_eq!(viewer_toast(&app), "");
}

#[test]
fn timeline_viewer_survives_timeline_reset_without_false_deletion() {
    let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    p1.sent_at = Some(1_000);
    let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    p2.sent_at = Some(2_000);
    let mut p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
    p3.sent_at = Some(3_000);
    let mut p4 = picture("p4", named_image("mxc://example.org/p4", "four.png"));
    p4.sent_at = Some(4_000);
    p4.own = true;

    let (mut app, _terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![p1.clone(), p2.clone(), p3.clone()],
    );
    app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
    let generation = app.generation;
    let _ = fetches(&mut commands);

    assert!(app.open_image(1));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );

    // Gappy sync (`TimelineReset` + only newer messages [p3, p4]): p2 is NOT deleted!
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p3.clone(), p4.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.images.viewer_open());
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    assert_eq!(
        viewer_toast(&app),
        "",
        "reset must NOT emit a deletion toast"
    );
    assert_eq!(app.viewer_nav(), None);

    // Save still downloads p2's exact attachment!
    app.on_event(key(KeyCode::Char('s')));
    assert_eq!(
        saved_files(&mut commands),
        vec![(
            "mxc://example.org/p2".to_owned(),
            "two.png".to_owned(),
            false
        )]
    );
    // Palette disables timeline message actions (cannot accidentally delete p4!), while
    // keeping `viewer_saves` enabled for p2.
    let ctx = app.palette_context();
    assert!(!ctx.selection.has_selection);
    assert!(ctx.viewer_saves);

    // Stepping right picks the next newer picture by `sent_at` (p3 at 3000, NOT stale index!).
    app.on_event(key(KeyCode::Right));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p3")
    );
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));

    // Re-test detached stepping left: open p2, reset to [p3, p4], press ← -> paginates back
    // and steps to p1 once history reloads!
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(1));
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p3.clone(), p4.clone()],
        reached_start: false,
        detached: None,
    });
    let _ = count_paginates(&mut commands);
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1, p2, p3, p4],
        reached_start: true,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(0));
}

#[test]
fn reset_refill_and_empty_dig_restore_selection_invariant() {
    let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    p1.sent_at = Some(1_000);
    let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    p2.sent_at = Some(2_000);
    p2.own = true;
    let mut p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
    p3.sent_at = Some(3_000);
    let mut p4 = picture("p4", named_image("mxc://example.org/p4", "four.png"));
    p4.sent_at = Some(4_000);
    p4.own = true;

    // (a) Open own p2, reset to [p3, own p4] (selection shifts to p4), then refill
    //     [p1, p2, p3, p4] with no user step: selection MUST return to p2 (index 1)
    //     and palette Delete MUST redact $evp2, never $evp4!
    let (mut app, _terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![p1.clone(), p2.clone(), p3.clone()],
    );
    let generation = app.generation;
    assert!(app.open_image(1));
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p3.clone(), p4.clone()],
        reached_start: false,
        detached: None,
    });
    // While detached, selection moved to p4 (index 1), so palette greys message actions.
    assert_eq!(app.timeline.selected, Some(1));
    assert!(!app.palette_context().selection.has_selection);

    // Refill restores p2 into the timeline without any key pressed.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()],
        reached_start: true,
        detached: None,
    });
    assert_eq!(app.timeline.selected, Some(1));
    assert!(app.palette_context().selection.has_selection);
    app.perform(crate::action::Action::OpenPalette);
    for ch in "delete message".chars() {
        app.on_event(key(KeyCode::Char(ch)));
    }
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        take_redacts(&mut commands),
        vec![ItemRef::Event("$evp2".to_owned())]
    );

    // (b) Reset to [p3, own p4], then `←` dig brings back [p2, p3, p4] at room start
    //     (no older picture than p2): selection MUST return to p2 (index 0), not p4!
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![p2.clone(), p3.clone()]);
    let generation = app.generation;
    assert!(app.open_image(0));
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p3.clone(), p4.clone()],
        reached_start: false,
        detached: None,
    });
    let _ = count_paginates(&mut commands);
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p2, p3, p4],
        reached_start: true,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    // Even if selection were hypothetically forced elsewhere, palette_context refuses it.
    app.timeline.selected = Some(2);
    assert!(!app.palette_context().selection.has_selection);
}

#[test]
fn thread_root_standin_digs_before_crossing_gap_in_both_directions() {
    let root_pic = picture("root", named_image("mxc://example.org/root", "root.png"));
    let r_first = picture(
        "rfirst",
        named_image("mxc://example.org/rfirst", "reply-first.png"),
    );
    let r0 = picture("r0", named_image("mxc://example.org/r0", "reply0.png"));
    let r1 = picture("r1", named_image("mxc://example.org/r1", "reply1.png"));
    let r2 = picture("r2", named_image("mxc://example.org/r2", "reply2.png"));

    let count_in_thread_paginates = |commands: &mut UnboundedReceiver<MatrixCmd>| -> usize {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|cmd| {
                matches!(
                    cmd,
                    MatrixCmd::InThread { root, command }
                        if root == "$evroot"
                            && matches!(command.as_ref(), MatrixCmd::Paginate { .. })
                )
            })
            .count()
    };

    // (a) Stepping `←` from oldest loaded reply digs via InThread(Paginate) before
    //     crossing the unbridged stand-in gap, while counting the stand-in consistently.
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
    app.open_thread(0);
    assert!(app.thread_open());
    let generation = app.generation;
    let _ = count_in_thread_paginates(&mut commands);

    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    assert_eq!(app.messages().len(), 3);
    assert_eq!(app.messages()[0].id, "thread-root");

    // Open oldest loaded reply r1 (index 1): counter includes stand-in (2/3).
    assert!(app.open_image(1));
    assert_eq!(
        app.viewer_nav(),
        Some(ViewerNav {
            at: 2,
            of: 3,
            older: true,
            newer: true,
            video: false,
            from_gallery: false,
        })
    );

    app.on_event(key(KeyCode::Left));
    assert_eq!(count_in_thread_paginates(&mut commands), 1);
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/r1")
    );

    // Intermediate page brings r0 (still unbridged) -> steps to r0 (2/4).
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r0.clone(), r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/r0")
    );
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((2, 4, true, true))
    );

    // Final page reaches thread start -> NOW steps onto thread root (1/4).
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_in_thread_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![root_pic.clone(), r0.clone(), r1.clone(), r2.clone()],
        reached_start: true,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/root")
    );
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((1, 4, false, true))
    );
    app.on_event(key(KeyCode::Left));
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);

    // (b) Paginated{reached_start:true} arriving BEFORE its trailing Timeline diff in a
    //     thread MUST NOT prematurely jump onto the stand-in root and skip older replies!
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
    app.open_thread(0);
    let generation = app.generation;
    let _ = count_in_thread_paginates(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(1));
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_in_thread_paginates(&mut commands), 1);

    // Paginated arrives first — stand-in is STILL unbridged until Timeline arrives.
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/r1"),
        "must not jump onto unbridged root stand-in before the trailing Timeline diff"
    );
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);

    // Trailing Timeline delivers r0 and bridges the root -> steps straight to r0!
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![root_pic.clone(), r0.clone(), r1.clone(), r2.clone()],
        reached_start: true,
        detached: None,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/r0")
    );
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(viewer_toast(&app), "");

    // (c) Stepping `→` from the unbridged thread-root stand-in pages back to the start
    //     first and lands on the earliest reply rather than skipping unloaded replies,
    //     and the counter stays consistent across both states.
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
    app.open_thread(0);
    let generation = app.generation;
    let _ = count_in_thread_paginates(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(0));
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((1, 3, false, true))
    );

    // `→` digs via InThread(Paginate) instead of jumping over unloaded replies to r1.
    app.on_event(key(KeyCode::Right));
    assert_eq!(count_in_thread_paginates(&mut commands), 1);
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/root")
    );

    // Intermediate page adds r0 while still !reached_start: stays on root (1/4, never
    // drops backwards!) and requests the next page back.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r0.clone(), r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/root")
    );
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((1, 4, false, true))
    );
    assert_eq!(count_in_thread_paginates(&mut commands), 1);

    // Final page bridges the stand-in gap -> steps straight to earliest reply r_first (2/5)!
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![
            root_pic.clone(),
            r_first.clone(),
            r0.clone(),
            r1.clone(),
            r2.clone(),
        ],
        reached_start: true,
        detached: None,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/rfirst")
    );
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((2, 5, true, true))
    );
    assert_eq!(viewer_toast(&app), "");

    // (d) Deleted/changed fallback in a thread whose only other picture is the unbridged
    //     first message falls back onto the first message instead of closing the viewer.
    let (mut app, _terminal, _commands) = app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
    app.open_thread(0);
    let generation = app.generation;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r1.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(1));
    let mut redacted_r1 = text("r1", "Message deleted");
    redacted_r1.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![redacted_r1],
        reached_start: false,
        detached: None,
    });
    assert!(app.images.viewer_open());
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/root")
    );
    assert_eq!(app.timeline.selected, Some(0));

    // (e) Thread start reported by Paginated{reached_start:true} without ever delivering
    //     the root item in a Timeline still ends the `←` dig cleanly with "No older pictures".
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![root_pic]);
    app.open_thread(0);
    let generation = app.generation;
    let _ = count_in_thread_paginates(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(1));
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_in_thread_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/r1")
    );
    // Even if a trailing Timeline arrives with no root item and no older picture,
    // the viewer stays on r1 with "No older pictures" still reported.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![text("tr0", "older text reply"), r1, r2],
        reached_start: false,
        detached: None,
    });
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);
}

#[test]
fn thread_root_newer_dig_paginated_before_timeline_does_not_claim_newest() {
    let root_pic = picture("root", named_image("mxc://example.org/root", "root.png"));
    let r0 = picture("r0", named_image("mxc://example.org/r0", "reply0.png"));
    let r1 = picture("r1", named_image("mxc://example.org/r1", "reply1.png"));
    let r2 = picture("r2", named_image("mxc://example.org/r2", "reply2.png"));

    // (a) Newer reply pictures (r1, r2) already follow the unbridged root: when
    //     Paginated{reached_start:true} beats the bridging Timeline, keep showing
    //     "Looking for newer pictures…" (never claim "This is the newest picture"),
    //     and step straight to r0 once the bridging Timeline arrives.
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![root_pic.clone()]);
    app.open_thread(0);
    let generation = app.generation;
    let _ = count_paginates(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![r1.clone(), r2.clone()],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(0));
    app.on_event(key(KeyCode::Right));
    assert_eq!(count_paginates(&mut commands), 1);
    assert_eq!(viewer_toast(&app), VIEWER_LOOKING_NEWER);

    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/root")
    );
    assert_ne!(viewer_toast(&app), VIEWER_NO_NEWER);
    assert_eq!(viewer_toast(&app), VIEWER_LOOKING_NEWER);

    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![root_pic.clone(), r0, r1, r2],
        reached_start: true,
        detached: None,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/r0")
    );
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(viewer_toast(&app), "");

    // (b) When NO picture follows the root in loaded replies and the thread reaches
    //     start at live end, "This is the newest picture" IS reported.
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![root_pic]);
    app.open_thread(0);
    let generation = app.generation;
    let _ = count_paginates(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![text("tr1", "text-only reply")],
        reached_start: false,
        detached: None,
    });
    assert!(app.open_image(0));
    app.on_event(key(KeyCode::Right));
    assert_eq!(count_paginates(&mut commands), 1);
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(viewer_toast(&app), VIEWER_NO_NEWER);
}

#[test]
fn stepping_away_and_back_preserves_visible_scroll_and_reveals_offscreen() {
    let mut msgs = vec![picture(
        "b",
        named_image("mxc://example.org/b", "older.png"),
    )];
    // Push older picture B far off-screen while keeping newer picture A visible at scroll 0.
    for i in 0..35 {
        msgs.push(text(&format!("m{i}"), &format!("middle line {i}")));
    }
    let idx_a = msgs.len();
    msgs.push(picture(
        "a",
        named_image("mxc://example.org/a", "newer.png"),
    ));
    for i in 0..3 {
        msgs.push(text(&format!("t{i}"), &format!("trailing line {i}")));
    }
    let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), msgs);
    frame(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, 0);

    // Open visible A, step ← to off-screen B, render frames, step → back to A, press Esc:
    // intermediate steps do not scroll, and plain reveal on close is a no-op when A is
    // already in view, so live scroll (`0`) stays `0`!
    assert!(app.open_image(idx_a));
    frame(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Left));
    assert!(!app.timeline.reveal_selected);
    frame(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, 0);
    app.on_event(key(KeyCode::Right));
    frame(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Esc));
    assert!(app.timeline.reveal_selected);
    frame(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, 0);

    // Stepping A -> off-screen B and pressing Esc DOES reveal B once on close!
    assert!(app.open_image(idx_a));
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Esc));
    assert!(app.timeline.reveal_selected);
    assert_eq!(app.timeline.selected, Some(0));
    frame(&mut app, &mut terminal);
    assert!(app.timeline.scroll > 0);
}

#[test]
fn late_timeline_after_paginated_still_steps_via_dig_tail() {
    let p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p2.clone()]);
    app.timeline.reached_start = false;
    let generation = app.generation;
    let _ = count_paginates(&mut commands);

    assert!(app.open_image(0));
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);

    // Paginated arrives BEFORE the trailing Timeline diff!
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(viewer_toast(&app), VIEWER_NO_OLDER);

    // Now the trailing Timeline diff arrives with older picture p1: viewer MUST step
    // straight to p1 and clear the stale "No older pictures" toast!
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1, p2],
        reached_start: true,
        detached: None,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(viewer_toast(&app), "");
}

#[test]
fn paginate_failed_keeps_reached_start_false_and_allows_retry() {
    let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p2, p3]);
    app.timeline.reached_start = false;
    let generation = app.generation;
    let _ = count_paginates(&mut commands);

    assert!(app.open_image(0));
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    assert!(app.viewer_loading_older());

    // Network/server error -> PaginateFailed MUST NOT set reached_start or grey `‹`!
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation,
        newer: false,
    });
    assert!(!app.timeline.reached_start);
    assert!(!app.timeline.loading_older);
    assert!(!app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_LOAD_FAILED);
    assert_eq!(
        app.viewer_nav().map(|n| (n.at, n.of, n.older, n.newer)),
        Some((1, 2, true, true))
    );

    // Pressing `←` again cleanly retries pagination, and receiving an empty page
    // afterward must NOT overflow `empty_batches` or falsely set `reached_start`.
    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    assert!(app.viewer_loading_older());
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    assert!(!app.timeline.reached_start);
    assert!(app.viewer_loading_older());
    assert_eq!(count_paginates(&mut commands), 1);
}

#[test]
fn cancel_close_and_reset_clear_looking_toast() {
    let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p2]);
    app.timeline.reached_start = false;
    let generation = app.generation;
    let _ = count_paginates(&mut commands);

    // Esc mid-dig clears "Looking for older pictures…" so it does not linger in chat.
    assert!(app.open_image(0));
    app.on_event(key(KeyCode::Left));
    assert_eq!(viewer_toast(&app), VIEWER_LOOKING);
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    assert_eq!(viewer_toast(&app), "");

    // TimelineReset mid-dig clears "Looking…" and tells the user the dig stopped.
    app.timeline.loading_older = false;
    assert!(app.open_image(0));
    app.on_event(key(KeyCode::Left));
    assert_eq!(viewer_toast(&app), VIEWER_LOOKING);
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    assert!(!app.viewer_loading_older());
    assert_eq!(viewer_toast(&app), VIEWER_RESET_DIG);
}

#[test]
fn redacted_fallback_uses_msg_idx_when_older_pages_arrive_together() {
    let p0 = picture("p0", named_image("mxc://example.org/p0", "zero.png"));
    let p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
    let (mut app, _terminal, _commands) = app_with(Graphics::halfblocks(), vec![p2, p3.clone()]);
    let generation = app.generation;

    // Open p2 when it is at index 0.
    assert!(app.open_image(0));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );

    // Older pages [p0, p1] arrive in the SAME Timeline batch as p2 being redacted!
    let mut redacted_p2 = text("p2", "Message deleted");
    redacted_p2.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p0, p1, redacted_p2, p3],
        reached_start: true,
        detached: None,
    });
    // Immediate older neighbour of msg_idx=2 is p1 (index 1), NOT oldest p0 (index 0)!
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(viewer_toast(&app), VIEWER_DELETED);
}

/// The viewer's last line is shared with the hint: a notice was cut where it says what to do.
#[test]
fn what_to_do_after_a_notice_can_be_read_in_a_narrow_viewer() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
    let (mut app, _terminal, _commands) = app_with(Graphics::halfblocks(), vec![p2, p3]);
    assert!(app.open_image(0));
    for (notice, words) in [
        (VIEWER_DIG_PAUSED, "← keeps looking"),
        (VIEWER_DIG_NEWER_PAUSED, "→ keeps looking"),
        (VIEWER_LOAD_FAILED, "← tries again"),
        (VIEWER_LOAD_NEWER_FAILED, "→ tries again"),
        (VIEWER_RESET_DIG, "← keeps looking"),
        (VIEWER_RESET_NEWER_DIG, "→ keeps looking"),
        (VIEWER_NO_OLDER, VIEWER_NO_OLDER),
    ] {
        for columns in [41, 80] {
            app.show_toast(notice);
            let mut terminal = Terminal::new(TestBackend::new(columns, 24)).unwrap();
            frame(&mut app, &mut terminal);
            let shown = screen(&terminal);
            assert!(shown.contains(words), "{columns} columns: {shown}");
        }
        // Whole where there is room.
        assert_eq!(App::viewer_notice(notice, 80), notice);
    }
}

/// The middle of a phone's viewer has some thirty columns, and a name that a camera gave takes most
/// of them. The name stands in the title, too; the reason stands nowhere else.
#[test]
fn why_a_picture_is_not_there_can_be_read_whole_in_a_narrow_viewer() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    // (Two of them: what leads from one to the other takes columns as well.)
    let one = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    let long = named_image("mxc://example.org/p2", "IMG_20261224_181502.jpg");
    let key = long.key.clone();
    for reason in [
        "could not be loaded",
        "could not be prepared",
        "not a picture this app can read",
        "larger than its sender declared (12.5 MB)",
    ] {
        let messages = vec![one.clone(), picture("p2", long.clone())];
        let (mut app, _terminal, _commands) = app_with(Graphics::halfblocks(), messages);
        assert!(app.open_image(1));
        app.on_matrix(MatrixEvent::Image {
            key: key.clone(),
            full: true,
            result: Err(reason.to_owned()),
        });
        for columns in 31..=90 {
            let mut terminal = Terminal::new(TestBackend::new(columns, 24)).unwrap();
            frame(&mut app, &mut terminal);
            let shown = screen(&terminal);
            // The words of the middle, without the border and the marks at the sides.
            let middle: Vec<&str> = shown
                .lines()
                .skip(1)
                .take(22)
                .flat_map(str::split_whitespace)
                .map(|word| word.trim_matches(['"', '│', '‹', '›']))
                .filter(|word| !word.is_empty())
                .collect();
            let middle = middle.join(" ");
            assert!(middle.contains(reason), "{columns} columns: {shown}");
        }
    }
}
