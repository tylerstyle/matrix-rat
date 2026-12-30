use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::attach::Scope;
use crate::app::attach::tests::{
    connected, key, names, paths, screen, send_files, sent, stand_ins, texts, toast, told_of,
    type_text,
};
use crate::input::{InputEvent, KeyCode, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::model::Room;
use crate::model::RoomKind;
use crate::upload;
use crate::upload::tests::Scratch;

/// A send stopped after its first file was in the send queue (the session ended):
/// the files after it were not sent, and the user is told how many, to attach them
/// again; the caption (gone with the first) does not come back. Not how many went:
/// one between that could not be sent did not (it was reported on its own), and was
/// counted. Before, they were put back and said to wait to be sent again, which the
/// end of the session undid at once: it clears the composer.
#[test]
fn files_not_reached_when_a_send_stopped_are_told_as_not_sent() {
    let scratch = Scratch::new("app-partly");
    let one = scratch.file("one.txt", b"one");
    let two = scratch.file("two.txt", b"two");
    let three = scratch.file("three.txt", b"three");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(format!(
        "{}\n{}\n{}",
        one.display(),
        two.display(),
        three.display()
    )));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    assert!(app.attachments().is_empty() && app.composer.is_empty());

    app.on_matrix(MatrixEvent::FilesPartlySent {
        send: app.attach.last_send(),
        from: 1,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert!(paths(&app).is_empty());
    assert_eq!(app.composer.text(), "");
    assert_eq!(
        toast(&app),
        "The connection stopped before it was sent: 2 of 3 files were not sent. Attach \
         them again"
    );

    // Stopped at the third, the second could not be sent: one went, one was not
    // sent.
    app.on_event(InputEvent::Paste(format!(
        "{}\n{}\n{}",
        one.display(),
        two.display(),
        three.display()
    )));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send: app.attach.last_send(),
        from: 2,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert_eq!(
        toast(&app),
        "The connection stopped before it was sent: 1 of 3 files was not sent. Attach it \
         again"
    );
}

/// The session ended while a file was put into the send queue: what is not known is not
/// claimed, and the user is told to look before it is sent again.
#[test]
fn a_file_that_may_have_been_sent_is_not_said_to_be_lost() {
    let scratch = Scratch::new("app-unsure");
    let names = ["one.txt", "two.txt", "three.txt"];
    let files = names.map(|name| scratch.file(name, b"hello"));
    let (mut app, mut commands) = connected();
    let mut send = |app: &mut App| {
        let all = files.each_ref().map(|path| path.display().to_string());
        app.on_event(InputEvent::Paste(all.join("\n")));
        type_text(app, "the caption");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        app.attach.last_send()
    };
    for (from, says) in [
        (
            1,
            "2 of 3 files were not sent, but the first of them may have been. Look before \
             you attach them again",
        ),
        (
            2,
            "It is not known whether the last of 3 files was sent. Look before you attach \
             it again",
        ),
    ] {
        let send = send(&mut app);
        app.on_matrix(MatrixEvent::FilesUnsure { send, from });
        assert_eq!(toast(&app), says);
        assert!(paths(&app).is_empty() && app.composer.is_empty());
        assert!(!app.sends_out());
    }
    let send = send(&mut app);
    app.on_matrix(MatrixEvent::FilesUnsure { send, from: 0 });
    assert_eq!(
        toast(&app),
        "It is not known whether this was sent. Look before you send it again: the text is \
         back in the composer"
    );
    assert_eq!(app.composer.text(), "the caption");
    assert_eq!(paths(&app).len(), 3);
    assert!(!app.sends_out());
}

/// Files sent before a logout are numbered apart from those sent after it: a late
/// answer from the session that ended never gives back the next session's files or
/// caption. Before, the numbers started again at a logout.
#[test]
fn a_late_answer_from_before_a_logout_never_takes_the_next_sessions_files() {
    let scratch = Scratch::new("app-sends-logout");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "before");
    app.on_event(key(KeyCode::Enter));
    let before = app.attach.last_send();
    app.reset_session();
    // Signed in again.
    app.logged_out = false;
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(crate::action::Pane::Composer));
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "after");
    app.on_event(key(KeyCode::Enter));
    assert_ne!(app.attach.last_send(), before);
    assert_eq!(sent(&mut commands).len(), 2);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: before,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert_eq!(app.composer.text(), "");
    assert!(app.attachments().is_empty());
    assert!(app.sends_out());
}

