//! Messages that were begun and not sent as the server ended the session: they are drafts again
//! after the next login, each where it was, and a logout says how many it drops.

use super::super::login_again::commit_preserved_reauth;
use super::super::new_login::Login;
use super::super::tests::logged_in_target;
use super::super::{mark_soft_logout, open_state_store};
use super::*;
use crate::matrix::drafts::list::{Ask, all_in};
use crate::matrix::saving::Saving;

const ELSEWHERE: &str = "a word about the other one";
const IN_THREAD: &str = "half an answer";
const THREAD: &str = "$thread:localhost";

/// The drafts in the store of the session at `root`, by room and thread. (The app is closed.)
pub(super) async fn drafts_at(root: &Path) -> Vec<(Place, String)> {
    let paths = worker_paths(root, "app");
    let passphrase = read_saved(&DISK, &paths).unwrap().passphrase.unwrap();
    let store = open_state_store(&paths, &passphrase).await.unwrap();
    let store = store.expect("there is one");
    let soon = crate::time::Instant::now() + Duration::from_secs(60);
    let found = all_in(&store, Vec::new(), Ask::All, soon).await.unwrap();
    let mut drafts = found.drafts;
    store.close().await.unwrap();
    drafts.sort();
    drafts
}

fn all_three() -> Vec<(Place, String)> {
    let thread = Some(THREAD.to_owned());
    let mut all = vec![
        ((ROOM.to_owned(), None), BEGUN.to_owned()),
        ((ROOM.to_owned(), thread), IN_THREAD.to_owned()),
        ((OTHER.to_owned(), None), ELSEWHERE.to_owned()),
    ];
    all.sort();
    all
}

/// Alice has begun a message in each of the two rooms and in a thread, and starts the app again,
/// which opens the second room.
pub(super) async fn has_begun_three(name: &str) -> (Stage, Person) {
    let stage = Stage::new(name).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    alice.types(BEGUN);
    alice.opens(OTHER);
    alice.types(ELSEWHERE);
    alice.opens(ROOM);
    alice.worker.send(MatrixCmd::InThread {
        root: THREAD.to_owned(),
        command: Box::new(MatrixCmd::SaveDraft {
            room_id: ROOM.to_owned(),
            text: IN_THREAD.to_owned(),
            below_stored: false,
            tell: false,
        }),
    });
    alice.quits().await;
    assert_eq!(drafts_at(&stage.root).await, all_three());

    let mut alice = Person::starts(&stage.root);
    alice.app.set_reopen_room(OTHER.to_owned());
    alice.until("the rooms", has_rooms).await;
    assert_eq!(alice.app.open_room_id(), Some(OTHER));
    (stage, alice)
}

/// Drafts that nobody has looked at since the start are in the store alone, which a login on a
/// new device sets aside: they come back all the same, each once, and nothing is said of them.
/// So they do if the app was closed at the login screen (and wrote no drafts file, as a page
/// that is loaded anew does not); if the login gets another device than the one it asked for;
/// and after another account, which sees nothing of them.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_of_conversations_that_were_not_opened_come_back_after_the_end() {
    for way in ["at once", "restart", "another device", "after bob"] {
        let name = format!("begun-{}", way.replace(' ', "-"));
        let (stage, mut alice) = has_begun_three(&name).await;
        if way == "another device" {
            *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
            alice.worker.send(MatrixCmd::NudgeSync);
            alice.until("the login screen", at_the_login).await;
            *stage.turns.ended.lock().unwrap() = None;
            stage.turns.forgets_devices.store(true, Ordering::SeqCst);
            alice.worker.send(MatrixCmd::ReauthPassword {
                password: String::from("pw").into(),
            });
            alice
                .until("the rooms", |app| !at_the_login(app) && has_rooms(app))
                .await;
        } else {
            alice.is_logged_out(&stage).await;
            if way == "restart" {
                alice.quits().await;
                alice = Person::starts(&stage.root);
                alice.until("the login screen", at_the_login).await;
            }
            if way == "after bob" {
                alice.asks_to_log_in("bob", &stage.server);
                alice.until("the rooms", has_rooms).await;
                alice.opens(ROOM);
                alice.writes(AFTER_IT);
                alice
                    .until("the message to go out", |_| stage.has(AFTER_IT))
                    .await;
                alice.is_logged_out(&stage).await;
            }
            alice.logs_in(&stage.server).await;
        }
        assert!(!alice.screen().contains("waiting"), "{way}");
        alice.has_drafted(ROOM, BEGUN).await;
        alice.has_drafted(OTHER, ELSEWHERE).await;
        alice.quits().await;
        assert_eq!(drafts_at(&stage.root).await, all_three(), "{way}");

        // At the next start they are drafts like any other: what is sent does not come again.
        let mut alice = Person::starts(&stage.root);
        alice.until("the rooms", has_rooms).await;
        alice.has_drafted(ROOM, BEGUN).await;
        // (That the server has it is not enough: until its answer is there the text waits in the
        // send queue, and would come back from there.)
        stage.turns.answers_late.store(true, Ordering::SeqCst);
        alice.sends().await;
        alice.until("it to go out", |app| is_sent(app, BEGUN)).await;
        stage.turns.answers_late.store(false, Ordering::SeqCst);
        alice.is_logged_out(&stage).await;
        alice.logs_in(&stage.server).await;
        alice.has_drafted(OTHER, ELSEWHERE).await;
        alice.quits().await;
        let left = drafts_at(&stage.root).await;
        let texts: Vec<&str> = left.iter().map(|(_, text)| &**text).collect();
        assert_eq!(texts.len(), 2, "{way}");
        assert!(
            !texts.contains(&BEGUN) && texts.contains(&IN_THREAD),
            "{way}"
        );
        let taken = stage.turns.taken.lock().unwrap().clone();
        let once = taken.iter().filter(|it| it.contains(BEGUN));
        assert_eq!(once.count(), 1, "{way}");
    }
}

