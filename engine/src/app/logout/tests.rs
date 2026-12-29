use std::path::PathBuf;

use crate::app::App;
use crate::app::tests::{commands_sent, connected, drain, key, redraw, test_probes};
use crate::config::Config;
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::modal::Setting;
use crate::storage::{Key, Storage};
use crate::theme::ColorScheme;

/// Only a logout the user asked for takes the saved messages along (when it is
/// confirmed, and again once the worker says it is done); the kept notes go
/// whenever a login is needed, and a soft logout keeps both for the same
/// account's return.
#[test]
fn a_logout_takes_what_the_account_kept_and_an_ended_session_keeps_the_saved_list() {
    use crate::storage::MemStorage;
    let storage = MemStorage::default();
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        test_probes(),
        Some(handle),
        ColorScheme::Dark,
    );
    app.bookmarks.stored = true;
    app.keep_notes_stored(PathBuf::new());
    app.notes.keep = true;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    // The account's list, something set aside of it, recent emoji, and kept notes.
    storage.put(
        &Key::Saved,
        br#"{"version":1,"owner":"@me:example.org","items":[]}"#,
    );
    storage
        .set_aside(&Key::Saved, "damaged", crate::storage::Aside::Copy)
        .unwrap();
    storage.put(
        &Key::RecentEmoji,
        r#"{"version":1,"owner":"@me:example.org","entries":[{"kind":"unicode","emoji":"🚀"}]}"#
            .as_bytes(),
    );
    storage.put(&Key::Notes, b"{}");
    storage.put(&Key::Config, b"");

    // A soft logout keeps saved, recent emoji, and notes.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEV1".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    assert_eq!(
        storage.names(),
        ["config", "notes", "recent_emoji", "saved", "saved.damaged"]
    );
    // A session the server ended (or a restore that failed): the notes go, while
    // saved messages and recent emoji stay for the same account's next login (and are
    // cleared from memory).
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert_eq!(
        storage.names(),
        ["config", "recent_emoji", "saved", "saved.damaged"]
    );
    assert!(app.recent_emoji.entries().is_empty());

    // Logging out, asked twice: all account files go the moment the user confirms
    // (the app may be closed before the worker is done), and what was written
    // meanwhile goes once the worker has removed the session.
    app.modal = None;
    storage.put(&Key::Notes, b"{}");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    assert_eq!(
        app.recent_emoji.entries(),
        &[crate::emoji::RecentEntry::Unicode {
            emoji: "🚀".to_owned(),
        }]
    );
    let _ = commands_sent(&mut commands);
    app.on_event(key(KeyCode::F(2)));
    app.on_event(key(KeyCode::Up));
    app.change_setting(Setting::Logout, 0);
    let _ = commands_sent(&mut commands);
    app.is_seen();
    app.change_setting(Setting::Logout, 0);
    assert_eq!(commands_sent(&mut commands), ["Logout"]);
    assert_eq!(storage.names(), ["config"]);
    assert!(app.recent_emoji.entries().is_empty());
    storage.put(&Key::Saved, b"{}");
    storage.put(&Key::RecentEmoji, b"{}");
    storage.put(&Key::Notes, b"{}");
    app.on_matrix(MatrixEvent::LoggedOut);
    assert_eq!(storage.names(), ["config"]);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert_eq!(storage.names(), ["config"]);
    assert_eq!(MatrixEvent::LoggedOut.describe(), "LoggedOut");
}

#[test]
fn logging_out_needs_a_second_enter() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::F(2)));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    let asked = |commands: &mut _| {
        let sent = drain(commands);
        matches!(sent.as_slice(), [catches, queued]
            if catches.contains("CatchesAfterLogout") && queued == "AskQueued")
    };
    assert!(asked(&mut commands));
    // Moving away withdraws the question.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(asked(&mut commands));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Logout"]);
    assert!(app.modal.is_none());
    // The old session's rooms are gone at once, so nothing more is sent for them.
    assert!(app.rooms.is_empty());
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).is_empty());
}