#[test]
fn files_the_worker_could_not_send_come_back() {
    let scratch = Scratch::new("app-back");
    let notes = scratch.file("notes.txt", b"hello");
    let other = scratch.file("other.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(format!(
        "{}\n{}",
        notes.display(),
        other.display()
    )));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    assert!(app.attachments().is_empty() && app.composer.is_empty());

    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "notes.txt does not exist".to_owned(),
    });
    assert_eq!(
        toast(&app),
        "notes.txt does not exist. Nothing was sent: the text is back in the composer"
    );
    assert_eq!(paths(&app), [notes.clone(), other.clone()]);
    assert_eq!(app.composer.text(), "the caption");
    // Only once, and never over something written since.
    app.composer.set_text("new words");
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "again".to_owned(),
    });
    assert_eq!(app.composer.text(), "new words");
    assert_eq!(app.attachments().len(), 2);

    // Reported while another room is open: the files wait where they were.
    app.composer.take();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    app.open_room(1);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "no".to_owned(),
    });
    assert!(app.attachments().is_empty() && app.composer.is_empty());
    app.open_room(0);
    assert_eq!(app.attachments().len(), 2);
}

/// A send out from an old room whose new room is joined keeps that room listed until
/// it is answered: a failed send gives its file back to the room's waiting files,
/// which keep it listed too; once a send of them is done, the room leaves the list.
#[test]
fn a_send_out_from_a_replaced_room_keeps_it_listed_until_it_is_done() {
    use crate::matrix::{RoomCategory, RoomSummary};
    use crate::replaced::Lineage;

    let summary = |id: &str, name: &str, lineage: Lineage| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: false,
        call_participants: 0,
        lineage,
    };
    // Beta, joined, continues Alpha.
    let replaced = || {
        MatrixEvent::Rooms(vec![
            summary(
                "!a",
                "Alpha",
                Lineage {
                    tombstoned: true,
                    successor: Some("!b".to_owned()),
                    ..Lineage::default()
                },
            ),
            summary(
                "!b",
                "Beta",
                Lineage {
                    predecessor: Some("!a".to_owned()),
                    ..Lineage::default()
                },
            ),
        ])
    };
    let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);
    let alpha: Scope = ("!a".to_owned(), None);
    let scratch = Scratch::new("app-replaced-send");
    let photo = scratch.file("photo.png", &[0; 1500]);
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(photo.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    let send = app.attach.last_send();

    // The replacement comes while it is out, and the new room is opened.
    app.on_matrix(replaced());
    let beta = at(&app, "!b").expect("the new room");
    app.open_room(beta);
    app.on_tick();
    app.on_matrix(replaced());
    assert!(at(&app, "!a").is_some());

    // It fails: the picture is back with the old room, which stays listed.
    app.on_matrix(MatrixEvent::FilesNotSent {
        send,
        reason: "no".to_owned(),
    });
    assert!(at(&app, "!a").is_some());
    assert_eq!(app.attach.files(Some(&alpha)).len(), 1);
    app.on_tick();
    app.on_matrix(replaced());
    assert!(at(&app, "!a").is_some());

    // Sent again from there, the new room opened: listed until it is done.
    let alpha_at = at(&app, "!a").unwrap();
    app.open_room(alpha_at);
    app.focus = Pane::Composer;
    assert_eq!(paths(&app), std::slice::from_ref(&photo));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    let again = app.attach.last_send();
    let beta = at(&app, "!b").unwrap();
    app.open_room(beta);
    app.on_tick();
    assert!(at(&app, "!a").is_some());
    app.on_matrix(MatrixEvent::FilesSent(again));
    assert!(at(&app, "!a").is_none());
    assert!(app.is_left_out("!a"));
}

#[test]
fn each_answer_gives_back_the_files_of_its_own_send() {
    let scratch = Scratch::new("app-two-sends");
    let first = scratch.file("first.txt", b"hello");
    let second = scratch.file("second.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(first.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    let first_send = app.attach.last_send();
    app.open_room(1);
    app.focus = Pane::Composer;
    app.on_event(InputEvent::Paste(second.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    let second_send = app.attach.last_send();
    assert_ne!(first_send, second_send);
    assert_eq!(sent(&mut commands).len(), 2);

    // The second is done, then the first fails: the first's file comes back, to
    // the room it was sent in, and the second's does not.
    app.on_matrix(MatrixEvent::FilesSent(second_send));
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: first_send,
        reason: "no".to_owned(),
    });
    assert!(app.attachments().is_empty());
    app.open_room(0);
    assert_eq!(paths(&app), std::slice::from_ref(&first));

    // An answer for a send that is not out (answered twice) changes nothing.
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: second_send,
        reason: "late".to_owned(),
    });
    assert_eq!(paths(&app), std::slice::from_ref(&first));
    app.open_room(1);
    assert!(app.attachments().is_empty());
}

