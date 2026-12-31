use std::io::Cursor;
use std::path::PathBuf;

use super::checked_display_name;
use crate::action::Action;
use crate::app::App;
use crate::app::people::tests::{
    OTHER, ROOM, click_on, connected, drain_cmds, find, key, sample_details, screen, type_text,
};
use crate::files::Source;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::InfoRow;
use crate::matrix::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, OwnProfile, OwnProfileAction,
};
use crate::modal::{Modal, Setting};
use crate::model::{ItemRef, Message, MsgKind};
use crate::people::PROFILE_NAME_MAX;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-people-app-{}-{}-{n}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, rel: &str, content: &[u8]) -> PathBuf {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn own_profile_badge_completion_validation_avatar_and_snapshot() {
    let scratch = Scratch::new("avatar");
    let txt = scratch.file("notes.txt", b"hello");
    let mut png_bytes = Vec::new();
    crate::images::demo_picture(32, 20)
        .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .unwrap();
    let img = scratch.file("avatar_alice.png", &png_bytes);
    let _other_img = scratch.file("avatar_bob.png", &png_bytes);

    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::OwnProfile(OwnProfile {
        display_name: Some("Alice M".into()),
        avatar: Some("mxc://example.org/av1".into()),
        ..OwnProfile::default()
    }));
    drain_cmds(&mut commands);

    assert_eq!(app.own_profile_summary(), "Alice M · photo");

    // Clicking composer top-border badge opens Your profile modal.
    click_on(&mut app, &mut terminal, "Alice M ─");
    assert!(matches!(app.modal, Some(Modal::OwnProfile(_))));
    insta::assert_snapshot!("own_profile_modal", screen(&mut app, &mut terminal));

    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // Settings -> Profile opens the same popup.
    app.perform_setting(Setting::Profile);
    assert!(matches!(app.modal, Some(Modal::OwnProfile(_))));

    // Display name validation (> 255 chars refused) + valid save.
    app.on_event(key(KeyCode::Backspace));
    for _ in 0..8 {
        app.on_event(key(KeyCode::Backspace));
    }
    // Typing stops at the limit; what the submit check refuses is not typed.
    let too_long = "a".repeat(PROFILE_NAME_MAX + 1);
    type_text(&mut app, &too_long);
    assert!(matches!(
        &app.modal,
        Some(Modal::OwnProfile(f)) if f.display_name.len() == PROFILE_NAME_MAX
    ));
    assert!(checked_display_name(&too_long).is_err_and(|e| e.contains("too long")));
    assert!(checked_display_name(&too_long[1..]).is_ok());

    // Clear and set valid display name.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    type_text(&mut app, "Alice Updated");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::SetOwnDisplayName { name: Some(n) }] if n == "Alice Updated"
    ));
    app.on_matrix(MatrixEvent::OwnProfileResult {
        what: OwnProfileAction::DisplayName,
        result: Ok(()),
    });
    assert!(matches!(
        &app.modal,
        Some(Modal::OwnProfile(f)) if f.notice.as_deref() == Some("Display name updated")
    ));

    // Tab to avatar path field: Tab completes common prefix + shows options, then completes exact match.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Tab));
    let prefix = format!("{}/av", scratch.0.to_string_lossy());
    type_text(&mut app, &prefix);
    app.on_event(key(KeyCode::Tab));
    assert!(matches!(
        &app.modal,
        Some(Modal::OwnProfile(f))
            if f.avatar_path.as_str().ends_with("avatar_")
            && f.notice.as_deref() == Some("avatar_alice.png  avatar_bob.png")
    ));
    type_text(&mut app, "a");
    app.on_event(key(KeyCode::Tab));
    assert!(matches!(
        &app.modal,
        Some(Modal::OwnProfile(f)) if f.avatar_path.as_str() == img.to_string_lossy()
    ));

    // Dropped non-image file is rejected cleanly without sending command.
    app.on_paste(&txt.to_string_lossy());
    app.on_event(key(KeyCode::Enter));
    assert!(drain_cmds(&mut commands).is_empty());
    assert!(matches!(
        &app.modal,
        Some(Modal::OwnProfile(f)) if f.error.as_deref().is_some_and(|e| e.contains("not a supported image"))
    ));

    // Dropped valid PNG file sends SetOwnAvatar and Remove avatar sends RemoveOwnAvatar.
    app.on_paste(&format!("'{}'", img.to_string_lossy()));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::SetOwnAvatar { source: Source::Path(path), .. }] if path == &img
    ));
    app.on_matrix(MatrixEvent::OwnProfileResult {
        what: OwnProfileAction::Avatar,
        result: Ok(()),
    });

    click_on(&mut app, &mut terminal, "Remove avatar");
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::RemoveOwnAvatar]
    ));
    app.on_matrix(MatrixEvent::OwnProfileResult {
        what: OwnProfileAction::RemoveAvatar,
        result: Ok(()),
    });
    assert!(matches!(
        &app.modal,
        Some(Modal::OwnProfile(f)) if f.current_avatar.is_none()
    ));
}

