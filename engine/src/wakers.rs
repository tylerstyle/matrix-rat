//! Polling that leaves a stream no more wakers than it needs.
//!
//! A stream that has nothing yet keeps the waker it was polled with, to wake its task
//! when it has. Some of the SDK's streams keep more than one, and two bugs came from it:
//!
//! - `now_or_never` polls with a waker of its own, not the task's. The SDK's room list
//!   (`async_cell`) keeps a waker that does not wake the one it kept beside it, chained
//!   to it: the session loop added a link on every turn, and dropping the list at the
//!   session's end woke them one inside the other until the worker's stack overflowed
//!   (since 1.7.0). [`next_now`] and [`now`] poll with the task's own waker.
//!   (1.7.0's typing lag was the same call on the terminal's input, see
//!   `shell::terminal::TerminalInput`.)
//! - eyeball's `Subscriber`, behind the SDK's states (the sync's, recovery's, a room's
//!   info, the room list's and a timeline's window sizes), keeps a clone of the waker on
//!   every poll that finds nothing new and lets them go only when the value changes. A
//!   loop that polls one on every turn, also on the turns that something else started,
//!   left it one more waker each time, for as long as the value stayed (the sync's state:
//!   the whole session). Polling it from a pinned future of its own changes nothing,
//!   each poll keeps one; [`Woken`] polls a stream only after it woke.
//!
//! `clippy.toml` refuses `now_or_never` and the no-op wakers outside tests.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use futures::Stream;
use futures::task::AtomicWaker;

/// What `stream` has ready now, as `now_or_never(stream.next())` gave it (`None`:
/// nothing yet; `Some(None)`: it ended), polled with the waker of the task this runs in.
pub(crate) async fn next_now<S: Stream + ?Sized>(
    mut stream: Pin<&mut S>,
) -> Option<Option<S::Item>> {
    std::future::poll_fn(|cx| {
        Poll::Ready(match stream.as_mut().poll_next(cx) {
            Poll::Ready(item) => Some(item),
            Poll::Pending => None,
        })
    })
    .await
}

/// `future`'s output if it is ready now, polled with the waker of the task this runs in.
/// The future stays where it is to be awaited further. (Only a video's turn uses it, and
/// the browser does not convert videos.)
#[cfg(any(not(target_family = "wasm"), test))]
pub(crate) async fn now<F: Future + ?Sized>(mut future: Pin<&mut F>) -> Option<F::Output> {
    std::future::poll_fn(|cx| {
        Poll::Ready(match future.as_mut().poll(cx) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        })
    })
    .await
}

/// A stream polled only after it woke, gave an item, or before its first poll: the
/// turns of a loop that something else started do not reach it. It answers them as
/// a stream with nothing yet, which it is: one with something new has woken.
///
/// The stream is polled with one waker of this wrapper's for its whole life, so a
/// stream that compares the waker it is polled with to the one it kept (`will_wake`)
/// keeps one, and one that keeps them all (eyeball's `Subscriber`) keeps one between
/// two wakes.
pub(crate) struct Woken<S> {
    stream: Pin<Box<S>>,
    gate: Arc<Gate>,
    waker: Waker,
}

/// What a [`Woken`] stream's waker does: note that the stream woke and wake the task
/// that polls the wrapper.
struct Gate {
    /// The stream is to be polled at the next poll of the wrapper.
    woken: AtomicBool,
    /// The task that polls the wrapper (one waker, replaced when another task polls).
    task: AtomicWaker,
}

impl Wake for Gate {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        self.task.wake();
    }
}

impl<S> Woken<S> {
    pub(crate) fn new(stream: S) -> Self {
        let gate = Arc::new(Gate {
            woken: AtomicBool::new(true),
            task: AtomicWaker::new(),
        });
        // A clone of the waker `from` makes: `will_wake` compares vtables by address, and
        // the clone of a clone carries the clone's own, whichever copy of it the first
        // one was made with (tokio's `block_on` waker was seen not to `will_wake` its
        // clones in an optimised build).
        let waker = Waker::from(Arc::clone(&gate)).clone();
        Self {
            stream: Box::pin(stream),
            gate,
            waker,
        }
    }

    /// How many clones of its waker the stream holds now.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        // One is `self.gate`, one is `self.waker`.
        Arc::strong_count(&self.gate) - 2
    }
}

impl<S: Stream> Stream for Woken<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        let this = self.get_mut();
        // Before the look at `woken`: a wake that comes after it wakes this task.
        this.gate.task.register(cx.waker());
        if !this.gate.woken.swap(false, Ordering::AcqRel) {
            return Poll::Pending;
        }
        let polled = this
            .stream
            .as_mut()
            .poll_next(&mut Context::from_waker(&this.waker));
        if polled.is_ready() {
            // The next item may be ready already, and a stream that gave one has no
            // waker to say so: it is asked again at the next poll.
            this.gate.woken.store(true, Ordering::Release);
        }
        polled
    }
}

