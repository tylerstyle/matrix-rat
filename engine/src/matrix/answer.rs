//! Work that owes an answer: do this, and answer whatever happens.
//!
//! The app waits for the answer to what it asks the worker for: a window says "Loading…", a
//! button stays grey. So the task that does the work has to answer in every case, also if the
//! work panics, or if it has a limit of time and does not keep it.
//!
//! The work only returns what came of it. [`answer`] tells that to who waits ([`Listener`]), or
//! what the caller gives for the case that it panicked; [`answer_within`] does the same with a
//! limit. Told is in one place, outside of the work, and with nothing to wait for in between:
//! that is why there is one answer and never two. Before it goes out the work is dropped, with
//! everything it holds: who is asked again upon the answer finds nothing still marked as busy.
//!
//! Work that is cancelled (its task is aborted: the session ends, or the user asked for
//! something else) says nothing.
//!
//! For work that says more than one thing, and says it itself, there is [`watch`]; for a result
//! that goes on to be used here, [`caught`] and [`caught_within`].
//!
//! A limit or a catch stands around the work alone, never around what is still to be put in order
//! once it is done: the server is asked for how it is now, something is cleared away. If that got
//! stuck within the same limit, something the server has done would be told as failed. It has a
//! limit and a catch of its own, outside of the other, with [`afterwards`].
//!
//! In the browser a panic ends the whole program, which says so itself (see [`crate::crash`]):
//! there only the limit does something.

use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use super::{MatrixEvent, MatrixEventTx};
use crate::crash::catch_unwind_future;
use crate::logsafe;
use crate::rt;

/// Who waits for an answer: the app, or another task of the worker.
pub(super) trait Listener {
    type Answer;

    /// If nobody listens any more, the app or the session is closing: nothing is done then.
    fn tell(&self, answer: Self::Answer);
}

impl Listener for MatrixEventTx {
    type Answer = MatrixEvent;

    fn tell(&self, answer: MatrixEvent) {
        let _ = self.send(answer);
    }
}

impl<T> Listener for UnboundedSender<T> {
    type Answer = T;

    fn tell(&self, answer: T) {
        let _ = self.send(answer);
    }
}

/// Why there is no result of the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Missed {
    Panicked,
    /// It did not end within its limit, and was given up.
    Late,
}

/// Does `work` and tells `to` what came of it, once: `event` makes the answer of its result, or
/// of `panicked`.
///
/// `label` names the work in the log, which gets nothing else of a panic: its text may quote
/// what it is about.
pub(super) fn answer<R, L: Listener>(
    label: &'static str,
    to: L,
    event: impl FnOnce(R) -> L::Answer,
    panicked: R,
    work: impl Future<Output = R>,
) -> impl Future<Output = ()> {
    let result = caught(label, panicked, work);
    async move { to.tell(event(result.await)) }
}

/// [`answer`], where `work` is given up once it took `limit`. `missed` says what is told then,
/// and after a panic.
pub(super) fn answer_within<R, L: Listener>(
    label: &'static str,
    limit: Duration,
    to: L,
    event: impl FnOnce(R) -> L::Answer,
    missed: impl FnOnce(Missed) -> R,
    work: impl Future<Output = R>,
) -> impl Future<Output = ()> {
    let result = caught_within(label, limit, missed, work);
    async move { to.tell(event(result.await)) }
}

/// Does `work`, which tells `to` by itself what it finds, as a list that is kept up to date or a
/// search that finds one thing after the other. Only if it panics, `stopped` is told: that no
/// more comes.
pub(super) fn watch<L: Listener>(
    label: &'static str,
    to: L,
    stopped: L::Answer,
    work: impl Future<Output = ()>,
) -> impl Future<Output = ()> {
    let ended = caught(label, false, async move {
        work.await;
        true
    });
    async move {
        if !ended.await {
            to.tell(stopped);
        }
    }
}

/// What `work` returns, or `panicked` if it does.
pub(super) fn caught<R>(
    label: &'static str,
    panicked: R,
    work: impl Future<Output = R>,
) -> impl Future<Output = R> {
    let result = kept(label, work);
    async move { result.await.unwrap_or(panicked) }
}