/// A file of several that is refused comes back into the composer, with the reason, and
/// what was begun there is as it was. Enter in that moment sends what was written alone,
/// not as the file's caption.
#[test]
fn a_refused_file_of_several_comes_back_beside_what_was_begun() {
    let scratch = Scratch::new("app-refused-one");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt", "3.txt"], "caption");
    assert_eq!(sent(&mut commands).len(), 1);
    type_text(&mut app, "something new");
    told_of(&mut app, send, 0, None);
    assert!(names(&app).is_empty());
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["2.txt"]);
    assert_eq!(
        toast(&app),
        "2.txt does not exist. It is back in the composer"
    );
    assert_eq!(app.composer.text(), "something new");
    type_text(&mut app, "!");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        texts(&mut commands),
        [("!a".to_owned(), "something new!".to_owned())]
    );
    assert_eq!(names(&app), ["2.txt"]);
    assert!(app.composer.is_empty());
    // The rest went, and the file still waits.
    told_of(&mut app, send, 2, None);
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(names(&app), ["2.txt"]);
    // Once the user has seen it, it goes as any other does.
    app.after_a_pause();
    type_text(&mut app, "again");
    app.on_event(key(KeyCode::Enter));
    let again = sent(&mut commands);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, [scratch.0.join("2.txt")]);
    assert!(again[0].2.is_some());
    assert!(names(&app).is_empty());
}

/// More than one refused: all of them are back, in their order, and one line names the
/// first and counts them. On a phone it says so with the reason, however long the name.
#[test]
fn several_refused_files_come_back_with_one_line_for_all() {
    let scratch = Scratch::new("app-refused-more");
    let (mut app, mut commands) = connected();
    let send = send_files(
        &mut app,
        &scratch,
        &["1.txt", "2.txt", "3.txt", "4.txt"],
        "",
    );
    assert_eq!(sent(&mut commands).len(), 1);
    let long = format!("{}.mp4", "holiday-at-the-sea-".repeat(8));
    let reason = upload::too_large(&long, 250_000_000, Some(100_000_000)).unwrap();
    told_of(&mut app, send, 0, None);
    told_of(&mut app, send, 1, Some(&reason));
    // What the last two lines say, where a toast is.
    let said = |app: &mut App, width, height| {
        let shown = screen(app, width, height).replace('"', " ");
        let lines: Vec<&str> = shown.lines().collect();
        let last = lines[lines.len() - 2..].join(" ");
        last.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let phone = said(&mut app, 41, 20);
    assert!(phone.contains("holiday-at-the-sea-"), "{phone}");
    assert!(phone.contains("is too large: 250 MB"), "{phone}");
    told_of(&mut app, send, 2, None);
    told_of(&mut app, send, 3, Some("4.txt does not exist"));
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(names(&app), ["2.txt", "4.txt"]);
    assert_eq!(toast(&app), format!("2 files came back. {reason}"));
    let phone = said(&mut app, 41, 20);
    assert!(phone.contains("2 files came back"), "{phone}");
    assert!(phone.contains("holiday-at-the-sea-"), "{phone}");
    assert!(phone.contains("is too large: 250 MB"), "{phone}");
    let terminal = said(&mut app, 80, 24);
    assert!(terminal.ends_with(&reason), "{terminal}");
}

/// New files with a caption of their own are being got ready as a refused one comes back:
/// it stands behind them, and Enter waits until the user has seen it.
#[test]
fn a_refused_file_stands_behind_the_files_attached_since() {
    let scratch = Scratch::new("app-refused-behind");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    let new = scratch.file("new.txt", b"new");
    app.on_event(InputEvent::Paste(new.display().to_string()));
    type_text(&mut app, "of the new one");
    assert_eq!(sent(&mut commands).len(), 1);
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["new.txt", "2.txt"]);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Press Enter again to send the files");
    // Another key sends.
    let composer = crate::keymap::Context::Composer;
    app.keymap
        .apply_rebind(composer, Action::Send, KeyCode::F(5), KeyModifiers::NONE);
    app.on_event(key(KeyCode::F(5)));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Press F5 again to send the files");
    app.keymap.unbind_action(composer, Action::Send).unwrap();
    app.perform(Action::Send);
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Once more to send the files");
    app.keymap
        .apply_rebind(composer, Action::Send, KeyCode::Enter, KeyModifiers::NONE);
    app.set_key_bar(true);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Tap ➤ again to send the files");
    app.set_key_bar(false);
    assert_eq!(names(&app), ["new.txt", "2.txt"]);
    assert_eq!(app.composer.text(), "of the new one");
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
}

