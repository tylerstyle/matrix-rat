//! The caption of files that wait is kept as a draft until they are in the send queue, beside what is
//! written meanwhile.

use super::{
    big, commands, connected, file_sends, key, remote, small, timeline, toast, type_text, update,
};
use crate::action::Action;
use crate::app::App;
use crate::input::KeyCode;
use crate::matrix::{BigUploadState, MatrixCmd, MatrixEvent};

/// The drafts the app asked the worker to store, as "room=text".
fn draft_saves(sent: &[MatrixCmd]) -> Vec<String> {
    sent.iter()
        .filter_map(|command| match command {
            MatrixCmd::SaveDraft { room_id, text, .. } => Some(format!("{room_id}={text}")),
            _ => None,
        })
        .collect()
}

/// The store has the draft of the open room as it was last handed over.
fn taken(app: &mut App) {
    let save = app.hand_over_for_test("!a", None);
    app.on_matrix(MatrixEvent::DraftSaved {
        room_id: "!a".to_owned(),
        thread: None,
        save,
    });
}

/// A big file's caption is stored as the draft when it is sent, and stays so
/// until the file's message is in the send queue, so a page closed or reloaded
/// meanwhile loses the file but not the text. Cancelled or discarded, it comes back
/// into the composer. Before, it was removed from the store at once.
#[test]
fn a_big_files_caption_stays_the_draft_until_its_message_is_queued() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    commands(&mut receiver);
    app.on_files(vec![big("holiday.mp4")]);
    type_text(&mut app, "our holiday");
    key(&mut app, KeyCode::Enter);
    assert!(app.composer.is_empty());
    let sent = commands(&mut receiver);
    assert_eq!(draft_saves(&sent), ["!a=our holiday"]);
    // Typing pauses, the page hides: the stored caption stays.
    app.save_idle_draft(std::time::Duration::ZERO);
    app.flush_draft();
    assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
    // A failure keeps it, to be tried again.
    app.on_matrix(update(1, 1, BigUploadState::Failed("refused".to_owned())));
    app.flush_draft();
    assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
    let at = app.messages().len() - 1;
    assert!(app.retry_big_upload_at(at));
    commands(&mut receiver);
    app.on_matrix(update(1, 2, BigUploadState::Sent));
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);

    // Cancelled before it was sent: the caption is back in the composer.
    app.on_files(vec![big("other.mp4")]);
    type_text(&mut app, "the other one");
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    let at = app.messages().len() - 1;
    assert!(app.drop_big_upload_at(at));
    app.on_matrix(update(2, 1, BigUploadState::Cancelled { sent: false }));
    assert_eq!(app.composer.text(), "the other one");
    assert!(
        toast(&app).contains("the text is back in the composer"),
        "{}",
        toast(&app)
    );

    // Failed, then discarded: the same.
    app.composer.take();
    app.save_draft();
    app.on_files(vec![big("third.mp4")]);
    type_text(&mut app, "a third");
    key(&mut app, KeyCode::Enter);
    app.on_matrix(update(3, 1, BigUploadState::Failed("refused".to_owned())));
    let at = app.messages().len() - 1;
    assert!(app.drop_big_upload_at(at));
    assert_eq!(app.composer.text(), "a third");
}

/// Files sent while a big upload of the conversation is still on its way wait behind
/// it; their caption is held as the draft from Enter on, as an in-flight send's is:
/// the composer is free at once, a page closed (or killed) while they wait keeps
/// the caption stored, and the store lets it go only once the send queue holds the
/// files. Before, it was held only once they went, and removed from the store at
/// Enter: a page closed meanwhile lost it.
#[test]
fn a_caption_waiting_behind_a_big_upload_stays_the_draft_until_its_files_are_queued() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_files(vec![small("photo.png")]);
    type_text(&mut app, "the photo");
    key(&mut app, KeyCode::Enter);
    assert!(app.composer.is_empty());
    let sent = commands(&mut receiver);
    assert!(file_sends(&sent).is_empty(), "it waits behind the film");
    assert_eq!(draft_saves(&sent), ["!a=the photo"]);
    // Typing pauses, the page hides or closes: the stored caption stays.
    app.save_idle_draft(std::time::Duration::ZERO);
    app.flush_draft();
    assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
    // The film is in the send queue: the photo goes, and its caption stays stored
    // until the send queue holds it too.
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let sent = commands(&mut receiver);
    let send = file_sends(&sent)[0];
    assert_eq!(draft_saves(&sent), Vec::<String>::new());
    app.flush_draft();
    assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);
}

