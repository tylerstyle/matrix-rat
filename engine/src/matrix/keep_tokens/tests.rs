use std::time::Duration;

use anyhow::anyhow;
use matrix_sdk::SessionChange;

use super::{
    TOKENS_RETRY, TokenWrites, TokensSave, keep_tokens_saved, keep_tokens_saved_with_initial,
    save_unless_fenced,
};
use crate::matrix::MatrixEvent;
use crate::matrix::fence::Unfenced;

/// A4-5(b): A panic inside `token_saver` is observed by its supervisor, respawns with
/// backoff, saves immediately on recovery, and continues saving subsequent refreshes.
#[tokio::test]
async fn token_saver_panic_triggers_supervised_restart_and_saves_tokens() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static FAST: [Duration; 3] = [
        Duration::from_millis(5),
        Duration::from_millis(5),
        Duration::from_millis(5),
    ];

    let (tx, _) = tokio::sync::broadcast::channel::<SessionChange>(8);
    let saves = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::new(AtomicUsize::new(0));

    let tx_spawn = tx.clone();
    let saves_spawn = Arc::clone(&saves);
    let attempts_spawn = Arc::clone(&attempts);
    let mut sup = crate::reply_guard::SupervisedTask::with_backoffs(
        "session::token_saver",
        &FAST,
        move |set, save_now| {
            let rx = tx_spawn.subscribe();
            let saves = Arc::clone(&saves_spawn);
            let attempts = Arc::clone(&attempts_spawn);
            set.spawn(keep_tokens_saved_with_initial(
                rx,
                save_now,
                Unfenced::never(),
                move || {
                    let saves = Arc::clone(&saves);
                    let attempts = Arc::clone(&attempts);
                    async move {
                        let n = attempts.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            panic!("synthetic token_saver panic");
                        }
                        saves.fetch_add(1, Ordering::SeqCst);
                        TokensSave::Saved
                    }
                },
                |_| {},
                TOKENS_RETRY,
            ));
        },
    );

    // Trigger the first token refresh -> panics inside run #1.
    tx.send(SessionChange::TokensRefreshed).unwrap();
    // Step 1 observes panic and arms backoff.
    sup.step().await;
    assert_eq!(sup.restarts(), 1);
    assert_eq!(saves.load(Ordering::SeqCst), 0);

    // Step 2 sleeps the backoff and respawns with `save_now = true` (saving immediately).
    sup.step().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while saves.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("respawned token_saver must save immediately on recovery");

    // A subsequent refresh is also saved by the respawned task.
    tx.send(SessionChange::TokensRefreshed).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while saves.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("respawned token_saver must handle subsequent refreshes");

    sup.shutdown().await;
}

/// A failed save of refreshed tokens is said, and tried again on a timer until it
/// works (C3-10); a save that works is said once, and nothing more until the next
/// failure.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_token_save_is_said_and_tried_again_until_it_works() {
    use std::sync::{Arc, Mutex};
    let (news, changes) = tokio::sync::broadcast::channel(4);
    // Taken from the end: fails twice, then works; later fails once, then works.
    use TokensSave::{Failed, Saved};
    let results = Arc::new(Mutex::new(vec![Saved, Failed, Saved, Failed, Failed]));
    let told = Arc::new(Mutex::new(Vec::new()));
    let saver = tokio::spawn(keep_tokens_saved(
        changes,
        {
            let results = results.clone();
            move || std::future::ready(results.lock().unwrap().pop().unwrap_or(Saved))
        },
        {
            let told = told.clone();
            move |saved| told.lock().unwrap().push(saved)
        },
        Duration::from_millis(20),
    ));
    let wait_for = |count: usize| {
        let told = told.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                while told.lock().unwrap().len() < count {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("told in time");
        }
    };
    news.send(SessionChange::TokensRefreshed).unwrap();
    // Failed: said; tried again by itself, failed, tried again, worked: said.
    wait_for(2).await;
    assert_eq!(*told.lock().unwrap(), [false, true]);
    assert_eq!(results.lock().unwrap().len(), 2, "three saves so far");
    // Once saved, it waits for news; the next failure is said again.
    news.send(SessionChange::TokensRefreshed).unwrap();
    wait_for(4).await;
    assert_eq!(*told.lock().unwrap(), [false, true, false, true]);
    drop(news);
    tokio::time::timeout(Duration::from_secs(5), saver)
        .await
        .expect("ends with its news")
        .unwrap();
    assert_eq!(
        format!("{:?}", MatrixEvent::SessionSaved(false)),
        "SessionSaved(false)"
    );
}

/// A token saver behind a write fence that is up, with news of refreshed tokens.
struct FencedSaver {
    news: tokio::sync::broadcast::Sender<SessionChange>,
    fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    saves: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    told: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    again: tokio::sync::watch::Sender<bool>,
    saver: tokio::task::JoinHandle<()>,
}