/// "Log out" in the settings names the drafts of all rooms and threads, though two of the three
/// were not opened since the start, and counts as they are written, sent and deleted. So it does
/// at the login screen once the session has expired, also at the next start there.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_names_all_drafts_before_it_and_at_the_login_screen() {
    let (stage, mut alice) = has_begun_three("named").await;
    let says = async |alice: &mut Person, words: &str| {
        alice.app.perform(Action::OpenSettings);
        alice
            .until("the answer", |app| app.queued.is_answered())
            .await;
        let losses = alice.app.logout_losses().unwrap_or_default();
        // (From its beginning: a message that waits as well would stand before the drafts.)
        assert!(losses.starts_with(words), "{losses}");
        alice.app.modal = None;
    };
    says(&mut alice, "3 drafts are not sent yet").await;
    alice.has_drafted(OTHER, ELSEWHERE).await;
    says(&mut alice, "3 drafts are not sent yet").await;
    // (Until the server's answer is there it still waits.)
    stage.turns.answers_late.store(true, Ordering::SeqCst);
    alice.sends().await;
    alice
        .until("it to go out", |app| is_sent(app, ELSEWHERE))
        .await;
    stage.turns.answers_late.store(false, Ordering::SeqCst);
    says(&mut alice, "2 drafts are not sent yet").await;
    alice.types("one more");
    says(&mut alice, "3 drafts are not sent yet").await;

    *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
    alice.worker.send(MatrixCmd::NudgeSync);
    for start in 0..2 {
        alice.until("the login screen", at_the_login).await;
        alice
            .until("the answer", |app| app.queued.is_answered())
            .await;
        let says = alice.app.logout_offer();
        assert!(
            says.contains("3 drafts are not sent yet"),
            "{start}: {says}"
        );
        alice.quits().await;
        alice = Person::starts(&stage.root);
    }
    alice.quits().await;
}

/// What is written or deleted as the session expires reaches its store only at the login screen.
/// The worker looks once more after that, and says where there are drafts now.
#[tokio::test(flavor = "multi_thread")]
async fn the_worker_counts_the_last_drafts_at_the_login_screen_too() {
    let (stage, mut alice) = has_begun_three("counted-last").await;
    alice.has_drafted(ROOM, BEGUN).await;
    alice.app.after_a_pause();
    *stage.turns.ended.lock().unwrap() = Some(Ended::Softly);
    alice.app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    alice.worker.send(MatrixCmd::NudgeSync);
    let (mut kept, mut said) = (false, None);
    let end = tokio::time::Instant::now() + Duration::from_secs(60);
    while said.is_none() {
        let event = tokio::time::timeout_at(end, alice.events.recv()).await;
        let event = event.expect("it says so").expect("the worker runs");
        match &event {
            MatrixEvent::DraftsKept { .. } => kept = true,
            MatrixEvent::Queued { drafts, .. } if kept => said = Some(drafts.clone()),
            _ => {}
        }
        alice.takes(event);
    }
    let mut said = said.unwrap_or_default();
    said.sort();
    let mut left: Vec<Place> = all_three().into_iter().map(|(place, _)| place).collect();
    left.retain(|place| *place != (ROOM.to_owned(), None));
    assert_eq!(said, left);
    let says = alice.app.logout_offer();
    assert!(says.contains("2 drafts are not sent yet"), "{says}");
    alice.quits().await;
}