/// The user went on in another room: the file is back where it was sent from, and what
/// is open stays as it is.
#[test]
fn a_refused_file_comes_back_where_it_was_sent_from() {
    let scratch = Scratch::new("app-refused-elsewhere");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    app.open_room(1);
    type_text(&mut app, "to Beta");
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert!(names(&app).is_empty());
    assert_eq!(app.composer.text(), "to Beta");
    assert_eq!(
        toast(&app),
        "2.txt does not exist. It is back in its conversation"
    );
    app.open_room(0);
    assert_eq!(names(&app), ["2.txt"]);
    // Its room is gone by the time the next is refused: told, and nothing else.
    let send = send_files(&mut app, &scratch, &["3.txt", "4.txt"], "");
    app.rooms.remove(0);
    app.active = 0;
    told_of(&mut app, send, 1, Some("4.txt does not exist"));
    assert_eq!(toast(&app), "4.txt does not exist. It was not sent");
    assert!(names(&app).is_empty());
}

/// The connection crashes after a file was refused: only what the worker had not told of
/// comes back with the restart, and what the user took off stays away.
#[test]
fn a_restart_gives_back_only_the_files_not_told_of() {
    let scratch = Scratch::new("app-refused-restart");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt", "3.txt"], "");
    told_of(&mut app, send, 0, None);
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    app.remove_attachment(0);
    assert!(app.return_handed_files_on_restart());
    assert_eq!(names(&app), ["3.txt"]);
}

/// An app that a worker's crash is a crash for, as [`connected`] otherwise.
fn signed_in() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, commands) = connected();
    app.is_demo = false;
    app.user_id = Some("@me:example.org".into());
    (app, commands)
}

/// The next worker, after a crash: it is logged in. What the app asks of it.
fn next_worker(app: &mut App) -> UnboundedReceiver<MatrixCmd> {
    let (handle, commands) = MatrixHandle::for_test();
    app.attach_worker(handle);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    commands
}

/// The rooms of [`connected`], as a worker lists them.
fn listed() -> MatrixEvent {
    let room = |id: &str, name: &str| crate::matrix::RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: crate::matrix::RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: false,
        call_participants: 0,
        lineage: crate::replaced::Lineage::default(),
    };
    MatrixEvent::Rooms(vec![room("!a", "Alpha"), room("!b", "Beta")])
}

/// A file in Alpha that was noted as waiting, as the next start finds it.
fn cut(name: &str) -> crate::matrix::Interrupted {
    crate::matrix::Interrupted {
        room_id: "!a".into(),
        name: name.into(),
        size: 5,
        waiting: true,
        maybe_sent: false,
    }
}

/// The caption is in the send queue with the first file: no draft any more, while the
/// others are being read. The store does not keep it, and a crash does not bring it back.
#[test]
fn a_caption_that_went_with_the_first_file_does_not_come_back() {
    let scratch = Scratch::new("app-caption-went");
    let (mut app, mut commands) = signed_in();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "the caption");
    let stored = |commands: &mut UnboundedReceiver<MatrixCmd>| -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::SaveDraft { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };
    assert_eq!(stored(&mut commands), ["the caption"]);
    type_text(&mut app, "something new");
    let _ = stored(&mut commands);
    told_of(&mut app, send, 0, None);
    assert_eq!(stored(&mut commands), ["something new"]);
    app.on_worker_crashed(true);
    assert_eq!(names(&app), ["2.txt"]);
    assert_eq!(app.composer.text(), "something new");
    let mut commands = next_worker(&mut app);
    app.on_matrix(listed());
    let kept = stored(&mut commands);
    assert!(
        !kept.iter().any(|text| text.contains("the caption")),
        "{kept:?}"
    );
}