impl FencedSaver {
    fn start() -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let (news, changes) = tokio::sync::broadcast::channel(4);
        let fenced = Arc::new(AtomicBool::new(true));
        let saves = Arc::new(AtomicUsize::new(0));
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let again = tokio::sync::watch::Sender::new(true);
        let saver = tokio::spawn(keep_tokens_saved_with_initial(
            changes,
            false,
            Unfenced::of(&again),
            {
                let (fenced, saves) = (fenced.clone(), saves.clone());
                move || {
                    let (fenced, saves) = (fenced.clone(), saves.clone());
                    save_unless_fenced(move || fenced.load(Ordering::SeqCst), async move {
                        saves.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                }
            },
            {
                let told = told.clone();
                move |saved| told.lock().unwrap().push(saved)
            },
            TOKENS_RETRY,
        ));
        news.send(SessionChange::TokensRefreshed).unwrap();
        Self {
            news,
            fenced,
            saves,
            told,
            again,
            saver,
        }
    }

    fn saves(&self) -> usize {
        self.saves.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn fence_down(&self) {
        self.fenced
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// The saver ends with the news.
    async fn end(self) {
        drop(self.news);
        self.saver.await.unwrap();
    }
}

/// Tokens refreshed while the write fence is up are still to be saved: once, at the next
/// try after the fence is down, and at once when a resume asks for it. The user is told
/// of no failure, as nothing failed.
#[tokio::test(start_paused = true)]
async fn a_save_the_fence_put_off_is_made_once_when_the_fence_is_down() {
    for asked in [false, true] {
        let saver = FencedSaver::start();
        // Between two tries, so that none is due at the same time as a check here.
        tokio::time::sleep(TOKENS_RETRY * 5 + TOKENS_RETRY / 2).await;
        assert_eq!(saver.saves(), 0, "fenced: nothing is saved");
        assert!(
            saver.told.lock().unwrap().is_empty(),
            "and no failure is told"
        );

        saver.fence_down();
        if asked {
            saver.again.send_replace(false);
            tokio::time::sleep(Duration::from_millis(1)).await;
        } else {
            tokio::time::sleep(TOKENS_RETRY).await;
        }
        assert_eq!(saver.saves(), 1, "asked: {asked}");
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        assert_eq!(saver.saves(), 1, "saved once, not again");
        assert_eq!(*saver.told.lock().unwrap(), [true]);
        saver.end().await;
    }
}

/// After a long freeze the time to try again is over at the moment the resume asks: one
/// save answers both. (Many times over, as the two would otherwise take turns by chance.)
#[tokio::test(start_paused = true)]
async fn a_resume_at_the_time_of_the_next_try_saves_once() {
    for _ in 0..64 {
        let saver = FencedSaver::start();
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        saver.fence_down();
        saver.again.send_replace(false);
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        assert_eq!(saver.saves(), 1);
        saver.end().await;
    }
}

/// A resume with nothing to make up for saves nothing: another page may have refreshed
/// the tokens while this one was frozen.
#[tokio::test(start_paused = true)]
async fn a_resume_after_which_no_save_is_owed_saves_nothing() {
    let saver = FencedSaver::start();
    saver.fence_down();
    tokio::time::sleep(TOKENS_RETRY * 2).await;
    assert_eq!(saver.saves(), 1, "the refreshed tokens");
    saver.again.send_replace(false);
    tokio::time::sleep(TOKENS_RETRY * 5).await;
    assert_eq!(saver.saves(), 1, "nothing was put off");
    // The next news is saved as ever.
    saver.news.send(SessionChange::TokensRefreshed).unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(saver.saves(), 2);
    saver.end().await;
}

/// The fence comes up while a save waits for its turn, and the save is refused for it:
/// put off, not failed. A save refused without a fence did fail.
#[tokio::test]
async fn a_save_refused_because_the_fence_came_up_is_not_a_failed_one() {
    use std::sync::atomic::{AtomicBool, Ordering};

    for (comes_up, outcome) in [(true, TokensSave::Fenced), (false, TokensSave::Failed)] {
        let fenced = AtomicBool::new(false);
        let save = async {
            fenced.store(comes_up, Ordering::SeqCst);
            Err(anyhow!("refused"))
        };
        assert_eq!(
            save_unless_fenced(|| fenced.load(Ordering::SeqCst), save).await,
            outcome
        );
    }
}

/// The end of a session waits for a write that is under way, and none begins after.
#[tokio::test]
async fn no_write_of_tokens_outlasts_its_session() {
    let writes = TokenWrites::default();
    let turn = writes.turn().await.unwrap();
    let mut end = Box::pin(writes.end());
    let waits = tokio::time::timeout(Duration::from_millis(50), &mut end).await;
    assert!(waits.is_err());
    drop(turn);
    end.await;
    assert!(writes.turn().await.is_none());
}

#[tokio::test]
async fn respawned_token_saver_emits_session_saved_true_on_initial_good_save() {
    use std::sync::{Arc, Mutex};

    let (news, changes) = tokio::sync::broadcast::channel(4);
    let told = Arc::new(Mutex::new(Vec::new()));
    let told_clone = Arc::clone(&told);
    let saver = tokio::spawn(keep_tokens_saved_with_initial(
        changes,
        true,
        Unfenced::never(),
        || std::future::ready(TokensSave::Saved),
        move |saved| told_clone.lock().unwrap().push(saved),
        Duration::from_millis(20),
    ));
    tokio::time::timeout(Duration::from_secs(2), async {
        while told.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial good save on respawned saver must emit SessionSaved(true)");
    assert_eq!(*told.lock().unwrap(), vec![true]);
    drop(news);
    saver.await.unwrap();
}