/// What was typed or deleted just as the session ended is so after the next login, though the
/// store had not heard of it, and though the app was closed at the login screen without a
/// drafts file.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_words_before_the_end_are_the_ones_that_come_back() {
    let (stage, mut alice) = has_begun_three("last-words").await;
    alice.has_drafted(OTHER, ELSEWHERE).await;
    alice.has_drafted(ROOM, BEGUN).await;
    alice.app.after_a_pause();
    *stage.turns.ended.lock().unwrap() = Some(Ended::ForGood);
    alice.opens(OTHER);
    alice.types(", and more");
    alice.opens(ROOM);
    alice.app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(alice.app.composer.text(), "");
    alice.is_logged_out(&stage).await;
    alice.quits().await;

    let mut alice = Person::starts(&stage.root);
    alice.until("the login screen", at_the_login).await;
    alice.logs_in(&stage.server).await;
    alice
        .has_drafted(OTHER, &format!("{ELSEWHERE}, and more"))
        .await;
    alice.quits().await;
    let mut left = drafts_at(&stage.root).await;
    left.sort();
    let mut stays = all_three();
    stays.retain(|(place, _)| *place != (ROOM.to_owned(), None));
    for (place, text) in &mut stays {
        if *place == (OTHER.to_owned(), None) {
            text.push_str(", and more");
        }
    }
    stays.sort();
    assert_eq!(left, stays, "one was deleted");
}

/// As the session ends the app lets go of the drafts that its store has, and of no other: where
/// nothing could be written that says so, nobody would bring them back from there. After that the
/// app has them itself, as ever.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_keeps_its_drafts_where_the_end_could_not_be_recorded() {
    for ended in [Ended::ForGood, Ended::Softly] {
        for damaged in [false, true] {
            let (stage, mut alice) = has_begun_three("not-recorded").await;
            alice.has_drafted(OTHER, ELSEWHERE).await;
            alice.has_drafted(ROOM, BEGUN).await;
            alice.app.after_a_pause();
            alice.types(", and more");
            if damaged {
                let file = worker_paths(&stage.root, "app").session_file();
                std::fs::remove_file(&file).unwrap();
                // (Nor can one be written there.)
                std::fs::create_dir(&file).unwrap();
            }
            *stage.turns.ended.lock().unwrap() = Some(ended);
            alice.worker.send(MatrixCmd::NudgeSync);
            alice.until("the login screen", at_the_login).await;
            // Until it stops the worker says what became of the drafts.
            alice.worker.send(MatrixCmd::Shutdown);
            while let Some(event) = alice.events.recv().await {
                alice.takes(event);
            }
            let me = alice.app.user_id.clone();
            let here = alice
                .app
                .drafts_here(me.as_deref().or(Some("@alice:localhost")));
            let its = here.iter().filter(|(_, is_one)| *is_one);
            let mut its: Vec<&str> = its.map(|((room, _), _)| room.as_str()).collect();
            its.sort_unstable();
            // (The store stays for a login again: then the app keeps what that lacks.)
            let kept: &[&str] = match (damaged, ended) {
                (false, _) => &[],
                (true, Ended::ForGood) => &[OTHER, ROOM],
                (true, Ended::Softly) => &[ROOM],
            };
            assert_eq!(its, kept, "{damaged}");
        }
    }
}

/// The drafts of an old store come back too if this build saw its session end. A login again
/// that keeps the device makes it a running session: nothing says so any more, for an older
/// build may be the one that sees it end.
#[tokio::test]
async fn a_store_gives_its_drafts_only_where_its_end_was_seen() {
    let paths = temp_paths("gives-drafts");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let gives = || read_saved(&DISK, &paths).unwrap().gives_drafts;
    let client = logged_in("DEV1").await;
    let active = commit_fresh_session(&paths, client, &options, &keyring).await;
    let active = active.unwrap();
    assert!(!gives());
    mark_soft_logout(&paths, &active).await.unwrap();
    assert!(gives());
    end(&paths, active).await;
    let RestoreOutcome::NeedReauth {
        passphrase,
        in_keyring,
        ..
    } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("the soft logout asks for no login again");
    };
    assert!(gives(), "it still waits for that");
    let again = commit_preserved_reauth(
        &paths,
        Login::of(&logged_in("DEV1").await).unwrap(),
        &passphrase,
        in_keyring,
        None,
        &options,
        &keyring,
        None,
        &Saving::default(),
    )
    .await;
    end(&paths, again.unwrap()).await;
    assert!(!gives(), "it goes on");

    // Set aside by the next login: once as it is, and once ended.
    for (ended, device, gives) in [
        (None, "DEV2", vec![false]),
        (Some("DEV2"), "DEV3", vec![false, true]),
    ] {
        if let Some(ended) = ended {
            mark_ended(&DISK, &paths, Some(logged_in_target(ended)));
        }
        let client = logged_in(device).await;
        let active = commit_fresh_session(&paths, client, &options, &keyring).await;
        end(&paths, active.unwrap()).await;
        let queues = left_queues(&paths, "@alice:localhost").await;
        let all: Vec<bool> = queues.iter().map(|left| left.gives_drafts).collect();
        assert_eq!(all, gives);
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
