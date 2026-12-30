mod late;
mod once;

use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::app::drafts::late::listed;
use crate::app::voice::VoiceNote;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::modal::Modal;
use crate::model::{ItemRef, Message};
use crate::time::given::GivenClock;

const ME: &str = "@alice:x";
const HERE: &str = "!a";
const THERE: &str = "!b";

fn logged_in() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &crate::config::Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    logs_in(&mut app, ME);
    (app, commands)
}

fn logs_in(app: &mut App, me: &str) {
    app.modal = None;
    app.on_matrix(MatrixEvent::LoggedIn { user_id: me.into() });
    app.no_pending_drafts_file(me);
    app.on_matrix(MatrixEvent::Rooms(vec![listed(HERE), listed(THERE)]));
    app.on_matrix(MatrixEvent::CaughtUp);
    let mine = Message {
        item: Some(ItemRef::Event("$mine".into())),
        body: "as it was".into(),
        own: true,
        ..Message::default()
    };
    app.perform(Action::OpenRoom(0));
    app.rooms[0].messages = vec![mine];
    app.perform(Action::Focus(Pane::Composer));
    app.toast = None;
}

fn records(app: &mut App, room: &str) {
    let long = Duration::from_secs(3);
    let voice = VoiceNote::from_bytes(b"OggS".to_vec(), long, vec![100, 1024]);
    app.attach.add_voice((room.to_owned(), None), voice, 4);
}

/// The profile cannot be opened any more. No store is asked to note anything then.
fn is_blocked(app: &mut App) {
    app.on_matrix(MatrixEvent::Blocked {
        hold: crate::matrix::Hold::Keyring,
        reason: "the keyring is locked".into(),
    });
}