/// Files waiting behind a big upload that are taken off (Del on the last of them)
/// were never sent: their caption comes back into the composer, and stays stored.
/// Gone on after the upload ahead failed, they are sent; refused there, the caption
/// comes back the same way. Before, the caption was neither held nor given back.
#[test]
fn a_caption_waiting_behind_a_big_upload_comes_back_when_its_files_are_not_sent() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    app.on_files(vec![small("photo.png")]);
    type_text(&mut app, "the photo");
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    let at = app
        .messages()
        .iter()
        .position(|m| m.local.is_some_and(|l| l.waiting))
        .expect("the photo's stand-in");
    app.timeline.selected = Some(at);
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "the photo");
    assert!(
        toast(&app).contains("the text is back in the composer"),
        "{}",
        toast(&app)
    );
    app.flush_draft();
    let sent = commands(&mut receiver);
    assert_eq!(draft_saves(&sent), Vec::<String>::new());
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert!(file_sends(&commands(&mut receiver)).is_empty());

    // The upload ahead fails: the next photo goes on; the send queue cannot take it.
    app.composer.take();
    app.save_draft();
    app.on_files(vec![big("second.mp4")]);
    key(&mut app, KeyCode::Enter);
    app.on_files(vec![small("second.png")]);
    type_text(&mut app, "the second");
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_matrix(update(2, 1, BigUploadState::Failed("refused".to_owned())));
    let send = file_sends(&commands(&mut receiver))[0];
    assert!(app.composer.is_empty());
    app.on_matrix(MatrixEvent::FilesNotSent {
        send,
        reason: "No connection".to_owned(),
    });
    assert_eq!(app.composer.text(), "the second");
}

/// Texts held as the draft are stored in the order they were written, whatever sent
/// them: the caption of a big upload above a message sent after it. Before, they were
/// ordered by what sent them, the message first.
#[test]
fn held_texts_are_stored_in_the_order_they_were_written() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("film.mp4")]);
    type_text(&mut app, "A");
    key(&mut app, KeyCode::Enter);
    type_text(&mut app, "btw");
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    // The store refuses the draft: it is written again, the caption first.
    let save = app.hand_over_for_test("!a", None);
    app.on_matrix(MatrixEvent::DraftNotSaved {
        room_id: "!a".to_owned(),
        thread: None,
        save,
    });
    app.save_idle_draft(std::time::Duration::ZERO);
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nbtw"]);
}

/// While the caption of a big upload is held as the draft, what is written meanwhile
/// in its conversation is stored below it, not instead of it: after a pause in typing,
/// and when the page hides. A message sent meanwhile is stored with it until the send
/// queue holds the message, then the caption alone again. Before, anything written
/// there replaced the caption in the store, and a message sent meanwhile stayed the
/// stored draft until the upload ended: a page closed meanwhile lost the caption, and
/// brought the message back, to be sent twice.
#[test]
fn what_is_written_beside_a_big_uploads_caption_is_stored_below_it() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("film.mp4")]);
    type_text(&mut app, "A");
    key(&mut app, KeyCode::Enter);
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
    taken(&mut app);
    type_text(&mut app, "B");
    app.save_idle_draft(std::time::Duration::ZERO);
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nB"]);
    type_text(&mut app, "C");
    app.flush_draft();
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nBC"]);
    // Sent: stored so already, until the send queue holds it.
    key(&mut app, KeyCode::Enter);
    assert!(app.composer.is_empty());
    assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
    app.on_matrix(MatrixEvent::TextQueued(app.drafts.last_send()));
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
    // The film is in the send queue too: nothing is held any more.
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);
}

/// The same for the caption of files waiting behind a big upload: what is written
/// meanwhile is stored below it, and a message sent meanwhile only until the send
/// queue holds it.
#[test]
fn what_is_written_beside_a_waiting_files_caption_is_stored_below_it() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_files(vec![small("photo.png")]);
    type_text(&mut app, "A");
    key(&mut app, KeyCode::Enter);
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
    taken(&mut app);
    type_text(&mut app, "btw");
    app.save_idle_draft(std::time::Duration::ZERO);
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nbtw"]);
    key(&mut app, KeyCode::Enter);
    assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
    app.on_matrix(MatrixEvent::TextQueued(app.drafts.last_send()));
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
    // The film is in the send queue: the photo goes, its caption stored until the
    // send queue holds it too.
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let sent = commands(&mut receiver);
    assert_eq!(draft_saves(&sent), Vec::<String>::new());
    app.on_matrix(MatrixEvent::FilesSent(file_sends(&sent)[0]));
    assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);
}

/// A draft kept aside for a command, beside a caption that goes with files (small
/// ones, or a big one): the caption goes alone, the draft kept aside comes back into
/// the composer, and the store holds both until the send queue holds the files, then
/// the draft alone. Before, storing the caption before the files went put the draft
/// kept aside into the composer, and the composer was emptied with the caption: the
/// draft was gone from both once the files were in the send queue. A caption written
/// with the `//` escape left the draft kept aside out of the composer.
#[test]
fn a_draft_kept_aside_beside_a_caption_of_files_comes_back_once_they_go() {
    for (picked, is_big, caption) in [
        (small("photo.png"), false, "caption"),
        (big("film.mp4"), true, "caption"),
        (small("photo.png"), false, "//caption"),
    ] {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        let scope = app.attach_scope().expect("a conversation is open");
        app.put_aside_above(&scope, "kept", Vec::new());
        app.on_files(vec![picked]);
        app.composer.set_text(caption);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.composer.text(), "kept", "{caption}: {}", toast(&app));
        let sent = commands(&mut receiver);
        let saves = draft_saves(&sent);
        assert_eq!(saves.last(), Some(&format!("!a={caption}\n\nkept")));
        if is_big {
            app.on_matrix(update(1, 1, BigUploadState::Sent));
        } else {
            app.on_matrix(MatrixEvent::FilesSent(file_sends(&sent)[0]));
        }
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=kept"]);
        assert_eq!(app.composer.text(), "kept");
    }
}