/// What a restart gave back is known until the start after it, which had nothing to tell.
/// A file that is lost later is told of, though it is the same one by its room, name and
/// size.
#[test]
fn what_a_restart_gave_back_hides_no_later_loss() {
    let scratch = Scratch::new("app-given-back-once");
    let (mut app, _commands) = signed_in();
    for n in 1..=5 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    app.on_worker_crashed(true);
    assert_eq!(names(&app).len(), 5);
    // Its notes had not reached the store: there is nothing to tell of.
    let _commands = next_worker(&mut app);
    app.on_matrix(listed());
    app.on_matrix(MatrixEvent::SessionRestarting);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut("5.txt")],
        more: 1,
    });
    let told = toast(&app);
    assert!(told.starts_with("2 files were not sent"), "{told}");
    assert!(told.contains("5.txt (5 B)"), "{told}");
}

/// The worker keeps the notes of so many files, and counts the others: one that is back in
/// the composer and is not among those noted is one of the others.
#[test]
fn a_file_that_is_back_and_was_only_counted_is_counted_no_more() {
    let scratch = Scratch::new("app-given-back-counted");
    let (mut app, _commands) = signed_in();
    for n in 1..=5 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    app.on_worker_crashed(true);
    let _commands = next_worker(&mut app);
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut("other.txt")],
        more: 3,
    });
    let told = toast(&app);
    assert!(told.starts_with("3 files were not sent"), "{told}");
}

/// The rescue gives everything back at once. Of what was being written at that moment nobody
/// knows whether it went, and the user hears it then, too, once.
#[test]
fn what_may_have_gone_as_the_worker_crashed_is_not_called_unsent() {
    let scratch = Scratch::new("app-crash-unsure");
    let words = "It is not known whether your last message was sent";
    for (with_file, restarts) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut app, mut commands) = signed_in();
        let unsure = if with_file {
            let send = send_files(&mut app, &scratch, &["1.txt"], "the caption");
            MatrixEvent::FilesUnsure { send, from: 0 }
        } else {
            type_text(&mut app, "the caption");
            app.on_event(key(KeyCode::Enter));
            let mut asked = std::iter::from_fn(|| commands.try_recv().ok());
            let send = asked.find_map(|command| match command {
                MatrixCmd::Send { send, .. } => Some(send),
                _ => None,
            });
            MatrixEvent::TextUnsure(send.unwrap())
        };
        app.on_matrix(MatrixEvent::WorkerCrashing);
        app.on_matrix(unsure);
        app.on_worker_crashed(restarts);
        assert!(toast(&app).contains(words), "{}", toast(&app));
        assert_eq!(app.composer.text(), "the caption");
        assert_eq!(names(&app).len(), usize::from(with_file));
        app.on_worker_crashed(restarts);
        let said = app.toast.as_ref().map(|(said, _)| said.clone());
        assert!(!said.unwrap_or_default().contains(words));
    }
}

/// The worker crashes in the moment in which a file that had waited went, and its note is
/// being taken from the store. The file went: it is not back, and the next start, which
/// may find the note, does not tell of it as lost.
#[test]
fn a_file_that_went_as_the_worker_crashed_is_not_told_as_lost() {
    let scratch = Scratch::new("app-went-in-crash");
    for last in [false, true] {
        let (mut app, _commands) = signed_in();
        let first = send_files(&mut app, &scratch, &["1.txt"], "");
        for n in 2..=4 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        let files = ["5a.txt", "5b.txt", "5c.txt"];
        let fifth = send_files(&mut app, &scratch, &files, "the fifth");
        app.on_matrix(MatrixEvent::FilesSent(first));
        told_of(&mut app, fifth, 0, None);
        // What the send owed as it was stopped.
        app.on_matrix(MatrixEvent::WorkerCrashing);
        if last {
            told_of(&mut app, fifth, 1, None);
            app.on_matrix(MatrixEvent::FilesSent(fifth));
        } else {
            app.on_matrix(MatrixEvent::FilesPartlySent {
                send: fifth,
                from: 2,
                reason: "stopped".to_owned(),
            });
        }
        app.on_worker_crashed(true);
        let (back, found) = if last {
            (vec!["2.txt", "3.txt", "4.txt"], vec![cut("5c.txt")])
        } else {
            let back = vec!["2.txt", "3.txt", "4.txt", "5c.txt"];
            (back, vec![cut("5b.txt"), cut("5c.txt")])
        };
        assert_eq!(names(&app), back);
        assert_eq!(app.composer.text(), "");
        let _commands = next_worker(&mut app);
        app.toast = None;
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: found,
            more: 0,
        });
        assert_eq!(toast(&app), "");
    }
}