/// The server ends the session: for good, or until the user logs in again.
fn ends(app: &mut App, for_good: bool) {
    app.on_matrix(match for_good {
        true => MatrixEvent::NeedLogin { reason: None },
        false => MatrixEvent::NeedReauth {
            target: crate::matrix::ReauthTarget {
                homeserver: "https://x".into(),
                user_id: ME.into(),
                device_id: "ONE".into(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            reason: String::new(),
        },
    });
}

/// Files, voice messages and changes, as numbers. (Nothing else is with the app alone.)
type Counts = (usize, usize, usize);

fn counts(unsent: Unsent) -> Counts {
    let Unsent {
        files,
        voice,
        changes,
        ..
    } = unsent;
    let only = Unsent {
        files,
        voice,
        changes,
        ..Unsent::default()
    };
    assert!(unsent == only, "something else is counted");
    (files, voice, changes)
}

/// What the store of the session that ended is asked to note.
fn to_note(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<Counts> {
    let all = std::iter::from_fn(|| commands.try_recv().ok());
    all.filter_map(|command| match command {
        MatrixCmd::KeepDrafts { unsent, .. } => Some(counts(unsent)),
        _ => None,
    })
    .collect()
}

/// What the user reads, once the worker had time to tell its part, and whether it was told that
/// they did.
fn is_told(
    app: &mut App,
    clock: &GivenClock,
    commands: &mut UnboundedReceiver<MatrixCmd>,
) -> (String, bool) {
    app.on_tick();
    clock.pass(TOLD_BY_THE_STORE);
    app.on_tick();
    let text = match &app.modal {
        Some(Modal::Toast(popup)) => popup.text.clone(),
        _ => String::new(),
    };
    app.is_seen();
    app.on_tick();
    let all = std::iter::from_fn(|| commands.try_recv().ok());
    let answered = all.filter(|command| matches!(command, MatrixCmd::WaitedTold));
    (text, answered.count() > 0)
}

/// Whatever the app has of files, voice messages and changes is counted by kinds, and handed to the
/// store of the session. Where that noted it, the app knows nothing of it any more; else it says so
/// itself after the next login of that account, and only once.
#[test]
fn what_goes_with_a_session_is_counted_and_told_by_the_store_or_by_the_app() {
    let clock = GivenClock::start();
    for for_good in [true, false] {
        for noted in [true, false] {
            let what = format!("for good: {for_good}, noted: {noted}");
            let (mut app, mut commands) = logged_in();
            app.puts_a_file_in_the_box(HERE);
            app.puts_a_file_in_the_box(THERE);
            app.attach.reading_files = 1;
            records(&mut app, THERE);
            app.edit_message(0);
            app.composer.set_text("as it is to be");
            ends(&mut app, for_good);
            assert_eq!(to_note(&mut commands), [(3, 1, 1)], "{what}");
            if noted {
                app.on_matrix(MatrixEvent::DraftsKept {
                    user_id: ME.into(),
                    places: Vec::new(),
                    noted,
                });
            }
            // Another account hears nothing of it.
            logs_in(&mut app, "@bob:x");
            assert_eq!(
                is_told(&mut app, &clock, &mut commands),
                (String::new(), false)
            );
            ends(&mut app, true);
            assert_eq!(to_note(&mut commands), [], "{what}");
            logs_in(&mut app, ME);
            let words = match noted {
                true => "",
                false => {
                    "Still waiting when the session ended, and not sent: 1 voice message, 3 files, \
                     1 change."
                }
            };
            // (The worker has nothing noted that it would have to hear of.)
            let told = is_told(&mut app, &clock, &mut commands);
            assert_eq!(told, (words.to_owned(), false), "{what}");
            app.modal = None;
            app.on_matrix(MatrixEvent::CaughtUp);
            let told = is_told(&mut app, &clock, &mut commands);
            assert_eq!(told, (String::new(), false), "{what}: once");
        }
    }
}

/// What the worker says of its queue and what it could not note are one sentence, and it hears that
/// the user has read it.
#[test]
fn what_the_worker_tells_and_what_only_the_app_knows_is_one_sentence() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = logged_in();
    app.puts_a_file_in_the_box(HERE);
    ends(&mut app, true);
    to_note(&mut commands);
    logs_in(&mut app, ME);
    app.on_tick();
    assert!(app.modal.is_none(), "it waits for the worker's part");
    app.on_matrix(MatrixEvent::Waited(Waited {
        unsent: Unsent {
            files: 1,
            votes: 2,
            ..Unsent::default()
        },
        ..Waited::default()
    }));
    let words = "Still waiting when the session ended, and not sent: 2 files, 2 votes.";
    let told = is_told(&mut app, &clock, &mut commands);
    assert_eq!(told, (words.to_owned(), true));
    app.modal = None;
    assert_eq!(is_told(&mut app, &clock, &mut commands).0, "");
}

/// The files that a send left behind are named on the status line. Whoever has read that need not
/// hear it again; but a login screen may take it away at once.
#[test]
fn files_that_a_cut_send_left_behind_count_as_long_as_nobody_could_read_of_them() {
    let _clock = GivenClock::start();
    for (unsure, read, files) in [(false, false, 2), (true, false, 2), (false, true, 0)] {
        let (mut app, mut commands) = logged_in();
        for _ in 0..3 {
            app.puts_a_file_in_the_box(HERE);
        }
        app.perform(Action::Send);
        let sent = std::iter::from_fn(|| commands.try_recv().ok());
        let mut sent = sent.filter_map(|command| match command {
            MatrixCmd::SendFiles { send, .. } => Some(send),
            _ => None,
        });
        let send = sent.next().expect("they are sent");
        drop(sent);
        app.on_matrix(match unsure {
            true => MatrixEvent::FilesUnsure { send, from: 1 },
            false => MatrixEvent::FilesPartlySent {
                send,
                from: 1,
                reason: "Could not send".into(),
            },
        });
        if read {
            app.toast = None;
        }
        ends(&mut app, true);
        let noted: usize = to_note(&mut commands).iter().map(|(files, ..)| files).sum();
        assert_eq!(noted, files, "unsure: {unsure}, read: {read}");
    }
}

/// One that the worker has not answered for may have gone, but nobody will know. One that is in the
/// send queue is told of from there.
#[test]
fn files_with_the_worker_are_lost_but_for_those_in_the_send_queue() {
    for for_good in [true, false] {
        let (mut app, mut commands) = logged_in();
        for _ in 0..3 {
            app.puts_a_file_in_the_box(HERE);
        }
        app.perform(Action::Send);
        app.on_matrix(MatrixEvent::FileOfSend {
            send: app.attach.last_send(),
            at: 0,
            result: Ok(ItemRef::Transaction("first".into())),
        });
        ends(&mut app, for_good);
        assert_eq!(to_note(&mut commands), [(2, 0, 0)], "for good: {for_good}");
    }
}

/// As the session ends the worker answers all sends at once. Nobody has read what the first one was
/// told with by the time that the second takes its place, so the files of both count.
#[test]
fn what_several_cut_sends_left_behind_counts_together() {
    let _clock = GivenClock::start();
    let (mut app, mut commands) = logged_in();
    for files in [3, 2] {
        for _ in 0..files {
            app.puts_a_file_in_the_box(HERE);
        }
        app.perform(Action::Send);
    }
    let last = app.attach.last_send();
    for send in [last - 1, last] {
        app.on_matrix(MatrixEvent::FilesPartlySent {
            send,
            from: 1,
            reason: "Could not send".into(),
        });
    }
    ends(&mut app, true);
    assert_eq!(to_note(&mut commands), [(3, 0, 0)]);
}

/// Whoever leaves a room was told what goes with it, and nothing is said of its files. They do not
/// count because something else happens to be on the status line.
#[test]
fn files_of_a_room_that_was_left_are_nothing_to_tell() {
    let (mut app, mut commands) = logged_in();
    for _ in 0..3 {
        app.puts_a_file_in_the_box(HERE);
    }
    app.perform(Action::Send);
    let send = app.attach.last_send();
    app.rooms.retain(|room| room.id != HERE);
    app.show_toast("Something else");
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send,
        from: 1,
        reason: "Could not send".into(),
    });
    let said = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert_eq!(said, Some("Something else"), "it stays");
    ends(&mut app, true);
    assert_eq!(to_note(&mut commands), []);
}

