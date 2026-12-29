use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::os_request::OsRequest;
use crate::app::tests::{key, mouse, redraw, screen_text, summary};
use crate::config::Config;
use crate::input::{KeyCode, MouseButton, MouseEventKind};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory};
use crate::model::Message;
use crate::ui::hit::HitId;

#[test]
fn active_room_call_renders_sidebar_mark_timeline_banner_and_opens_link() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    let mut s = summary("!call:example.org", "Standup", RoomCategory::Room, 0);
    s.call_participants = 2;
    app.on_matrix(MatrixEvent::Rooms(vec![s]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!call:example.org".into(),
        generation: app.generation,
        messages: vec![Message {
            id: "m1".into(),
            sender: "alice".into(),
            body: "hello".into(),
            day: "Today".into(),
            time: "10:00".into(),
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}

    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(screen.contains("● call"), "{screen}");
    assert!(screen.contains("call in progress · 2 people"), "{screen}");
    assert!(screen.contains("Open call"), "{screen}");
    let baseline_page = app.timeline.page;

    // Clicking `Open call` sends OpenCallLink.
    let open_rect = app
        .hits
        .rect_of(HitId::Do(Action::OpenCall))
        .expect("Open call button hit");
    app.on_event(mouse(
        MouseEventKind::Down(MouseButton::Left),
        open_rect.x + 1,
        open_rect.y,
    ));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!call:example.org"
    ));

    // Pressing `V` in Timeline also triggers OpenCall.
    app.set_focus(Pane::Timeline);
    app.on_event(key(KeyCode::Char('V')));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!call:example.org"
    ));

    // Verified matrix.to link emits OsRequest::Open; unsafe or error result shows safe toast.
    app.on_matrix(MatrixEvent::CallLink {
        room_id: "!call:example.org".into(),
        result: Ok("https://matrix.to/#/!call:example.org".into()),
    });
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::Open(
            "https://matrix.to/#/!call:example.org".to_owned()
        )]
    );
    app.on_matrix(MatrixEvent::CallLink {
        room_id: "!call:example.org".into(),
        result: Ok("javascript:alert(1)".into()),
    });
    assert!(app.take_os_requests().is_empty());
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Could not open call link")
    );

    // When the call ends, timeline viewport gains back the 1 banner row.
    let end_summary = summary("!call:example.org", "Standup", RoomCategory::Room, 0);
    app.on_matrix(MatrixEvent::Rooms(vec![end_summary]));
    redraw(&mut app, &mut terminal);
    let screen_after = screen_text(&terminal);
    assert!(!screen_after.contains("call in progress"));
    assert_eq!(app.timeline.page, baseline_page + 1);
}

#[test]
fn ringing_call_notice_banner_decline_and_cross_device_stop() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.notify_mode = crate::notify::NotifyMode::Terminal;
    app.window_focused = false;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    while commands.try_recv().is_ok() {}

    let ring = crate::matrix::RingingCall {
        room_id: "!b:example.org".into(),
        room_name: "Beta".into(),
        caller: "Bob".into(),
        event_id: "$ring1:example.org".into(),
    };
    app.on_matrix(MatrixEvent::CallRinging(ring));
    assert!(app.ringing_call.is_some());
    let palette = crate::palette::Palette::open(app.palette_context());
    assert!(palette.entries.iter().any(|e| {
        e.target == crate::palette::Target::Action(Action::OpenCall)
            && e.title == "Open call in browser"
            && e.enabled
    }));
    assert!(palette.entries.iter().any(|e| {
        e.target == crate::palette::Target::Action(Action::DeclineCall)
            && e.title == "Decline call"
            && e.enabled
    }));

    // Unfocused + notifications enabled + not DND -> emits OS/browser notice.
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].room_id, "!b:example.org");
    assert_eq!(notices[0].sender, "Bob");
    assert_eq!(notices[0].body, "Incoming call");

    // Open room is Alpha (`!a`), so cross-room ringing banner shows `in Beta`.
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(
        screen.contains("Incoming call from Bob in Beta"),
        "{screen}"
    );
    assert!(app.hits.rect_of(HitId::Do(Action::OpenCall)).is_some());
    let decline_rect = app
        .hits
        .rect_of(HitId::Do(Action::DeclineCall))
        .expect("Decline hit");

    // Clicking Decline clears ringing optimistically and sends MatrixCmd::DeclineCall.
    app.on_event(mouse(
        MouseEventKind::Down(MouseButton::Left),
        decline_rect.x + 1,
        decline_rect.y,
    ));
    assert!(app.ringing_call.is_none());
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::DeclineCall {
            ref room_id,
            ref event_id,
        }) if room_id == "!b:example.org" && event_id == "$ring1:example.org"
    ));
    app.on_matrix(MatrixEvent::CallDeclineResult {
        room_id: "!b:example.org".into(),
        event_id: "$ring1:example.org".into(),
        result: Ok(()),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Call declined")
    );

    // Focused window suppresses OS notice; CallStoppedRinging clears ringing from another device.
    app.window_focused = true;
    app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
        room_id: "!a:example.org".into(),
        room_name: "Alpha".into(),
        caller: "Carol".into(),
        event_id: "$ring2:example.org".into(),
    }));
    assert!(app.take_notices().0.is_empty());
    redraw(&mut app, &mut terminal);
    let same_room_screen = screen_text(&terminal);
    assert!(
        same_room_screen.contains("Incoming call from Carol"),
        "{same_room_screen}"
    );
    assert!(
        !same_room_screen.contains("Incoming call from Carol in Alpha"),
        "{same_room_screen}"
    );
    app.on_matrix(MatrixEvent::CallStoppedRinging {
        room_id: "!a:example.org".into(),
        event_id: "$ring2:example.org".into(),
    });
    assert!(app.ringing_call.is_none());

    // Focused with chat closed (room list on phone) shows a toast; OpenCall stops ringing.
    app.chat_closed = true;
    app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
        room_id: "!b:example.org".into(),
        room_name: "Beta".into(),
        caller: "Dave".into(),
        event_id: "$ring2b:example.org".into(),
    }));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Dave in Beta")
    );
    app.perform(Action::OpenCall);
    assert!(app.ringing_call.is_none());
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!b:example.org"
    ));
    app.chat_closed = false;

    // Logout / account reset also clears ringing_call.
    app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
        room_id: "!a:example.org".into(),
        room_name: "Alpha".into(),
        caller: "Carol".into(),
        event_id: "$ring3:example.org".into(),
    }));
    assert!(app.ringing_call.is_some());
    app.reset_session();
    assert!(app.ringing_call.is_none());
}

