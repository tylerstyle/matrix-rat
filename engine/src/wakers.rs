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
//! - eyeball's `Subscriber`, behind the SDK's states (the sync's, the room list's,
//!   recovery's, the verification state, a room's info, the ignore list), keeps a clone
//!   of the waker on every poll that finds nothing new and lets them go only when the
//!   value changes or the observable is gone. A loop that polls one on every turn, also
//!   on the turns that something else started, left it one more waker each time, for as
//!   long as the value stayed (the sync's state: the whole session). Polling it from a
//!   pinned future of its own changes nothing, each poll keeps one; [`Woken`] polls a
//!   stream only after it woke.
//!
//! What [`Woken`] cannot help: a stream made of several, which polls such a subscriber
//! on each of its own polls beside the source that brings its items, keeps one waker
//! there for each poll after a wake of that source (one or two a batch). The room list's
//! page size was one, for the whole session; `matrix::room_list_entries` closes it. A
//! timeline's skip count (where its window starts) is the other: it keeps one or two
//! for each batch of the timeline until the count changes or the timeline is let go of
//! (a watch of `serve` takes a new timeline once the old one has grown; the app's
//! timeline of a room lives while the room is open or was looked at lately).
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
///
/// It is ready at its first poll and never waits: callers inside a branch of a
/// `select!` rely on that (`matrix::rooms::next_diff_or_pin` drains the timeline in
/// one, and a wait there would let another branch win and drop what was taken).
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
/// The future stays where it is to be awaited further. Like [`next_now`], it never
/// waits. (Only a video's turn uses it, and the browser does not convert videos.)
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
/// two wakes. (A stream that polls such a subscriber beside another source keeps more;
/// see the top of this module.)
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
        // Before the wake: the task it wakes finds the stream woken.
        self.woken.store(true, Ordering::Release);
        self.task.wake();
    }
}

/// Opens the gate again should the stream's poll panic: someone who catches the panic
/// and polls again gets the stream polled, not an answer that nothing woke it (a wake
/// may have come during that poll, and none may follow).
struct OpenOnUnwind<'a>(&'a AtomicBool);