/// Streams that keep wakers the way the SDK's do, for tests here and elsewhere.
#[cfg(test)]
pub(crate) mod testing {
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    /// A stream that keeps a clone of the waker on every poll that finds nothing and
    /// wakes them all when an item comes, as eyeball's `Subscriber` does.
    pub(crate) struct Keeper<T> {
        shared: Arc<Mutex<Kept<T>>>,
    }

    /// The other end of a [`Keeper`]: gives it items and tells what it keeps.
    pub(crate) struct Giver<T> {
        shared: Arc<Mutex<Kept<T>>>,
    }

    struct Kept<T> {
        ready: VecDeque<T>,
        wakers: Vec<Waker>,
        polls: usize,
        ended: bool,
    }

    pub(crate) fn keeper<T>() -> (Giver<T>, Keeper<T>) {
        let shared = Arc::new(Mutex::new(Kept {
            ready: VecDeque::new(),
            wakers: Vec::new(),
            polls: 0,
            ended: false,
        }));
        (
            Giver {
                shared: Arc::clone(&shared),
            },
            Keeper { shared },
        )
    }

    impl<T> Giver<T> {
        pub(crate) fn give(&self, item: T) {
            let wakers = {
                let mut kept = self.shared.lock().unwrap();
                kept.ready.push_back(item);
                std::mem::take(&mut kept.wakers)
            };
            for waker in wakers {
                waker.wake();
            }
        }

        pub(crate) fn end(&self) {
            let wakers = {
                let mut kept = self.shared.lock().unwrap();
                kept.ended = true;
                std::mem::take(&mut kept.wakers)
            };
            for waker in wakers {
                waker.wake();
            }
        }

        /// The wakers it keeps now.
        pub(crate) fn kept(&self) -> usize {
            self.shared.lock().unwrap().wakers.len()
        }

        /// How often it was polled.
        pub(crate) fn polls(&self) -> usize {
            self.shared.lock().unwrap().polls
        }
    }

