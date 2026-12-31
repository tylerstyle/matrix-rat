//! The file of kept notes: written only when wanted, for one account, and gone when it has to be.

use super::*;
use crate::action::Action;
use crate::app::notes::tests::{
    app_with, asked, fetched, note, screen, select, text, toast, voice, wrote,
};
use crate::audio::TempAudio;
use crate::matrix::MatrixEvent;
use crate::notes::NoteState;
use crate::palette::NoteOffer;
use crate::textcmd::tests::Dir;

#[test]
fn notes_are_kept_in_a_private_file_only_when_the_setting_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("notes-keep");
    let file = dir.0.as_path().join("notes.json");
    let owner = "@alice:example.org";
    let (mut app, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    assert!(!app.notes.keep, "session only unless asked");
    app.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    app.load_notes(owner);
    select(&mut app, 0);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "Good morning");
    assert!(!file.exists());

    // Switched on: what there is goes into the file, for the user only.
    app.toggle_keep_notes();
    assert!(app.notes.keep);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("Good morning")
    );

    // The next start reads it only after LoggedIn names the same owner.
    let (mut next, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    next.notes.keep = true;
    next.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    assert!(
        next.notes().is_empty(),
        "notes must not load before LoggedIn"
    );
    next.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.to_owned(),
    });
    assert_eq!(
        note(&next, "$t", NoteKind::Translation),
        Some(NoteState::Done("Good morning".into()))
    );
    // Hiding is kept too.
    select(&mut next, 0);
    next.perform(Action::Translate);
    assert_eq!(next.note_caps().translate, NoteOffer::Show);
    let (mut third, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    third.notes.keep = true;
    third.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    third.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.to_owned(),
    });
    select(&mut third, 0);
    assert_eq!(third.note_caps().translate, NoteOffer::Show);

    // C8-8: a file a newer matrix-rat wrote is said, and not written over.
    let newer = format!(r#"{{"version":2,"owner":"{owner}","notes":[]}}"#);
    std::fs::write(&file, &newer).unwrap();
    let (mut fourth, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    fourth.notes.keep = true;
    fourth.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    fourth.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.to_owned(),
    });
    assert_eq!(
        fourth.toast.as_ref().map(|(text, _)| text.as_str()),
        Some(crate::notes::NOTES_NEWER)
    );
    select(&mut fourth, 0);
    fourth.perform(Action::Translate);
    let request = fourth.take_note_starts().remove(0);
    wrote(&mut fourth, request.id, "Good morning");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);

    // Switched off: the file goes, the notes of the session stay.
    third.toggle_keep_notes();
    assert!(!file.exists());
    assert!(!third.notes().is_empty());
    // And a file left behind is removed by a start with the setting off.
    std::fs::write(&file, "{}").unwrap();
    let (mut off, _commands) = app_with(Vec::new(), &dir, true);
    off.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    assert!(!file.exists());
    assert!(off.notes().is_empty());
}

#[test]
fn a_logout_stops_everything_forgets_the_notes_and_removes_their_file() {
    let dir = Dir::new("notes-logout");
    let file = dir.0.join("notes.json");
    let owner = "@alice:example.org";
    let (mut app, mut commands) = app_with(
        vec![voice("v1"), text("t", "hallo"), text("u", "zwei")],
        &dir,
        true,
    );
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.load_notes(owner);
    // One finished and kept, one whose sound is on its way, one whose program runs.
    select(&mut app, 2);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "two");
    assert!(file.exists());
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    select(&mut app, 1);
    app.perform(Action::Translate);
    let mut running = app.take_note_starts().remove(0);
    assert_eq!(app.notes.runs.len(), 2);

    // Soft logout (NeedReauth): stops running programs and clears memory, but keeps
    // notes.json on disk so the same account gets its kept notes back after reauth.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: owner.into(),
            device_id: "DEV1".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    assert!(app.notes().is_empty());
    assert!(
        app.notes.runs.is_empty(),
        "nothing counts against the limit"
    );
    assert!(app.take_note_starts().is_empty());
    assert_eq!(running.cancel.try_recv(), Ok(()));
    assert!(asked(&mut commands).contains(&"CancelSpeech(run 2)".to_owned()));
    assert!(file.exists(), "soft logout keeps notes.json on disk");
    // Answers that come after all are for nobody.
    let late = TempAudio::create(dir.0.as_path(), None, b"x").unwrap();
    app.on_matrix(MatrixEvent::SpeechFetched {
        id: 2,
        result: Ok(late),
    });
    wrote(&mut app, 3, "too late");
    assert!(app.notes().is_empty());
    assert!(app.take_note_starts().is_empty());

    // Re-authenticating as the same account reloads kept notes.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.into(),
    });
    assert_eq!(
        note(&app, "$u", NoteKind::Translation),
        Some(NoteState::Done("two".into()))
    );

    // NeedLogin (full logout / no session): clears memory AND removes notes.json.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.notes().is_empty());
    assert!(!file.exists(), "NeedLogin removes notes.json");
}