#[test]
fn incoming_call_toast_fires_whenever_banner_is_hidden_and_wide_banner_renders_buttons() {
    let mk_ring = |id: &str| crate::matrix::RingingCall {
        room_id: "!b:example.org".into(),
        room_name: "Beta".into(),
        caller: "Bob".into(),
        event_id: id.into(),
    };
    let setup = || {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        app.notify_mode = crate::notify::NotifyMode::Terminal;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        while commands.try_recv().is_ok() {}
        app
    };

    // 1. One-pane sidebar focused -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 40, 24);
    app.set_focus(Pane::Sidebar);
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r1")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 2. Picture viewer open -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.set_focus(Pane::Timeline);
    app.images.open_viewer(&crate::model::ImageInfo {
        key: crate::model::DEMO_IMAGE.into(),
        source: crate::model::ImageSource::Demo,
        name: "pic.png".into(),
        caption: None,
        dimensions: Some((100, 100)),
        size: Some(10),
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r2")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 3. Help overlay open -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.set_focus(Pane::Timeline);
    app.help_open = true;
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r3")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 4. Modal open -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.set_focus(Pane::Timeline);
    app.perform(Action::OpenPalette);
    assert!(app.modal.is_some());
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r4")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 5. Wide visible timeline -> banner drawn with Open call & Decline, no toast.
    let mut app = setup();
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut app, &mut terminal);
    assert!(app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r5")));
    assert!(app.toast.is_none());
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(
        screen.contains("Incoming call from Bob in Beta"),
        "{screen}"
    );
    assert!(screen.contains(" Open call "), "{screen}");
    assert!(screen.contains(" Decline "), "{screen}");

    // 6. Unfocused -> OS notice emitted (and toast fires too when banner is hidden).
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.window_focused = false;
    app.help_open = true;
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r6")));
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, "Incoming call");
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );
}

#[test]
fn narrow_phone_call_banners_keep_buttons_clickable_and_viewport_aligned() {
    for width in [36u16, 40u16] {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_focus(Pane::Composer);
        app.rooms[0].call_participants = 2;

        let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
        redraw(&mut app, &mut terminal);
        let active_screen = screen_text(&terminal);
        assert!(
            active_screen.contains("Open call"),
            "width={width}: {active_screen}"
        );
        let open_rect = app
            .hits
            .rect_of(HitId::Do(Action::OpenCall))
            .expect("Open call clickable on phone");
        assert!(open_rect.width >= 9, "{open_rect:?}");

        app.ringing_call = Some(crate::matrix::RingingCall {
            room_id: "!other:example.org".into(),
            room_name: "Very Long Room Name".into(),
            caller: "Alice Longname".into(),
            event_id: "$ev:example.org".into(),
        });
        redraw(&mut app, &mut terminal);
        let ring_screen = screen_text(&terminal);
        assert!(
            ring_screen.contains("Open call"),
            "width={width}: {ring_screen}"
        );
        assert!(
            ring_screen.contains("Decline"),
            "width={width}: {ring_screen}"
        );
        let ring_open = app
            .hits
            .rect_of(HitId::Do(Action::OpenCall))
            .expect("Open call clickable when ringing on phone");
        let ring_decline = app
            .hits
            .rect_of(HitId::Do(Action::DeclineCall))
            .expect("Decline clickable when ringing on phone");
        assert!(ring_open.right() <= width, "{ring_open:?}");
        assert!(ring_decline.right() <= width, "{ring_decline:?}");
        assert_eq!(app.timeline.scroll, 0);
        let banner_y = ring_open.y;
        app.on_event(mouse(MouseEventKind::ScrollUp, 4, banner_y + 2));
        assert!(app.timeline.scroll > 0);
    }
}