#[test]
fn room_own_name_and_live_sync_update_badge_timelines_and_threads() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::RoomNext);
    assert_eq!(app.room().unwrap().id, OTHER);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: OTHER.into(),
        generation: app.generation,
        messages: vec![Message {
            id: "o1".into(),
            item: Some(ItemRef::Event("$o1:example.org".into())),
            sender: "alice".into(),
            sender_id: Some("@alice:example.org".into()),
            body: "in design".into(),
            day: "Today".into(),
            time: "12:02".into(),
            kind: MsgKind::Text,
            own: true,
            ..Message::default()
        }],
        reached_start: false,
        detached: None,
    });
    app.perform(Action::RoomPrev);
    assert_eq!(app.room().unwrap().id, ROOM);
    drain_cmds(&mut commands);

    // Open Room Info and edit Name in room… -> SetOwnName, empty restores default (None).
    app.on_event(key(KeyCode::F(4)));
    drain_cmds(&mut commands);
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(sample_details())),
    }));
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        let idx = info
            .rows()
            .iter()
            .position(|r| *r == InfoRow::OwnName)
            .unwrap();
        info.selected = idx;
    }
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "Rats Alice");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::SetOwnName { room_id, name: Some(n) })]
            if room_id == ROOM && n == "Rats Alice"
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::OwnName,
        result: Ok(()),
    }));
    let mut updated_details = sample_details();
    updated_details.own_display_name = Some("Rats Alice".into());
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(updated_details)),
    }));
    app.on_event(key(KeyCode::Enter));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain_cmds(&mut commands).as_slice(),
        [MatrixCmd::Manage(ManageCmd::SetOwnName { room_id, name: None })] if room_id == ROOM
    ));
    app.on_event(key(KeyCode::Esc));

    // Open a thread rooted on our own message, then deliver live OwnProfile sync.
    app.perform(Action::SelectOlder);
    app.perform(Action::OpenThread);
    let rev_before = app.timeline_rev;

    let mut room_names = std::collections::BTreeMap::new();
    room_names.insert(ROOM.to_owned(), Some("Rats Alice".to_owned()));
    room_names.insert(OTHER.to_owned(), None);
    app.on_matrix(MatrixEvent::OwnProfile(OwnProfile {
        display_name: Some("Global Alice".to_owned()),
        avatar: None,
        room_names,
    }));

    assert!(app.timeline_rev > rev_before);
    assert_eq!(app.own_profile_hint().as_deref(), Some("Global Alice"));
    // Active thread root and restored room timeline both reflect the updated name.
    assert!(app.threads.open.is_some());
    find(&screen(&mut app, &mut terminal), "Rats Alice");
    app.perform(Action::CloseThread);
    assert!(app.threads.open.is_none());
    assert!(
        app.room()
            .unwrap()
            .messages
            .iter()
            .any(|m| m.own && m.sender == "Rats Alice")
    );
    // Inactive room OTHER has explicit None room override, falling back to localpart.
    let other = app.rooms.iter().find(|r| r.id == OTHER).unwrap();
    assert_eq!(other.messages[0].sender, "alice");
}

/// Our own name, put on our messages when our profile arrives, is told apart as
/// it is now: what the SDK found about the name the messages had is not kept for
/// another one.
#[test]
fn an_own_name_put_on_our_messages_is_told_apart_as_it_is_now() {
    let (mut app, mut terminal, _commands) = connected();
    let said = |id: &str, sender: &str, sender_id: &str, ambiguous: bool| Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}:example.org"))),
        sender: sender.into(),
        sender_id: Some(sender_id.into()),
        sender_ambiguous: ambiguous,
        body: format!("said {id}"),
        day: "Today".into(),
        time: "12:00".into(),
        own: sender_id == "@alice:example.org",
        ..Message::default()
    };
    let renamed = |app: &mut App, messages: Vec<Message>| {
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM.into(),
            generation: app.generation,
            messages,
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::OwnProfile(OwnProfile {
            display_name: Some("Sammy".to_owned()),
            avatar: None,
            room_names: std::collections::BTreeMap::new(),
        }));
    };
    let name_of = |app: &App, id: &str| -> String {
        let messages = &app.room().unwrap().messages;
        let message = messages.iter().find(|m| m.id == id).unwrap();
        message.sender_name().into_owned()
    };

    // The SDK found "alice" to be the name of two: us and someone else.
    renamed(
        &mut app,
        vec![
            said("t1", "alice", "@alice:example.org", true),
            said("t2", "alice", "@alice:elsewhere.org", true),
        ],
    );
    // Nobody else here goes by "Sammy": our messages say just that.
    assert_eq!(name_of(&app, "t1"), "Sammy");
    let text = screen(&mut app, &mut terminal);
    find(&text, "● Sammy  12:00");
    find(&text, "● alice (@alice:elsewhere.org)");

    // Someone here goes by "Sammy" already: both are told apart.
    renamed(
        &mut app,
        vec![
            said("t1", "alice", "@alice:example.org", false),
            said("t3", "Sammy", "@sammy:elsewhere.org", false),
        ],
    );
    assert_eq!(name_of(&app, "t1"), "Sammy (@alice:example.org)");
    assert_eq!(name_of(&app, "t3"), "Sammy (@sammy:elsewhere.org)");
}

