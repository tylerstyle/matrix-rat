//! What the app had of files as the server ended the session: the store keeps their number, and the
//! user reads it after the next login.

use super::*;

/// What the user reads after the login, in the window that stays until it is closed; nothing if the
/// rooms are there, the server has answered, and nothing comes for a while.
async fn reads(alice: &mut Person) -> String {
    let read = |app: &App| match &app.modal {
        Some(Modal::Toast(popup)) => popup.text.clone(),
        _ => String::new(),
    };
    let end = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        alice
            .until("the end of the wait", |app| {
                !read(app).is_empty() || tokio::time::Instant::now() > end
            })
            .await;
        // (The server of the test gives out no keys, which the app says sooner or later.)
        if read(&alice.app) != crate::verify::KEYS_LOST {
            break;
        }
        alice.app.modal = None;
    }
    // (Once it was on the screen it counts as told.)
    let me = alice.app.user_id.clone().unwrap();
    alice.app.no_pending_drafts_file(&me);
    alice.screen();
    alice.app.on_tick();
    let text = read(&alice.app);
    alice.app.modal = None;
    text
}

/// Two files in the message box, and a message that waits, as the server ends the session: for good,
/// or until the user logs in again. The next login tells all of it in one sentence, once, also if
/// the app was closed at the login screen.
#[tokio::test(flavor = "multi_thread")]
async fn files_in_the_message_box_are_told_after_the_next_login() {
    const FILES: &str = "ot sent: 2 files.";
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
            let read = reads(&mut alice).await;
            assert!(read.ends_with(FILES), "{what}: {read:?}");
            alice.quits().await;

            let mut alice = Person::starts(&stage.root);
            alice.until("the rooms", has_rooms).await;
            assert_eq!(reads(&mut alice).await, "", "{what}: once");
            alice.quits().await;
        }
    }
}