/// The user has just taken out a file as the worker crashes. It does not come back with the
/// others, and the next session, which may find it noted all the same, does not tell of it as
/// lost.
#[test]
fn a_file_that_is_out_as_the_worker_crashes_is_not_told_as_lost() {
    let scratch = Scratch::new("app-out-in-crash");
    let (mut app, _commands) = signed_in();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    let send = send_files(&mut app, &scratch, &["5a.txt", "5b.txt"], "the fifth");
    app.on_matrix(MatrixEvent::WorkerCrashing);
    let taken = true;
    app.on_matrix(MatrixEvent::FileTakenOut { send, at: 1, taken });
    app.on_worker_crashed(true);
    assert_eq!(names(&app), ["1.txt", "2.txt", "3.txt", "4.txt", "5a.txt"]);
    assert_eq!(app.composer.text(), "the fifth");
    let _commands = next_worker(&mut app);
    app.toast = None;
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut("5a.txt"), cut("5b.txt")],
        more: 0,
    });
    assert_eq!(toast(&app), "");
}

/// A word on a file that the send does not have changes nothing: it is not counted among
/// those refused.
#[test]
fn a_word_on_a_file_that_a_send_does_not_have_is_not_counted() {
    let scratch = Scratch::new("app-refused-no-file");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    told_of(&mut app, send, 7, Some("7.txt does not exist"));
    assert!(names(&app).is_empty());
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["2.txt"]);
    assert_eq!(
        toast(&app),
        "2.txt does not exist. It is back in the composer"
    );
}

/// The answer about a whole send takes its stand-ins away, also if the worker told of none
/// of its files.
#[test]
fn a_send_that_comes_back_whole_leaves_no_stand_in() {
    let scratch = Scratch::new("app-fifth-back");
    let (mut app, _commands) = connected();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    let fifth = send_files(&mut app, &scratch, &["5.txt"], "the fifth");
    app.a_second_passes();
    assert_eq!(stand_ins(&app).len(), 5);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: fifth,
        reason: "5.txt does not exist".to_owned(),
    });
    assert_eq!(stand_ins(&app).len(), 4);
    assert_eq!(names(&app), ["5.txt"]);
    assert_eq!(app.composer.text(), "the fifth");
}

/// The connection restarts while a send waits to be read: it is back in the composer with its
/// caption, and the next session, which finds it noted, does not tell of it as lost. Of
/// another file it does.
#[test]
fn a_waiting_send_is_back_after_a_restart_and_not_told_as_lost() {
    let scratch = Scratch::new("app-turn-restart");
    let (mut app, mut commands) = signed_in();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    send_files(&mut app, &scratch, &["5.txt"], "the fifth");
    app.a_second_passes();
    assert_eq!(stand_ins(&app).len(), 5);
    app.on_worker_crashed(true);
    assert_eq!(names(&app).len(), 5);
    assert_eq!(app.composer.text(), "the fifth");
    assert!(stand_ins(&app).is_empty());
    let (handle, mut next) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    while commands.try_recv().is_ok() {}
    app.toast = None;
    app.on_big_uploads_interrupted(vec![cut("5.txt")], 0);
    assert_eq!(toast(&app), "");
    let told = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        std::iter::from_fn(|| commands.try_recv().ok()).any(|command| {
            matches!(
                command,
                MatrixCmd::BigUpload(crate::matrix::BigUploadCmd::Told)
            )
        })
    };
    assert!(told(&mut next));
    // Not twice: what a later start finds is another matter.
    app.on_big_uploads_interrupted(vec![cut("5.txt")], 0);
    assert!(toast(&app).contains("5.txt (5 B)"), "{}", toast(&app));
}

#[test]
fn files_the_worker_has_taken_are_forgotten() {
    let scratch = Scratch::new("app-taken");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    app.on_matrix(MatrixEvent::FilesSent(app.attach.last_send()));
    // Every send is answered: nothing is kept to be given back.
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "late".to_owned(),
    });
    assert!(app.attachments().is_empty());
    assert!(app.composer.is_empty());
}