impl Drop for OpenOnUnwind<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::Release);
        }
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

    /// The stream, to look at what it holds.
    #[cfg(test)]
    pub(crate) fn inner(&self) -> &S {
        &self.stream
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
        // Before the stream's poll: a wake during that poll stays for the next.
        if !this.gate.woken.swap(false, Ordering::AcqRel) {
            return Poll::Pending;
        }
        let unwind = OpenOnUnwind(&this.gate.woken);
        let polled = this
            .stream
            .as_mut()
            .poll_next(&mut Context::from_waker(&this.waker));
        drop(unwind);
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

    /// A stream that keeps one waker as `async_cell` (the SDK's room list) does: a waker
    /// that does not `will_wake` the one it kept is chained to it, and a chain wakes as
    /// no single waker does, so after the first link every poll that waits adds one.
    #[derive(Default)]
    pub(crate) struct Chains {
        ready: VecDeque<u32>,
        kept: Option<Waker>,
        linked: bool,
        chained: usize,
        polls: usize,
    }

    impl Chains {
        /// Items ready together; the kept waker (or chain) is woken.
        pub(crate) fn give(&mut self, items: &[u32]) {
            self.ready.extend(items);
            self.linked = false;
            if let Some(kept) = self.kept.take() {
                kept.wake();
            }
        }

        /// How many links were added to the waker kept.
        pub(crate) fn chained(&self) -> usize {
            self.chained
        }

        /// How often it was polled.
        pub(crate) fn polls(&self) -> usize {
            self.polls
        }

        /// Whether every item given was taken.
        pub(crate) fn is_empty(&self) -> bool {
            self.ready.is_empty()
        }
    }

    impl futures::Stream for Chains {
        type Item = u32;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<u32>> {
            let this = &mut *self;
            this.polls += 1;
            if let Some(item) = this.ready.pop_front() {
                return Poll::Ready(Some(item));
            }
            match &this.kept {
                Some(kept) if !this.linked && kept.will_wake(cx.waker()) => {}
                Some(_) => {
                    this.chained += 1;
                    this.linked = true;
                    this.kept = Some(cx.waker().clone());
                }
                None => this.kept = Some(cx.waker().clone()),
            }
            Poll::Pending
        }
    }

    /// A waker whose clones are counted: each one kept anywhere is one more strong count
    /// of its `Arc`. Its wakes are counted too, which nothing needs to read.
    #[derive(Default)]
    struct Counted(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for Counted {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Polls `stream` until it has nothing (ten times at most), then `turns` times more,
    /// as a loop's turns for something else poll it; gives how many of the waker it was
    /// polled with it kept over those turns.
    pub(crate) fn kept_over_turns<S: futures::Stream + Unpin>(
        stream: &mut S,
        turns: usize,
    ) -> usize {
        let counted = Arc::new(Counted::default());
        let waker = Waker::from(Arc::clone(&counted));
        let mut cx = Context::from_waker(&waker);
        for _ in 0..10 {
            if Pin::new(&mut *stream).poll_next(&mut cx).is_pending() {
                break;
            }
        }
        let before = Arc::strong_count(&counted);
        for _ in 0..turns {
            assert!(Pin::new(&mut *stream).poll_next(&mut cx).is_pending());
        }
        Arc::strong_count(&counted).saturating_sub(before)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::StreamExt;

    use super::testing::{Chains, keeper};
    use super::*;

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
            let mut stream = Woken::new(Chains::default());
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
            (stream.inner().chained(), stream.inner().polls())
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

    /// A stream whose poll panicked is polled again at the next poll: a wake that came
    /// during the poll that failed may be the last.
    #[test]
    fn a_stream_whose_poll_panicked_is_polled_again() {
        let mut first = true;
        let mut stream = Woken::new(futures::stream::poll_fn(move |_| {
            if std::mem::take(&mut first) {
                panic!("the first poll fails");
            }
            Poll::Ready(Some(7))
        }));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Pin::new(&mut stream).poll_next(&mut cx)
        }));
        assert!(failed.is_err());
        assert_eq!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Ready(Some(7))
        );
    }

    /// What a [`Handoff`] and the thread that gives its items share.
    #[derive(Default)]
    struct Handed {
        state: std::sync::Mutex<HandedState>,
        /// One more than the number of the item a poll that found nothing waits for, and
        /// is waiting for still (0: none yet).
        waiting: std::sync::atomic::AtomicU32,
        /// One more than the number of the last item (the end: one past the last) whose
        /// wakes have all run.
        woke: std::sync::atomic::AtomicU32,
        /// The test gave up: the giving thread stops.
        stop: AtomicBool,
    }

    #[derive(Default)]
    struct HandedState {
        next: Option<u32>,
        taken: u32,
        ended: bool,
        wakers: Vec<Waker>,
    }

    impl Handed {
        /// Gives item `number`, or the end (`item` `None`), wakes what waits for it, and
        /// then says so.
        fn give(&self, number: u32, item: Option<u32>) {
            let wakers = {
                let mut state = self.state.lock().unwrap();
                match item {
                    Some(item) => state.next = Some(item),
                    None => state.ended = true,
                }
                std::mem::take(&mut state.wakers)
            };
            for waker in wakers {
                waker.wake();
            }
            self.woke.store(number + 1, Ordering::SeqCst);
        }

        /// Waits until a poll waits for item `number` (the end: one past the last), or
        /// the test gave up.
        fn wait_for_a_poll_waiting_for(&self, number: u32) -> bool {
            while self.waiting.load(Ordering::SeqCst) != number + 1 {
                if self.stop.load(Ordering::SeqCst) {
                    return false;
                }
                // The thread that polls may need this core (a loaded runner).
                std::thread::yield_now();
            }
            true
        }
    }

    /// A stream whose items another thread gives one at a time, each while a poll of the
    /// stream that found nothing still waits for it, until the wake has run: the wake
    /// comes while the wrapper is in its poll of the stream, the moment a wake is easiest
    /// to lose.
    struct Handoff(Arc<Handed>);

    impl Stream for Handoff {
        type Item = u32;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<u32>> {
            let number = {
                let mut state = self.0.state.lock().unwrap();
                if let Some(item) = state.next.take() {
                    state.taken += 1;
                    return Poll::Ready(Some(item));
                }
                if state.ended {
                    return Poll::Ready(None);
                }
                state.wakers.push(cx.waker().clone());
                state.taken
            };
            self.0.waiting.store(number + 1, Ordering::SeqCst);
            // Bounded: a test that gave up does not hold a thread of the runtime. Yields:
            // the giving thread may need this core (a loaded runner).
            let since = std::time::Instant::now();
            while self.0.woke.load(Ordering::SeqCst) <= number
                && since.elapsed() < Duration::from_millis(10)
            {
                std::thread::yield_now();
            }
            Poll::Pending
        }
    }

    /// Hands `items` from a thread of their own to a `Woken` stream: given `other`, one
    /// task polls it beside that branch, which is told before each item and so is often
    /// ready; without, a new task waits for each item. Gives how many came, in order, and
    /// whether the end came, within the time given.
    async fn handed_over(items: u32, other: Option<Arc<tokio::sync::Notify>>) -> (u32, bool) {
        let handed = Arc::new(Handed::default());
        let giving = {
            let handed = Arc::clone(&handed);
            let other = other.clone();
            std::thread::spawn(move || {
                for item in 0..items {
                    if let Some(other) = &other {
                        other.notify_one();
                    }
                    if !handed.wait_for_a_poll_waiting_for(item) {
                        return;
                    }
                    handed.give(item, Some(item));
                }
                if handed.wait_for_a_poll_waiting_for(items) {
                    handed.give(items, None);
                }
            })
        };
        let mut stream = Some(Woken::new(Handoff(Arc::clone(&handed))));
        let mut came = 0;
        let ended = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let Some(mut taken) = stream.take() else {
                    return false;
                };
                let got = match &other {
                    Some(other) => {
                        let got = tokio::select! {
                            item = taken.next() => Some(item),
                            () = other.notified() => None,
                        };
                        stream = Some(taken);
                        got
                    }
                    None => {
                        let (back, item) = tokio::spawn(async move {
                            let item = taken.next().await;
                            (taken, item)
                        })
                        .await
                        .unwrap();
                        stream = Some(back);
                        Some(item)
                    }
                };
                match got {
                    Some(Some(item)) => {
                        assert_eq!(item, came, "the items came out of order");
                        came += 1;
                    }
                    Some(None) => return true,
                    None => {}
                }
            }
        })
        .await
        .unwrap_or(false);
        handed.stop.store(true, Ordering::SeqCst);
        giving.join().unwrap();
        (came, ended)
    }

    /// Items woken from another thread while the loop is in its poll reach it, every one
    /// and the end, also when the loop turns for something else in between: no step of
    /// the wrapper's loses a wake (the stream's poll comes after the flag is taken).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn items_given_from_another_thread_all_come_in_one_task() {
        let other = Arc::new(tokio::sync::Notify::new());
        assert_eq!(handed_over(300, Some(other)).await, (300, true));
    }

    /// As above, a new task waiting for each item: a wake reaches the task that polls
    /// now, not the one before (the task's waker is taken before the stream's poll).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn items_given_from_another_thread_all_come_to_whichever_task_polls() {
        assert_eq!(handed_over(300, None).await, (300, true));
    }

    /// A waker that polls the wrapper the moment it is woken, as a task does that runs
    /// while the thread that woke it is held up between two of its steps.
    struct PollsAtOnce {
        wrapper: Arc<std::sync::Mutex<Woken<testing::Keeper<u32>>>>,
        got: std::sync::Mutex<Vec<Poll<Option<u32>>>>,
    }

    impl Wake for PollsAtOnce {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            let mut cx = Context::from_waker(Waker::noop());
            let polled = Pin::new(&mut *self.wrapper.lock().unwrap()).poll_next(&mut cx);
            self.got.lock().unwrap().push(polled);
        }
    }

    /// A task that runs the moment its stream wakes it finds the stream woken: the
    /// wrapper notes the wake before it wakes the task, or the task finds nothing, and
    /// nothing wakes it again.
    #[test]
    fn a_task_run_the_moment_its_stream_wakes_finds_it_woken() {
        let (giver, stream) = keeper::<u32>();
        let wrapper = Arc::new(std::sync::Mutex::new(Woken::new(stream)));
        let task = Arc::new(PollsAtOnce {
            wrapper: Arc::clone(&wrapper),
            got: std::sync::Mutex::new(Vec::new()),
        });
        let waker = Waker::from(Arc::clone(&task));
        let mut cx = Context::from_waker(&waker);
        let first = Pin::new(&mut *wrapper.lock().unwrap()).poll_next(&mut cx);
        assert_eq!(first, Poll::Pending);
        giver.give(1);
        assert_eq!(*task.got.lock().unwrap(), [Poll::Ready(Some(1))]);
    }
}
