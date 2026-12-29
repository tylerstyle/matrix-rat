use super::{browser_monitor_items, browser_phone_items};
use crate::action::Action;
use crate::app::App;
use crate::engine::Platform;
use crate::matrix::SyncStatus;
use crate::model::{Message, Room, RoomKind, SendState};
use crate::theme::Role;
use crate::ui::hit::HitId;
use std::time::Duration;

#[test]
fn browser_phone_and_monitor_items_share_urgency_order() {
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.sync = Some(SyncStatus::Offline);
    let _rec_rx = app.start_test_recording(Duration::from_secs(7));
    app.play_test_sound_in_browser(true, Duration::from_secs(12), Duration::from_secs(45));
    let mut ops = Room::new("ops", "ops", RoomKind::Room);
    ops.unread = 1;
    ops.mention = true;
    ops.mentions = 1;
    let up = Message {
        id: "u1".into(),
        sender: "you".into(),
        body: "pic.png".into(),
        time: "10:00".into(),
        own: true,
        state: SendState::Sending,
        upload: Some((40, 100)),
        ..Message::default()
    };
    ops.messages.push(up);
    app.rooms.push(ops);
    app.bookmarks
        .store
        .add(crate::saved::SavedItem {
            room_id: "rust".into(),
            event_id: "$e1".into(),
            thread: None,
            saved_at: 0,
            remind_at: Some(0),
            done: false,
        })
        .unwrap();
    app.do_not_disturb = true;
    app.page_note = Some("note");
    app.verify.security = Some(crate::matrix::Security {
        identity: crate::matrix::Identity::Present,
        device: crate::matrix::DeviceTrust::Unverified,
        ..Default::default()
    });

    let phone_items = browser_phone_items(&app);
    let monitor_items = browser_monitor_items(&app);
    assert_eq!(phone_items.len(), 10);
    assert_eq!(monitor_items.len(), 10);
    let phone_hits: Vec<Option<HitId>> = phone_items.iter().map(|i| i.hit).collect();
    let monitor_hits: Vec<Option<HitId>> = monitor_items.iter().map(|i| i.hit).collect();
    assert_eq!(phone_hits, monitor_hits);
    assert_eq!(
        phone_hits,
        vec![
            None,                         // connection
            Some(HitId::StatusRecording), // recording
            Some(HitId::StatusPlayback),  // playback
            Some(HitId::AudioSpeed),      // playback speed
            Some(HitId::StatusUpload),    // upload
            Some(HitId::StatusMentions),  // mentions
            Some(HitId::ReminderDue),     // due reminders
            None,                         // DND
            None,                         // page note
            Some(HitId::Do(Action::StartVerification)),
        ]
    );

    // Adding a validated crash note appends it in shared urgency order in both views.
    let note = crate::crash::format_note(
        Platform::Browser,
        crate::crash::CrashPart::WebShell,
        Some("1.7.0+717c556"),
        Some("wasm32-unknown-unknown"),
        Some("web/src/shell.rs"),
        Some(42),
        Some(1_797_430_925),
    );
    app.set_crash_note(Some(note));
    let phone_with = browser_phone_items(&app);
    let monitor_with = browser_monitor_items(&app);
    assert_eq!(phone_with.len(), 11);
    assert_eq!(monitor_with.len(), 11);
    assert_eq!(phone_with[10].hit, Some(HitId::CrashNoteView));
    assert_eq!(monitor_with[10].hit, Some(HitId::CrashNoteView));

    // A session that could not be saved takes the note's place and keeps the crash
    // item in both views.
    app.session_unsaved = true;
    for items in [browser_phone_items(&app), browser_monitor_items(&app)] {
        assert_eq!(items.len(), 11);
        assert_eq!(
            items[8].short,
            vec![("session not saved: trying again".to_owned(), Role::Banner)]
        );
        assert_eq!(items[10].hit, Some(HitId::CrashNoteView));
    }
}
