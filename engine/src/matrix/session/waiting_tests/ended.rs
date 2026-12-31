//! What the app had of files as the server ended the session: the store keeps their number, and the
//! user reads it after the next login.

use super::*;

/// What the user reads after the login, in the window that stays until it is closed; nothing if the
/// worker has said that there is nothing to tell.
async fn reads(alice: &mut Person) -> String {
    alice
        .until("what there is to tell", |app| {
            has_rooms(app) && app.has_heard_what_ended()
        })
        .await;
    assert!(alice.has_told, "the worker said nothing");
    // (Once it was on the screen it counts as told.)
    let me = alice.app.user_id.clone().unwrap();
    alice.app.no_pending_drafts_file(&me);
    loop {
        alice.app.on_tick();
        alice.screen();
        alice.app.on_tick();
        match alice.app.modal.take() {
            // (The server of the test gives out no keys, which the app says sooner or later.)
            Some(Modal::Toast(popup)) if popup.text == crate::verify::KEYS_LOST => {}
            Some(Modal::Toast(popup)) => return popup.text,
            _ => return String::new(),
        }
    }
}

/// A file in each of two message boxes as the server ends the session: for good, or until the user
/// logs in again. The next login tells of both in one sentence, once, also if the app was closed at
/// the login screen.
#[tokio::test(flavor = "multi_thread")]
async fn files_in_the_message_box_are_told_after_the_next_login() {
    const FILES: &str = "Still waiting when the session ended, and not sent: 2 files.";
    for ended in [Ended::ForGood, Ended::Softly] {
        for closed in [false, true] {
            let what = format!("{ended:?}, closed: {closed}");
            let name = what.replace(|c: char| !c.is_ascii_alphanumeric(), "");
            let stage = Stage::new(&format!("files-{name}")).await;
            let mut alice = Person::starts(&stage.root);
            alice.logs_in(&stage.server).await;
            for room in [ROOM, OTHER] {
                alice.app.puts_a_file_in_the_box(room);
            }
            *stage.turns.ended.lock().unwrap() = Some(ended);
            alice.worker.send(MatrixCmd::NudgeSync);
            alice.until("the login screen", at_the_login).await;
            *stage.turns.ended.lock().unwrap() = None;
            if closed {
                alice.quits().await;
                alice = Person::starts(&stage.root);
                alice.until("the login screen", at_the_login).await;
            }
            match ended {
                Ended::ForGood => alice.logs_in(&stage.server).await,
                Ended::Softly => {
                    alice.worker.send(MatrixCmd::ReauthPassword {
                        password: String::from("pw").into(),
                    });
                    alice
                        .until("the rooms", |app| !at_the_login(app) && has_rooms(app))
                        .await;
                }
            }
            assert_eq!(reads(&mut alice).await, FILES, "{what}");
            alice.quits().await;

            // (It would be said once the server has answered, which `reads` waits for.)
            let mut alice = Person::starts(&stage.root);
            assert_eq!(reads(&mut alice).await, "", "{what}: once");
            alice.quits().await;
        }
    }
}

/// The worker looks once more for what "Log out" at the login screen loses, as soon as the store has
/// the last drafts. Where it was given none, nothing of that has changed.
#[tokio::test(flavor = "multi_thread")]
async fn the_worker_does_not_look_again_for_what_is_lost_where_it_was_given_no_draft() {
    let stage = Stage::new("files-no-look").await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.app.puts_a_file_in_the_box(ROOM);
    *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
    alice.worker.send(MatrixCmd::NudgeSync);
    let end = tokio::time::Instant::now() + Duration::from_secs(60);
    let is_noted = loop {
        let event = tokio::time::timeout_at(end, alice.events.recv()).await;
        let event = event.expect("it says so").expect("the worker runs");
        let kept = match &event {
            MatrixEvent::DraftsKept { places, noted, .. } => Some(places.is_empty() && *noted),
            _ => None,
        };
        alice.takes(event);
        if let Some(kept) = kept {
            break kept;
        }
    };
    assert!(is_noted, "it has noted the file, and no draft");
    // (It answers one command after the other, so what it does with that comes before the end.)
    alice.app.shut_down_worker();
    while let Some(event) = alice.events.recv().await {
        let looked = matches!(event, MatrixEvent::Queued { .. });
        assert!(!looked, "it has looked again");
    }
}
