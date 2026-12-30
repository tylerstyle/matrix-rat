use crate::app::App;
use crate::app::big_upload::tests::{
    big, commands, connected, file_sends, key, remote, small, timeline, update,
};
use crate::input::KeyCode;
use crate::matrix::{BigUploadState, MatrixEvent};
use crate::model::{ItemRef, Message};

/// A file in the page's memory is shown as on its way once that takes longer than a second,
/// as one on the disk is. One that waited behind a big upload is in the chat already, and
/// stays there as it goes on, until the message itself is there.
#[test]
fn a_small_file_is_shown_while_it_waits_and_until_its_message_is_there() {
    let (mut app, mut receiver) = connected();
    let labels = |app: &App| -> Vec<String> {
        let messages = app.messages().iter();
        messages.map(Message::sending_label).collect()
    };
    app.on_files(vec![small("notes.txt")]);
    key(&mut app, KeyCode::Enter);
    assert_eq!(file_sends(&commands(&mut receiver)), [1]);
    assert!(app.messages().is_empty());
    app.a_second_passes();
    assert_eq!(labels(&app), ["◌ sending"]);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: 1,
        reason: "notes.txt is too large".to_owned(),
    });
    assert!(app.messages().is_empty());
    app.remove_attachment(0);

    app.on_files(vec![big("film.mp4"), small("notes.txt")]);
    key(&mut app, KeyCode::Enter);
    assert_eq!(labels(&app), ["◌ encrypting…", "◌ waiting"]);
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert_eq!(file_sends(&commands(&mut receiver)), [2]);
    assert_eq!(labels(&app), ["◌ sending"]);
    let number = ItemRef::Transaction("notes".to_owned());
    app.on_matrix(MatrixEvent::FileOfSend {
        send: 2,
        at: 0,
        result: Ok(number.clone()),
    });
    app.on_matrix(MatrixEvent::FilesSent(2));
    assert_eq!(labels(&app), ["◌ sending"]);
    let there = Message {
        item: Some(number),
        ..remote("notes")
    };
    timeline(&mut app, vec![there]);
    assert_eq!(app.messages().len(), 1);
    assert!(app.messages()[0].local.is_none());
}
