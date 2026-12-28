//! A message that is refused because the token is over, just as the session ends for now: it
//! goes out in the next session, and what was written after it behind it.

use super::*;
use crate::files::Source;
use crate::matrix::OutgoingFile;
use crate::picture_metadata::Metadata;

const FILE: &str = "way.txt";

/// What the server refuses.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Refused {
    Text,
    /// A file, already at its upload.
    File,
}

impl Refused {
    /// What stands in the event that is to arrive.
    fn words(self) -> &'static str {
        match self {
            Self::Text => WRITTEN,
            Self::File => FILE,
        }
    }
}

/// A message, or a file, and [`BEGUN`] after it wait for the connection. Once there is one, the
/// server answers the first of them with `status`.
async fn is_refused(name: &str, refused: Refused, status: u16) -> (Stage, Person) {
    let stage = Stage::new(name).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    match refused {
        Refused::Text => alice.writes(WRITTEN),
        Refused::File => alice.worker.send(MatrixCmd::SendFiles {
            send: 1,
            room_id: ROOM.to_owned(),
            files: vec![OutgoingFile::from(Source::Bytes {
                name: FILE.to_owned(),
                mime: "text/plain".to_owned(),
                data: b"to the left"[..].into(),
                video: None,
                small: None,
            })],
            caption: None,
            reply_to: None,
            metadata: Metadata::Keep,
            noted: Vec::new(),
        }),
    }
    alice
        .until("the first to wait", |app| in_the_room(app) == 1)
        .await;
    alice.writes(BEGUN);
    alice
        .until("the second to wait", |app| in_the_room(app) == 2)
        .await;

    *stage.turns.refuses_one.lock().unwrap() = Some(status);
    stage.connected(true);
    alice.worker.send(MatrixCmd::NudgeSync);
    (stage, alice)
}

fn in_the_room(app: &App) -> usize {
    app.rooms.iter().map(|room| room.messages.len()).sum()
}

/// The login is in the same run, or after the app was `closed` at the login screen.
async fn goes_out_after_the_login(refused: Refused, closed: bool) {
    let name = format!("token-{refused:?}-{closed}");
    let (stage, mut alice) = is_refused(&name, refused, 401).await;
    alice.until("the login screen", at_the_login).await;
    if closed {
        alice.quits().await;
        alice = Person::starts(&stage.root);
        alice.until("the login screen", at_the_login).await;
    }
    assert!(stage.turns.taken.lock().unwrap().is_empty());
    *stage.turns.ended.lock().unwrap() = None;
    alice.worker.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    // Nobody touches them.
    alice.until("both to go out", |_| stage.has(BEGUN)).await;
    let taken = stage.turns.taken.lock().unwrap().clone();
    let [first, second] = &taken[..] else {
        panic!("{refused:?}, closed: {closed}: {} arrived", taken.len());
    };
    assert!(first.contains(refused.words()) && second.contains(BEGUN));
    alice.quits().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_refused_with_an_old_token_goes_out_after_the_login() {
    for closed in [false, true] {
        goes_out_after_the_login(Refused::Text, closed).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_refused_with_an_old_token_goes_out_after_the_login() {
    for closed in [false, true] {
        goes_out_after_the_login(Refused::File, closed).await;
    }
}

/// What the server does not want for itself waits for the user, at the next start as well.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_refused_for_itself_waits_for_the_user_at_the_next_start() {
    let failed = |app: &App| {
        let mut messages = app.rooms.iter().flat_map(|room| &room.messages);
        messages.any(|message| message.body == WRITTEN && message.state == SendState::Failed)
    };
    let (stage, mut alice) = is_refused("for-itself", Refused::Text, 403).await;
    alice.until("the refusal", failed).await;
    alice.quits().await;

    let mut alice = Person::starts(&stage.root);
    alice.until("the rooms", has_rooms).await;
    alice.opens(ROOM);
    alice.until("the refused message", failed).await;
    // The queues are on: another room sends.
    alice.opens(OTHER);
    alice.writes(AFTER_IT);
    alice
        .until("the other room to send", |_| stage.has(AFTER_IT))
        .await;
    assert_eq!(stage.turns.taken.lock().unwrap().len(), 1);
    alice.opens(ROOM);
    alice.until("the refused message", failed).await;
    alice.quits().await;
}