/// A file that is not to be written over is the first account's, and goes with it: the next
/// one's notes are kept as soon as it wants that.
#[test]
fn the_next_account_keeps_its_notes_where_the_last_ones_file_was_not_to_be_touched() {
    let dir = Dir::new("notes-next");
    let file = dir.0.join("notes.json");
    std::fs::write(
        &file,
        r#"{"version":2,"owner":"@alice:example.org","notes":[]}"#,
    )
    .unwrap();
    let (mut app, _commands) = app_with(Vec::new(), &dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    let log_in = |app: &mut App, user_id: &str| {
        let user_id = user_id.to_owned();
        app.on_matrix(MatrixEvent::LoggedIn { user_id });
    };
    log_in(&mut app, "@alice:example.org");
    assert_eq!(toast(&app), crate::notes::NOTES_NEWER);
    // Alice wants none kept any more, and logs out.
    app.toggle_keep_notes();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(!file.exists());

    log_in(&mut app, "@bob:example.org");
    let done = NoteState::Done("two".into());
    app.notes.notes.set("$u", NoteKind::Translation, done);
    app.toggle_keep_notes();
    let kept = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(kept.contains("two") && kept.contains("@bob"), "{kept}");
}

/// The notes of `alice`, wanted kept, whose file a newer matrix-rat wrote.
fn with_a_newer_file(dir: &Dir) -> (App, PathBuf) {
    let file = dir.0.join("notes.json");
    std::fs::write(&file, NEWER).unwrap();
    let (mut app, _commands) = app_with(Vec::new(), dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert_eq!(toast(&app), crate::notes::NOTES_NEWER);
    let done = NoteState::Done("two".into());
    app.notes.notes.set("$u", NoteKind::Translation, done);
    (app, file)
}

const NEWER: &str = r#"{"version":2,"owner":"@alice:example.org","notes":[]}"#;

/// Without "keep notes" the file goes, and with it what was not to be written over.
#[test]
fn notes_wanted_kept_again_are_kept_where_the_file_was_not_to_be_touched() {
    let dir = Dir::new("notes-again");
    let (mut app, file) = with_a_newer_file(&dir);
    app.toggle_keep_notes();
    assert!(!file.exists());
    app.toggle_keep_notes();
    let kept = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(kept.contains("two") && kept.contains("@alice"), "{kept}");
}

#[test]
fn a_file_of_notes_that_cannot_be_removed_is_still_not_written_over() {
    let dir = Dir::new("notes-stuck");
    let (mut app, file) = with_a_newer_file(&dir);
    // A folder in its place cannot be removed as a file.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    app.toggle_keep_notes();
    let told = "The file of notes could not be written or removed";
    assert_eq!(toast(&app), told);
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, NEWER).unwrap();
    app.toggle_keep_notes();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), NEWER);
}

#[test]
fn a_start_that_could_not_open_the_session_keeps_the_notes_file() {
    let dir = Dir::new("notes-blocked");
    let file = dir.0.join("notes.json");
    let owner = "@alice:example.org";
    let (mut app, _commands) = app_with(vec![text("u", "zwei")], &dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.load_notes(owner);
    select(&mut app, 0);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "two");
    assert!(file.exists());
    // The keyring was locked at this start: the session has not ended, and its
    // kept notes stay for when it opens.
    app.on_matrix(MatrixEvent::Blocked {
        hold: crate::matrix::Hold::Keyring,
        reason: "System keyring is locked.".into(),
    });
    assert!(app.notes().is_empty());
    assert!(file.exists(), "a blocked start keeps notes.json");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.into(),
    });
    assert_eq!(
        note(&app, "$u", NoteKind::Translation),
        Some(NoteState::Done("two".into()))
    );
}

#[test]
fn a_deleted_message_loses_its_notes_here_and_in_the_file() {
    let dir = Dir::new("notes-deleted");
    let file = dir.0.join("notes.json");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, _commands) = app_with(vec![captioned, text("t", "bleibt")], &dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.load_notes("@alice:example.org");
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    fetched(&mut app, 1, &dir);
    wrote(&mut app, 1, "geheime Worte");
    select(&mut app, 1);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "stays");
    // A translation of the first is being made when it is deleted.
    select(&mut app, 0);
    app.perform(Action::Translate);
    let mut running = app.take_note_starts().remove(0);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("geheime Worte")
    );

    let mut messages = app.rooms[0].messages.clone();
    messages[0] = Message {
        kind: MsgKind::Redacted,
        ..text("v1", "Message deleted")
    };
    // Until the app has heard of it, nothing of the note is drawn already.
    app.rooms[0].messages = messages.clone();
    app.timeline_rev += 1;
    assert!(!screen(&mut app, 100, 30).contains("geheime Worte"));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!alpha".into(),
        generation: app.generation,
        messages,
        reached_start: true,
        detached: None,
    });
    assert_eq!(note(&app, "$v1", NoteKind::Transcript), None);
    assert_eq!(note(&app, "$v1", NoteKind::Translation), None);
    assert_eq!(running.cancel.try_recv(), Ok(()));
    assert!(app.notes.runs.is_empty());
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(
        !kept.contains("geheime Worte") && kept.contains("stays"),
        "{kept}"
    );
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("geheime Worte") && shown.contains("stays"),
        "{shown}"
    );
    // And nothing is offered on it.
    let deleted = app.rooms[0].messages[0].clone();
    assert_eq!(
        app.note_offer(&deleted, NoteKind::Transcript),
        NoteOffer::NotThis
    );
    assert_eq!(
        app.note_offer(&deleted, NoteKind::Translation),
        NoteOffer::NotThis
    );
}
