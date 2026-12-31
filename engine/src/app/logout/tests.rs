use std::path::PathBuf;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::Action;
use crate::app::App;
use crate::app::question::About;
use crate::app::tests::{commands_sent, connected, drain, key, redraw, test_probes};
use crate::config::Config;
use crate::files::{Picked, PickedFile, Source};
use crate::input::KeyCode;
use crate::matrix::{
    BigUploadState, BigUploadUpdate, MatrixCmd, MatrixEvent, MatrixHandle, Queued,
};
use crate::modal::Setting;
use crate::platform::Platform;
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

/// What the settings say of a logout, in full and in short, where the worker has nothing that is
/// not sent.
fn says_is_lost(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) -> [Option<String>; 2] {
    drain(commands);
    app.perform(Action::OpenSettings);
    let mut sent = std::iter::from_fn(|| commands.try_recv().ok());
    let request = sent.find_map(|command| match command {
        MatrixCmd::AskQueued { request, .. } => Some(request),
        _ => None,
    });
    app.on_matrix(MatrixEvent::Queued {
        request: Some(request.expect("the worker is asked")),
        queued: Queued::Nothing,
        drafts: Vec::new(),
    });
    let says = [app.logout_losses(), app.logout_losses_in_short()];
    app.modal = None;
    says
}

/// The same while the room is open that is open now, and while the other one is.
fn in_that_room_and_another(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
) -> [[Option<String>; 2]; 2] {
    let here = app.active;
    [here, 1 - here].map(|open| {
        app.open_room(open);
        says_is_lost(app, commands)
    })
}

/// Files that were chosen and not sent are only in the app, and go with the session.
#[test]
fn the_question_before_a_logout_names_the_files_in_a_message_box() {
    let (mut app, _, mut commands) = connected();
    app.set_platform(Platform::Browser);
    assert_eq!(says_is_lost(&mut app, &mut commands), [None, None]);
    let file = |name: &str| {
        Picked::Read(Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: b"notes".as_slice().into(),
            video: None,
            small: None,
        })
    };
    app.on_files(vec![file("one.txt"), file("two.txt")]);
    let two = [
        Some("2 files are not sent yet: logging out drops them.".to_owned()),
        Some("Lost: 2 unsent files".to_owned()),
    ];
    let said = in_that_room_and_another(&mut app, &mut commands);
    assert_eq!(said, [two.clone(), two]);
    // Being read for the box, they are lost as well.
    app.set_reading_files(1);
    let [words, _] = says_is_lost(&mut app, &mut commands);
    let words = words.unwrap();
    assert!(words.starts_with("3 files are not sent yet"), "{words}");
}

/// A big file that could not be uploaded can be tried again until the session ends.
#[test]
fn the_question_before_a_logout_tells_of_a_big_upload_that_failed() {
    let (mut app, _, mut commands) = connected();
    app.set_platform(Platform::Browser);
    let film = PickedFile::from_bytes("film.mp4", "video/mp4", vec![7; 1000]);
    app.on_files(vec![Picked::Read(Source::Picked(film))]);
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(MatrixEvent::BigUpload(BigUploadUpdate {
        upload: 1,
        attempt: 1,
        state: BigUploadState::Failed("too large for the server".into()),
    }));
    assert!(!app.sends_out(), "nothing is on its way any more");
    let one = [
        Some("1 file is not sent yet: logging out drops it.".to_owned()),
        Some("Lost: 1 unsent file".to_owned()),
    ];
    let said = in_that_room_and_another(&mut app, &mut commands);
    assert_eq!(said, [one.clone(), one]);
}

/// The saved messages are on this device only, so they do not come back with the next login. The
/// question names them in the settings and at the login form, where their list is not loaded.
#[test]
fn the_question_before_a_logout_names_the_saved_messages() {
    use crate::storage::MemStorage;
    const ME: &str = "@me:example.org";
    let login_again = |user_id: &str| MatrixEvent::NeedReauth {
        target: crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: user_id.into(),
            device_id: "DEV1".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    };
    for (count, saved) in [(1, "1 saved message"), (12, "12 saved messages")] {
        let storage = MemStorage::default();
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(storage.clone()),
            test_probes(),
            Some(handle),
            ColorScheme::Dark,
        );
        app.bookmarks.stored = true;
        let items: Vec<_> = (0..count)
            .map(|n| {
                serde_json::json!({
                    "room": "!a:example.org",
                    "event": format!("$e{n}:example.org"),
                    "saved_at": 1_700_000_000 + n,
                })
            })
            .collect();
        let list = serde_json::json!({ "version": 1, "owner": ME, "items": items });
        storage.put(&Key::Saved, list.to_string().as_bytes());
        let nothing_waits = |app: &mut App, drafts: usize| {
            let drafts = (0..drafts).map(|n| (format!("!{n}:example.org"), None));
            app.on_matrix(MatrixEvent::Queued {
                request: None,
                queued: Queued::Nothing,
                drafts: drafts.collect(),
            });
        };
        let sentence = format!("Logging out also deletes {saved}.");
        // (The second time after a new login: they are not counted twice.)
        for _ in 0..2 {
            app.modal = None;
            app.on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
            nothing_waits(&mut app, 0);
            assert_eq!(app.logout_losses().as_deref(), Some(sentence.as_str()));
            let short = app.logout_losses_in_short();
            assert_eq!(short, Some(format!("Lost: {saved}")));

            app.on_matrix(login_again(ME));
            nothing_waits(&mut app, 0);
            assert_eq!(app.losses_at_login().as_deref(), Some(sentence.as_str()));
            let short = app.logout_offer_in_short();
            assert!(short.ends_with(&format!(", {saved}")), "{short}");
            nothing_waits(&mut app, 2);
            let both = format!("2 drafts are not sent yet: logging out drops them. {sentence}");
            assert_eq!(app.losses_at_login(), Some(both));
            let short = app.logout_offer_in_short();
            let few = format!(", 2 drafts, {count} saved");
            assert!(short.ends_with(&few), "{short}");
            // (Two rows of a phone's screen are to hold all of it.)
            app.on_matrix(MatrixEvent::EarlierStores(2));
            let short = app.logout_offer_in_short();
            assert!(short.ends_with(&format!("{few}, 2 stores")), "{short}");
            app.on_matrix(MatrixEvent::EarlierStores(0));
        }
        // Those of another account stay where they are.
        app.on_matrix(login_again("@other:example.org"));
        nothing_waits(&mut app, 0);
        assert_eq!(app.losses_at_login(), None);
        assert_eq!(storage.names(), ["saved"]);
        // Once the user has confirmed it they are gone, and nothing more would be lost.
        app.on_matrix(login_again(ME));
        nothing_waits(&mut app, 0);
        assert_eq!(app.losses_at_login().as_deref(), Some(sentence.as_str()));
        app.set_window_asks(Some(About::LogoutAtLogin));
        app.logout_from_login();
        assert!(storage.names().is_empty(), "it was confirmed");
        assert_eq!(app.losses_at_login(), None);
    }
}