/// What `work` returns, or what `missed` says instead if it panics or takes longer than `limit`.
pub(super) fn caught_within<R>(
    label: &'static str,
    limit: Duration,
    missed: impl FnOnce(Missed) -> R,
    work: impl Future<Output = R>,
) -> impl Future<Output = R> {
    // The clock is inside of what is caught: work that is given up is dropped there, and that
    // may panic too.
    let result = kept(label, async move { rt::timeout(limit, work).await });
    async move {
        match result.await {
            Some(Ok(result)) => result,
            Some(Err(_)) => {
                tracing::warn!(
                    task = label,
                    why = %logsafe::TIMED_OUT,
                    "request task was given up"
                );
                missed(Missed::Late)
            }
            None => missed(Missed::Panicked),
        }
    }
}

/// Does `step`, which follows work that is done, and has no say in what is told of that: a panic,
/// or more time than `limit`, only gets a line in the log.
pub(super) fn afterwards(
    label: &'static str,
    limit: Duration,
    step: impl Future<Output = ()>,
) -> impl Future<Output = ()> {
    caught_within(label, limit, |_| (), step)
}

/// What `work` returns, or `None` if it panicked. It is dropped by then.
///
/// It lies on the heap from here on: a future of the SDK can be some 13 KB, and each function it
/// is handed through would hold it once more.
fn kept<R>(label: &'static str, work: impl Future<Output = R>) -> impl Future<Output = Option<R>> {
    let work = Box::pin(catch_unwind_future(work));
    async move {
        let result = work.await.ok();
        if result.is_none() {
            tracing::warn!(task = label, "request task panicked");
        }
        result
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::matrix::matrix_event_channel;
    use crate::reply_guard::ReplyOnDrop;
    use crate::rt::sleep;

    const LIMIT: Duration = Duration::from_secs(30);

    /// A panic that no `unreachable` warning follows.
    async fn panicking<R>() -> R {
        tokio::task::yield_now().await;
        panic!("a secret")
    }

    /// Everything told to `told` until its last sender is gone.
    async fn all<T>(mut told: tokio::sync::mpsc::UnboundedReceiver<T>) -> Vec<T> {
        let mut answers = Vec::new();
        while let Some(answer) = told.recv().await {
            answers.push(answer);
        }
        answers
    }

    #[tokio::test(start_paused = true)]
    async fn what_came_of_the_work_is_told_once() {
        let (to, told) = unbounded_channel();
        answer("test", to.clone(), |n| ("made", n), 0, async { 7 }).await;
        let work = async {
            sleep(LIMIT / 2).await;
            8
        };
        answer_within("test", LIMIT, to, |n| ("in time", n), |_| 0, work).await;
        assert_eq!(all(told).await, [("made", 7), ("in time", 8)]);
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_panics_is_answered_once_all_the_same() {
        let (to, told) = unbounded_channel();
        answer(
            "test",
            to.clone(),
            |n| n,
            None,
            panicking::<Option<Missed>>(),
        )
        .await;
        answer_within("test", LIMIT, to, |n| n, Some, panicking()).await;
        assert_eq!(all(told).await, [None, Some(Missed::Panicked)]);
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_takes_too_long_is_given_up_and_answered_once() {
        let (to, told) = unbounded_channel();
        let began = tokio::time::Instant::now();
        answer_within("test", LIMIT, to, |n| n, Some, std::future::pending()).await;
        assert_eq!(began.elapsed(), LIMIT);
        assert_eq!(all(told).await, [Some(Missed::Late)]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_is_there_when_the_time_is_over_counts() {
        let (to, told) = unbounded_channel();
        let work = async {
            sleep(LIMIT).await;
            None
        };
        answer_within("test", LIMIT, to, |n| n, Some, work).await;
        assert_eq!(all(told).await, [None]);
    }

    /// Whoever waits for it goes on, with what was done before.
    #[tokio::test(start_paused = true)]
    async fn a_step_that_follows_ends_whatever_becomes_of_it() {
        let began = tokio::time::Instant::now();
        afterwards("test", LIMIT, panicking()).await;
        assert_eq!(began.elapsed(), Duration::ZERO);
        afterwards("test", LIMIT, std::future::pending()).await;
        assert_eq!(began.elapsed(), LIMIT);
        let done = AtomicBool::new(false);
        afterwards("test", LIMIT, async { done.store(true, Ordering::SeqCst) }).await;
        assert!(done.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_panics_as_it_is_given_up_is_answered_once() {
        let (to, told) = unbounded_channel();
        let work = async {
            let _held = ReplyOnDrop::new(|| panic!("a secret"));
            std::future::pending().await
        };
        answer_within("test", LIMIT, to, |n| n, Some, work).await;
        assert_eq!(all(told).await, [Some(Missed::Panicked)]);
    }

    /// The session ends, or something else is asked for: the task is aborted.
    #[tokio::test]
    async fn work_that_is_cancelled_says_nothing_and_lets_go_of_what_it_holds() {
        let (to, told) = unbounded_channel();
        let busy = Arc::new(AtomicBool::new(false));
        for limit in [None, Some(LIMIT)] {
            let (to, held) = (to.clone(), busy.clone());
            let (started, running) = tokio::sync::oneshot::channel();
            let work = async move {
                held.store(true, Ordering::SeqCst);
                let _held = ReplyOnDrop::new(move || held.store(false, Ordering::SeqCst));
                started.send(()).unwrap();
                std::future::pending::<Option<Missed>>().await
            };
            let task = match limit {
                None => tokio::spawn(answer("test", to, |n| n, None, work)),
                Some(limit) => tokio::spawn(answer_within("test", limit, to, |n| n, Some, work)),
            };
            running.await.unwrap();
            assert!(busy.load(Ordering::SeqCst));
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(!busy.load(Ordering::SeqCst), "it still counts as busy");
        }
        drop(to);
        assert_eq!(all(told).await, []);
    }

    /// Who hears that it is done, and asks for it again at once.
    struct AsksAgain(Arc<AtomicBool>);

    impl Listener for AsksAgain {
        type Answer = &'static str;

        fn tell(&self, answer: &'static str) {
            assert!(!self.0.load(Ordering::SeqCst), "still busy: {answer}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_work_holds_is_let_go_before_the_answer_goes_out() {
        let busy = Arc::new(AtomicBool::new(false));
        let work = |end: &'static str| {
            let busy = busy.clone();
            async move {
                busy.store(true, Ordering::SeqCst);
                let _held = ReplyOnDrop::new(move || busy.store(false, Ordering::SeqCst));
                match end {
                    "panicked" => panicking().await,
                    "late" => std::future::pending().await,
                    _ => {}
                }
                end
            }
        };
        let to = || AsksAgain(busy.clone());
        let missed = |missed| match missed {
            Missed::Panicked => "panicked",
            Missed::Late => "late",
        };
        for end in ["done", "panicked"] {
            answer("test", to(), |it| it, "panicked", work(end)).await;
        }
        for end in ["done", "panicked", "late"] {
            answer_within("test", LIMIT, to(), |it| it, missed, work(end)).await;
        }
    }

    #[tokio::test]
    async fn work_that_tells_by_itself_is_only_spoken_for_if_it_panics() {
        for panics in [false, true] {
            let (to, told) = unbounded_channel();
            let tells = to.clone();
            watch("test", to, "stopped", async move {
                tells.tell("one");
                tells.tell("two");
                drop(tells);
                if panics {
                    panicking::<()>().await;
                }
            })
            .await;
            let expected: &[_] = if panics {
                &["one", "two", "stopped"]
            } else {
                &["one", "two"]
            };
            assert_eq!(all(told).await, expected);
        }
    }

    #[tokio::test]
    async fn the_app_is_told_and_nothing_happens_once_it_is_gone() {
        let (events, mut app) = matrix_event_channel();
        let failed = |why: &str| MatrixEvent::ActionFailed(why.to_owned());
        let make = |why: &'static str| failed(why);
        answer("test", events.clone(), make, "panicked", panicking()).await;
        let told = app.recv().await;
        assert!(matches!(told, Some(MatrixEvent::ActionFailed(why)) if why == "panicked"));
        drop(app);
        answer("test", events, make, "panicked", async { "done" }).await;
    }

    #[test]
    fn a_large_future_is_carried_once() {
        async fn large() -> u8 {
            let held = [0u8; 16 * 1024];
            tokio::task::yield_now().await;
            held[1]
        }
        let (to, _told) = unbounded_channel();
        let plain = answer("test", to.clone(), |n| n, 0, large());
        let limited = answer_within("test", LIMIT, to, |n| n, |_| 0, large());
        let watched = watch("test", unbounded_channel::<u8>().0, 0, async {
            large().await;
        });
        for size in [
            size_of_val(&plain),
            size_of_val(&limited),
            size_of_val(&watched),
        ] {
            assert!(size < 512, "{size} bytes");
        }
    }
}