/// The screen of this size with the own profile on it, and the app.
fn profile(
    (width, height, phone): (u16, u16, bool),
    set: impl Fn(&mut crate::people::OwnProfilePopup),
) -> (String, App) {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    let own = OwnProfile {
        display_name: Some("Alice M".into()),
        avatar: Some("mxc://example.org/av1".into()),
        ..OwnProfile::default()
    };
    let user_id = Some("@alice:example.org".to_owned());
    let mut form = crate::people::OwnProfilePopup::new(user_id, Some(&own));
    set(&mut form);
    app.modal = Some(Modal::OwnProfile(form));
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    (terminal.backend().to_string(), app)
}

/// Nothing was said of it on a low screen: Enter seemed to do nothing. What has the focus is
/// beside it.
#[test]
fn a_profile_that_could_not_be_saved_says_why_on_the_lowest_screen() {
    use crate::people::OwnProfilePopup as Own;
    use crate::ui::hit::{HitId, InputTarget};

    let controls = [
        (Own::NAME_INPUT, HitId::Input(InputTarget::OwnProfileName)),
        (Own::SAVE_NAME, HitId::OwnProfileSlot(Own::SAVE_NAME)),
        (
            Own::AVATAR_PATH,
            HitId::Input(InputTarget::OwnProfileAvatar),
        ),
        (Own::SET_AVATAR, HitId::OwnProfileSlot(Own::SET_AVATAR)),
        (
            Own::REMOVE_AVATAR,
            HitId::OwnProfileSlot(Own::REMOVE_AVATAR),
        ),
    ];
    let terminal = (6..=12).flat_map(|height| [(41, height, false), (100, height, false)]);
    let phone = (8..=21).map(|height| (41, height, true));
    for screen in terminal.chain(phone) {
        for (focus, control) in controls {
            let (text, app) = profile(screen, |form| {
                form.focus = focus;
                form.error = Some("That name is too long.".into());
            });
            assert!(
                text.contains("That name is too long."),
                "{screen:?}: {text}"
            );
            assert!(app.hits.rect_of(control).is_some(), "{screen:?}: {text}");
        }
    }
}

/// In the narrowest windows both buttons below the picture have their row: in shorter words.
#[test]
fn a_picture_can_be_taken_away_in_the_narrowest_window_too() {
    use crate::people::OwnProfilePopup as Own;
    use crate::ui::hit::HitId;

    for width in 22..=41 {
        for height in 6..=14 {
            let (text, app) = profile((width, height, false), |form| {
                form.focus = Own::REMOVE_AVATAR;
            });
            assert!(text.contains("[Remove"), "{width}x{height}: {text}");
            for (slot, least) in [(Own::SET_AVATAR, "[Set]"), (Own::REMOVE_AVATAR, "[Remove]")] {
                let place = app.hits.rect_of(HitId::OwnProfileSlot(slot));
                let is_whole = place.is_some_and(|it| usize::from(it.width) >= least.len());
                assert!(is_whole, "{width}x{height}, {least}: {text}");
            }
        }
    }
}

/// It was cut in every window of a phone, above it two blank rows.
#[test]
fn a_long_error_of_the_own_profile_can_be_read_to_its_end() {
    let error = "The server does not take a picture that is larger than five megabytes.";
    let rows = |error: Option<&str>| {
        let (text, app) = profile((41, 30, true), |form| {
            form.error = error.map(str::to_owned);
        });
        // (The first of them: the key bar is one as well.)
        let mut places = app.hits.entries().iter();
        let window = places.find(|(_, hit)| *hit == crate::ui::hit::HitId::Overlay);
        let window = window.unwrap().0;
        (text, window)
    };
    let (text, window) = rows(Some(error));
    for part in ["The server does not take a picture", "megabytes."] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(rows(None).1, window, "it stays as large as it is");
}