    impl<T> futures::Stream for Keeper<T> {
        type Item = T;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
            let mut kept = self.shared.lock().unwrap();
            kept.polls += 1;
            if let Some(item) = kept.ready.pop_front() {
                return Poll::Ready(Some(item));
            }
            if kept.ended {
                return Poll::Ready(None);
            }
            kept.wakers.push(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::Duration;

    use futures::StreamExt;

    use super::testing::keeper;
    use super::*;

    /// A stream that keeps one waker and chains the next to it when that one does not
    /// `will_wake` it, as `async_cell` (the SDK's room list) does.
    struct Chains {
        ready: VecDeque<u32>,
        kept: Option<Waker>,
        chained: usize,
        polls: usize,
    }

    impl Chains {
        fn give(&mut self, items: &[u32]) {
            self.ready.extend(items);
            if let Some(kept) = self.kept.take() {
                kept.wake();
            }
        }
    }

    impl Stream for Chains {
        type Item = u32;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<u32>> {
            let this = &mut *self;
            this.polls += 1;
            if let Some(item) = this.ready.pop_front() {
                return Poll::Ready(Some(item));
            }
            match &this.kept {
                Some(kept) if kept.will_wake(cx.waker()) => {}
                Some(_) => {
                    this.chained += 1;
                    this.kept = Some(cx.waker().clone());
                }
                None => this.kept = Some(cx.waker().clone()),
            }
            Poll::Pending
        }
    }

    /// The task's own waker, for a test to compare with.
    async fn own_waker() -> Waker {
        std::future::poll_fn(|cx| Poll::Ready(cx.waker().clone())).await
    }

    #[tokio::test]
    async fn what_is_ready_now_is_asked_for_with_the_task_s_own_waker() {
        // In a task of its own: tokio's tasks wake through one vtable (see `Woken::new`).
        let (stream_own, future_own) = tokio::spawn(async {
            let own = own_waker().await;
            let mut seen = None;
            let mut stream = std::pin::pin!(futures::stream::poll_fn(|cx| {
                seen = Some(cx.waker().will_wake(&own));
                Poll::<Option<()>>::Pending
            }));
            assert_eq!(next_now(stream.as_mut()).await, None);
            let stream_own = seen;
            let mut seen = None;
            let mut future = std::pin::pin!(std::future::poll_fn(|cx| {
                seen = Some(cx.waker().will_wake(&own));
                Poll::<()>::Pending
            }));
            assert_eq!(now(future.as_mut()).await, None);
            (stream_own, seen)
        })
        .await
        .unwrap();
        assert_eq!(
            stream_own,
            Some(true),
            "the stream was polled with another waker"
        );
        assert_eq!(
            future_own,
            Some(true),
            "the future was polled with another waker"
        );
    }

    #[tokio::test]
    async fn what_is_ready_now_is_told_apart_from_an_end_and_from_nothing_yet() {
        let mut ready = futures::stream::iter([1, 2]);
        assert_eq!(next_now(Pin::new(&mut ready)).await, Some(Some(1)));
        assert_eq!(next_now(Pin::new(&mut ready)).await, Some(Some(2)));
        assert_eq!(next_now(Pin::new(&mut ready)).await, Some(None));
        let mut waiting = futures::stream::pending::<u32>();
        assert_eq!(next_now(Pin::new(&mut waiting)).await, None);
        assert_eq!(now(std::pin::pin!(async { 3 })).await, Some(3));
        assert_eq!(
            now(std::pin::pin!(std::future::pending::<u32>())).await,
            None
        );
    }

    #[tokio::test]
    async fn a_stream_that_keeps_every_waker_keeps_one_however_often_the_loop_turns() {
        let (giver, stream) = keeper::<u32>();
        let mut stream = Woken::new(stream);
        let mut got = Vec::new();
        for turn in 0..200u32 {
            if turn % 20 == 19 {
                giver.give(turn);
            }
            // A turn of a loop for something else whenever the stream has nothing.
            tokio::select! {
                biased;
                Some(item) = stream.next() => got.push(item),
                () = std::future::ready(()) => {}
            }
            assert!(
                giver.kept() <= 1,
                "the stream keeps {} wakers after {} turns",
                giver.kept(),
                turn + 1
            );
        }
        assert_eq!(got, (0..10).map(|n| n * 20 + 19).collect::<Vec<u32>>());
        // Polled when it woke and once more after each item, not on every turn.
        assert!(
            giver.polls() <= 1 + 2 * 10,
            "polled {} times",
            giver.polls()
        );
        assert!(stream.kept() <= 1);
    }

    #[tokio::test]
    async fn what_comes_while_the_task_waits_on_the_stream_alone_reaches_it() {
        let (giver, stream) = keeper::<u32>();
        let mut stream = Woken::new(stream);
        let giving = tokio::spawn(async move {
            for item in 0..5 {
                tokio::time::sleep(Duration::from_millis(5)).await;
                giver.give(item);
            }
            giver.end();
        });
        let got =
            tokio::time::timeout(Duration::from_secs(10), stream.by_ref().collect::<Vec<_>>())
                .await
                .expect("every item and the end came");
        assert_eq!(got, [0, 1, 2, 3, 4]);
        giving.await.unwrap();
        // Ended: it says so again, as the stream does.
        assert_eq!(next_now(Pin::new(&mut stream)).await, Some(None));
    }

    #[tokio::test]
    async fn items_ready_together_are_taken_without_a_wake_between_them() {
        let (giver, stream) = keeper::<u32>();
        let mut stream = Woken::new(stream);
        assert_eq!(next_now(Pin::new(&mut stream)).await, None);
        for item in [1, 2, 3] {
            giver.give(item);
        }
        assert_eq!(stream.next().await, Some(1));
        assert_eq!(next_now(Pin::new(&mut stream)).await, Some(Some(2)));
        assert_eq!(next_now(Pin::new(&mut stream)).await, Some(Some(3)));
        assert_eq!(next_now(Pin::new(&mut stream)).await, None);
        // Nothing woke it since: the next look does not reach it.
        let polls = giver.polls();
        assert_eq!(next_now(Pin::new(&mut stream)).await, None);
        assert_eq!(giver.polls(), polls);
    }

    #[tokio::test]
    async fn a_stream_that_chains_wakers_is_polled_with_one_that_wakes_its_clones() {
        let (chained, polls) = tokio::spawn(async {
            let mut stream = Woken::new(Chains {
                ready: VecDeque::new(),
                kept: None,
                chained: 0,
                polls: 0,
            });
            for round in 0..50 {
                tokio::select! {
                    biased;
                    Some(_) = stream.next() => panic!("nothing was ready"),
                    () = std::future::ready(()) => {}
                }
                // Two at once, as the session loop takes in the room list's batches.
                stream
                    .stream
                    .as_mut()
                    .get_mut()
                    .give(&[round, round + 1000]);
                assert!(stream.next().await.is_some());
                while next_now(Pin::new(&mut stream)).await.is_some() {}
            }
            (stream.stream.chained, stream.stream.polls)
        })
        .await
        .unwrap();
        assert_eq!(
            chained, 0,
            "the stream was polled with wakers that do not wake each other"
        );
        // Three a round: the item it woke for, the one ready with it, nothing.
        assert_eq!(polls, 1 + 50 * 3);
    }
}