/// A voice message that is being recorded goes, too. Where the profile only cannot be opened, no
/// store is asked to note it, so the app says it itself.
#[test]
fn a_recording_counts_also_where_no_store_is_there_to_note_it() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = logged_in();
    let _control = app.start_test_recording(Duration::from_secs(5));
    is_blocked(&mut app);
    assert_eq!(to_note(&mut commands), []);
    logs_in(&mut app, ME);
    let words = "Still waiting when the session ended, and not sent: 1 voice message.";
    let told = is_told(&mut app, &clock, &mut commands);
    assert_eq!(told, (words.to_owned(), false));
}

/// Whoever logs out was asked before, and is told nothing afterwards.
#[test]
fn a_logout_leaves_nothing_to_tell() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = logged_in();
    app.puts_a_file_in_the_box(HERE);
    app.explicit_logout = true;
    app.on_matrix(MatrixEvent::LoggedOut);
    ends(&mut app, true);
    assert_eq!(to_note(&mut commands), []);
    logs_in(&mut app, ME);
    assert_eq!(is_told(&mut app, &clock, &mut commands).0, "");

    // At the login screen that a session left behind, too.
    app.puts_a_file_in_the_box(HERE);
    ends(&mut app, false);
    app.on_matrix(MatrixEvent::LoggedOut);
    ends(&mut app, true);
    logs_in(&mut app, ME);
    assert_eq!(is_told(&mut app, &clock, &mut commands).0, "");
}

#[test]
fn what_went_with_a_session_is_not_printed() {
    let (mut app, _commands) = logged_in();
    for _ in 0..47 {
        app.puts_a_file_in_the_box(HERE);
    }
    ends(&mut app, true);
    let printed = format!("{:?}", app.ended);
    assert_eq!(
        printed,
        "Ended { accounts: 1, cut: false, caught_up: false }"
    );
}
