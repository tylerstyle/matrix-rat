use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::ForwardHooks;
use crate::matrix::rooms::tests::asks_for_older;
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;

/// A4-2: When `pin_stream` terminates (`None`), `next_diff_or_pin` disables the pin
/// branch instead of re-polling `Ready(None)` in a 100% CPU busy loop.
#[tokio::test]
async fn finite_pin_stream_ending_does_not_busy_spin() {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll};

    use futures::stream;
    use matrix_sdk_ui::eyeball_im::VectorDiff;

    struct CountingPinStream {
        polls: Arc<AtomicUsize>,
        yielded: bool,
        ended: bool,
    }

    impl futures::Stream for CountingPinStream {
        type Item = Vec<String>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            assert!(
                !self.ended,
                "CountingPinStream must never be polled again after returning None"
            );
            self.polls.fetch_add(1, Ordering::SeqCst);
            if !self.yielded {
                self.yielded = true;
                Poll::Ready(Some(vec!["$p1".to_owned()]))
            } else {
                self.ended = true;
                Poll::Ready(None)
            }
        }
    }

    let polls = Arc::new(AtomicUsize::new(0));
    let changes = stream::pending::<Vec<VectorDiff<u32>>>();
    futures::pin_mut!(changes);
    let pin_stream = CountingPinStream {
        polls: Arc::clone(&polls),
        yielded: false,
        ended: false,
    };
    futures::pin_mut!(pin_stream);
    let mut pin_open = true;
    let mut initial_pins: Option<tokio::sync::oneshot::Receiver<Vec<String>>> = None;
    let (_ctl_tx, mut ctl_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut ctl_open = true;

    let first = crate::matrix::rooms::next_diff_or_pin(
        &mut changes,
        None,
        &mut pin_stream,
        &mut pin_open,
        &mut initial_pins,
        &mut ctl_rx,
        &mut ctl_open,
    )
    .await;
    assert!(
        matches!(first, crate::matrix::rooms::DiffPinEvent::Pinned(ref ids) if ids == &["$p1"]),
        "expected initial pin update"
    );
    assert!(pin_open);

    // Next call sees `None` from `pin_stream`, flips `pin_open = false`, and parks on
    // the pending `changes` stream without spinning (if `pin_open` were broken,
    // `CountingPinStream` would panic immediately instead of hanging `cargo test`).
    let parked = tokio::time::timeout(
        Duration::from_millis(30),
        crate::matrix::rooms::next_diff_or_pin(
            &mut changes,
            None,
            &mut pin_stream,
            &mut pin_open,
            &mut initial_pins,
            &mut ctl_rx,
            &mut ctl_open,
        ),
    )
    .await;
    assert!(
        parked.is_err(),
        "expected loop to park once pin_stream ended"
    );
    assert!(!pin_open, "pin_open must flip false when pin_stream ends");
    assert_eq!(
        polls.load(Ordering::SeqCst),
        2,
        "ended pin_stream must never be polled again after returning None"
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TestForwardItem {
    Event(String),
    VirtualStart,
}

struct TestForwardHooks {
    room_id: String,
    generation: u64,
    joined: Arc<AtomicBool>,
    snapshots: Option<tokio::sync::mpsc::UnboundedSender<Vec<TestForwardItem>>>,
    ignored_flushes: Arc<std::sync::atomic::AtomicUsize>,
    own_refresh_flushes: Arc<std::sync::atomic::AtomicUsize>,
}

impl TestForwardHooks {
    fn new(generation: u64) -> Self {
        Self {
            room_id: "!r:example.org".to_owned(),
            generation,
            joined: Arc::new(AtomicBool::new(true)),
            snapshots: None,
            ignored_flushes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            own_refresh_flushes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn send_timeline(
        &self,
        items: &matrix_sdk_ui::eyeball_im::Vector<TestForwardItem>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        if let Some(tx) = &self.snapshots {
            let _ = tx.send(items.iter().cloned().collect());
        }
        let messages = items
            .iter()
            .filter_map(|item| match item {
                TestForwardItem::Event(id) => Some(crate::model::Message {
                    id: id.clone(),
                    body: id.clone(),
                    ..crate::model::Message::default()
                }),
                TestForwardItem::VirtualStart => None,
            })
            .collect();
        events
            .send(crate::matrix::MatrixEvent::Timeline {
                room_id: self.room_id.clone(),
                generation: self.generation,
                messages,
                reached_start: self.has_start(items),
                detached: None,
            })
            .is_ok()
    }
}

impl crate::matrix::rooms::ForwardHooks for TestForwardHooks {
    type Item = TestForwardItem;
    type PinId = String;
    type LiveDiff = ();
    type Typing = ();

    fn is_joined(&self) -> bool {
        self.joined.load(Ordering::Acquire)
    }

    fn has_start(&self, items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>) -> bool {
        items
            .iter()
            .any(|item| matches!(item, TestForwardItem::VirtualStart))
    }

    fn first_event(&self, items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>) -> Option<String> {
        items.iter().find_map(|item| match item {
            TestForwardItem::Event(id) => Some(id.clone()),
            TestForwardItem::VirtualStart => None,
        })
    }

    async fn emit_snapshot(
        &mut self,
        items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
        _diff_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        self.send_timeline(items, events)
    }

    async fn on_ignored_changed(
        &mut self,
        items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
        pending_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        if pending_flush.is_some() {
            self.ignored_flushes.fetch_add(1, Ordering::SeqCst);
        }
        self.send_timeline(items, events)
    }

    async fn on_own_refresh(
        &mut self,
        items: &matrix_sdk_ui::eyeball_im::Vector<Self::Item>,
        pending_flush: Option<(bool, bool)>,
        events: &crate::matrix::MatrixEventTx,
    ) -> bool {
        if pending_flush.is_some() {
            self.own_refresh_flushes.fetch_add(1, Ordering::SeqCst);
        }
        self.send_timeline(items, events)
    }
}

/// The timeline's changes (the open one's and the live one's) and the pins keep a
/// waker on every poll that finds nothing (eyeball's `Subscriber` behind them): the
/// turns of the loop for something else (a refresh of names here; typing in a busy
/// room) must not reach them, and what they bring afterwards still comes through.
#[tokio::test]
async fn the_forward_loop_leaves_the_timeline_no_waker_for_turns_it_did_not_wake() {
    use crate::wakers::testing::keeper;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diffs, changes) = keeper::<Vec<VectorDiff<TestForwardItem>>>();
    let (pins, pin_stream) = keeper::<Vec<String>>();
    let (live, live_changes) = keeper::<()>();
    let (snap_tx, mut snap_rx) = unbounded_channel::<Vec<TestForwardItem>>();
    let (_ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, _events_rx) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (own_tx, own_rx) = watch::channel(0u64);
    let mut hooks = TestForwardHooks::new(1);
    hooks.snapshots = Some(snap_tx);
    let forwarder = tokio::spawn(crate::matrix::rooms::run_forward_loop(
        hooks,
        "!r:example.org".to_owned(),
        events_tx,
        Vector::new(),
        changes,
        pin_stream,
        Some(Vec::<String>::new()),
        || async { None },
        ignored_rx,
        own_rx,
        Some(live_changes),
        None,
        ctl_rx,
        crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
    ));

    for turn in 1..=50u64 {
        own_tx.send(turn).unwrap();
        assert!(snap_rx.recv().await.is_some(), "the refresh was told");
        assert!(
            diffs.kept() <= 1,
            "the timeline's changes kept {} wakers after {turn} turns",
            diffs.kept()
        );
        assert!(
            pins.kept() <= 1,
            "the pins kept {} wakers after {turn} turns",
            pins.kept()
        );
        assert!(
            live.kept() <= 1,
            "the live timeline's changes kept {} wakers after {turn} turns",
            live.kept()
        );
    }

    diffs.give(vec![VectorDiff::PushBack {
        value: TestForwardItem::Event("$late".to_owned()),
    }]);
    let late = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(items) = snap_rx.recv().await {
            if items.contains(&TestForwardItem::Event("$late".to_owned())) {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(late, Ok(true), "what the timeline brought was not told");
    forwarder.abort();
}

/// 500 back-to-back diffs (including mixed Insert/Remove/Reset) driven through
/// `run_forward_loop` are drained without waiting and coalesced over
/// `TIMELINE_SETTLE` into < 10 snapshots with the exact final timeline state,
/// flushing on `Flush` and `ChangesClosed`.
#[tokio::test]
async fn forward_coalesces_500_diff_burst_into_few_snapshots_with_exact_final_state() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    async fn run_burst(yield_each: bool) -> Vec<Vec<TestForwardItem>> {
        let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
        let (snap_tx, mut snap_rx) = unbounded_channel::<Vec<TestForwardItem>>();
        let (_ctl_tx, ctl_rx) = unbounded_channel();
        let (events_tx, _events_rx) = crate::matrix::matrix_event_channel();
        let (_ignored_tx, ignored_rx) = watch::channel(0u64);
        let (_own_tx, own_rx) = watch::channel(0u64);

        let mut hooks = TestForwardHooks::new(1);
        hooks.snapshots = Some(snap_tx);
        let forwarder = tokio::spawn(async move {
            let changes =
                stream::unfold(
                    diff_rx,
                    |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
                );
            crate::matrix::rooms::run_forward_loop(
                hooks,
                "!r:example.org".to_owned(),
                events_tx,
                Vector::new(),
                changes,
                stream::pending::<Vec<String>>(),
                Some(Vec::<String>::new()),
                || async { None },
                ignored_rx,
                own_rx,
                None::<stream::Pending<()>>,
                None,
                ctl_rx,
                crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
            )
            .await;
        });

        for i in 0..500u32 {
            diff_tx
                .send(vec![VectorDiff::PushBack {
                    value: TestForwardItem::Event(format!("$e{i}")),
                }])
                .unwrap();
            if yield_each {
                tokio::task::yield_now().await;
            }
        }
        // Mixed Insert / Remove burst at the tail to verify exact ordering.
        diff_tx
            .send(vec![
                VectorDiff::Insert {
                    index: 0,
                    value: TestForwardItem::Event("$tmp".to_owned()),
                },
                VectorDiff::Remove { index: 0 },
            ])
            .unwrap();
        // Consumer pauses 50 ms before draining, then stream closes.
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(diff_tx);
        forwarder.await.unwrap();

        let mut snapshots = Vec::new();
        while let Ok(snap) = snap_rx.try_recv() {
            snapshots.push(snap);
        }
        snapshots
    }

    let expected: Vec<TestForwardItem> = (0..500u32)
        .map(|i| TestForwardItem::Event(format!("$e{i}")))
        .collect();

    // 1. Queued burst (drained without waiting).
    let queued = run_burst(false).await;
    assert!(
        !queued.is_empty() && queued.len() < 10,
        "expected < 10 snapshots for 500 queued diffs, got {}",
        queued.len()
    );
    assert_eq!(queued.last().unwrap(), &expected);

    // 2. Yielded per-diff burst (`TimelineDue` settle window coalescing).
    let yielded = run_burst(true).await;
    assert!(
        !yielded.is_empty() && yielded.len() < 10,
        "expected < 10 snapshots for 500 yielded diffs, got {}",
        yielded.len()
    );
    assert_eq!(yielded.last().unwrap(), &expected);
}

/// When `Paginated` arrives 5 ms after a held diff (well inside the 20 ms
/// `TIMELINE_SETTLE` window), routing it through `ForwardCtl::FlushAndEmit` in
/// `run_forward_loop` flushes the held `Timeline` snapshot strictly BEFORE `Paginated`
/// reaches the UI. Also verifies direct post-settle ready-diff flushing and
/// `ChangesClosed` flushing.
#[tokio::test]
async fn held_timeline_snapshot_flushes_strictly_before_paginated_answer() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (_own_tx, own_rx) = watch::channel(0u64);

    let forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            TestForwardHooks::new(1),
            "!r:example.org".to_owned(),
            events_tx,
            Vector::new(),
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
        )
        .await;
    });

    // Initial cached pins emit on start-up.
    let init_pins = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        init_pins,
        crate::matrix::MatrixEvent::PinnedEvents { .. }
    ));

    // 1. First diff emits immediately (starts the 20 ms settle window).
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$e1".to_owned()),
        }])
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        first,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 1
    ));

    // 2. Second diff lands right after (held inside 20 ms settle window).
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$e2".to_owned()),
        }])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    // 3. `Paginated` arrives 5 ms after the held diff -> MUST flush Timeline(len=2) FIRST!
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 1,
                reached_start: false,
            },
            wait_for_diff: None,
        })
        .unwrap();

    let second = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let third = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            second,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 2
        ),
        "held Timeline snapshot must arrive BEFORE Paginated, got {second:?}"
    );
    assert!(
        matches!(
            third,
            crate::matrix::MatrixEvent::Paginated {
                generation: 1,
                reached_start: false,
            }
        ),
        "expected Paginated immediately after flushed Timeline, got {third:?}"
    );

    // 4. Deterministic step: after the settle window expires (`due.pending() == false`),
    // call `handle_forward_stream_event(DiffPinEvent::Ctl)` directly with a ready diff
    // already buffered in `changes`. It MUST flush the drained diff's Timeline snapshot
    // strictly before the Paginated answer.
    {
        let (d_tx, d_rx) = unbounded_channel::<Vec<VectorDiff<u32>>>();
        let direct_changes =
            stream::unfold(
                d_rx,
                |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
            );
        futures::pin_mut!(direct_changes);
        let mut items: Vector<u32> = Vector::new();
        let mut due = crate::matrix::rooms::TimelineDue::default();
        let mut deferred = None;
        let t0 = crate::time::Instant::now();
        assert!(due.note(t0, false, false));
        let _ = due.take_emitted(t0);
        let t1 = t0 + crate::matrix::rooms::TIMELINE_SETTLE + Duration::from_millis(10);
        d_tx.send(vec![VectorDiff::PushBack { value: 3 }]).unwrap();
        let step = crate::matrix::rooms::handle_forward_stream_event::<u32, _, Vec<String>>(
            crate::matrix::rooms::DiffPinEvent::Ctl(
                crate::matrix::rooms::ForwardCtl::FlushAndEmit {
                    event: crate::matrix::MatrixEvent::Paginated {
                        generation: 1,
                        reached_start: true,
                    },
                    wait_for_diff: None,
                },
            ),
            &mut direct_changes,
            &mut items,
            &mut due,
            &mut deferred,
            |_| false,
            |items| items.front().map(ToString::to_string),
            t1,
            crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
        )
        .await;
        assert!(
            step.flush_snapshot.is_some(),
            "ready diff drained on post-settle FlushAndEmit must flush Timeline first"
        );
        assert_eq!(items.iter().copied().collect::<Vec<_>>(), vec![3]);
        assert!(matches!(
            step.emit_after.as_slice(),
            [crate::matrix::MatrixEvent::Paginated {
                generation: 1,
                reached_start: true,
            }]
        ));
    }

    // 5. ChangesClosed with a held diff flushes that final diff before exiting.
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$e4".to_owned()),
        }])
        .unwrap();
    drop(diff_tx);
    forwarder.await.unwrap();
    let fourth = events_rx
        .try_recv()
        .expect("ChangesClosed must flush held diff");
    assert!(matches!(
        fourth,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 3
    ));
}

/// A live back-page's `PageEffectFence` waits specifically for a change to the earliest
/// real event item (skipping virtual items like `TimelineStart`):
/// - an unrelated `PushBack` after `Ctl` (even past the 20 ms settle window) does NOT
///   release `Paginated`;
/// - an unrelated `PushBack` already held in the settle window when `Ctl` arrives
///   flushes its `Timeline` while keeping `Paginated` deferred;
/// - a ready virtual `TimelineStart` on the final page still defers `Paginated` until
///   the page's async `PushFront` events land 20 ms later;
/// - page diffs that already changed the earliest event BEFORE `Ctl` release `Paginated`
///   immediately without waiting `LIVE_PAGE_DIFF_WAIT`;
/// - an empty page that produces no front-event change still releases after the safety
///   backstop without wedging.
#[tokio::test]
async fn live_page_fence_waits_for_front_event_ignores_unrelated_diffs_handles_final_page_and_pre_ctl_diffs()
 {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (_own_tx, own_rx) = watch::channel(0u64);

    let mut initial_items = Vector::new();
    initial_items.push_back(TestForwardItem::Event("$e5".to_owned()));

    let forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            TestForwardHooks::new(7),
            "!r:example.org".to_owned(),
            events_tx,
            initial_items,
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            Duration::from_secs(2),
        )
        .await;
    });

    let init_pins = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        init_pins,
        crate::matrix::MatrixEvent::PinnedEvents { .. }
    ));

    // 1. Unrelated `PushBack` arriving AFTER `Ctl` (including when its settle timer
    // fires) must NOT release the deferred `Paginated`.
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: false,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e5".to_owned()),
            }),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(
        events_rx.try_recv().is_err(),
        "live Paginated must wait for front-event diff"
    );
    // Send two live PushBacks so the second exercises the 20 ms settle timer while
    // `deferred_emit` is still armed.
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$live1".to_owned()),
        }])
        .unwrap();
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$live2".to_owned()),
        }])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let mut saw_live_timeline = false;
    while let Ok(ev) = events_rx.try_recv() {
        assert!(
            !matches!(ev, crate::matrix::MatrixEvent::Paginated { .. }),
            "unrelated PushBack (or its settle flush) must NOT release Paginated early: {ev:?}"
        );
        if matches!(ev, crate::matrix::MatrixEvent::Timeline { .. }) {
            saw_live_timeline = true;
        }
    }
    assert!(
        saw_live_timeline,
        "unrelated PushBack must still render Timeline while Paginated waits"
    );
    // Now the back-page's PushFront arrives -> Timeline (starting with $e4) MUST land
    // strictly BEFORE Paginated!
    diff_tx
        .send(vec![VectorDiff::PushFront {
            value: TestForwardItem::Event("$e4".to_owned()),
        }])
        .unwrap();
    let ev1 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ev2 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            ev1,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. }
                if messages.first().map(|m| m.id.as_str()) == Some("$e4")
        ),
        "Timeline with back-page front event must arrive BEFORE Paginated, got {ev1:?}"
    );
    assert!(
        matches!(
            ev2,
            crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: false,
            }
        ),
        "deferred Paginated must follow immediately after Timeline, got {ev2:?}"
    );

    // 2. Unrelated `PushBack` already held inside the 20 ms settle window when `Ctl`
    // arrives flushes its held Timeline but STILL defers `Paginated` until `$e3` lands.
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$live3".to_owned()),
        }])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: false,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e4".to_owned()),
            }),
        })
        .unwrap();
    let flushed_live = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(flushed_live, crate::matrix::MatrixEvent::Timeline { .. }),
        "held live diff must flush on Ctl, got {flushed_live:?}"
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        events_rx.try_recv().is_err(),
        "flushing an unrelated held PushBack must NOT release Paginated early"
    );
    diff_tx
        .send(vec![VectorDiff::PushFront {
            value: TestForwardItem::Event("$e3".to_owned()),
        }])
        .unwrap();
    let ev3 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ev4 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev3,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. }
            if messages.first().map(|m| m.id.as_str()) == Some("$e3")
    ));
    assert!(matches!(
        ev4,
        crate::matrix::MatrixEvent::Paginated {
            generation: 7,
            reached_start: false,
        }
    ));

    // 3. Final page: a ready virtual `TimelineStart` item + async `PushFront("$e1")`
    // 20 ms later must still deliver `Timeline` (with "$e1") strictly BEFORE
    // `Paginated { reached_start: true }`.
    diff_tx
        .send(vec![VectorDiff::PushFront {
            value: TestForwardItem::VirtualStart,
        }])
        .unwrap();
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: true,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e3".to_owned()),
            }),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    while let Ok(ev) = events_rx.try_recv() {
        assert!(
            !matches!(ev, crate::matrix::MatrixEvent::Paginated { .. }),
            "virtual TimelineStart alone must NOT release final-page Paginated early: {ev:?}"
        );
    }
    diff_tx
        .send(vec![VectorDiff::Insert {
            index: 1,
            value: TestForwardItem::Event("$e1".to_owned()),
        }])
        .unwrap();
    let ev5 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ev6 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            ev5,
            crate::matrix::MatrixEvent::Timeline {
                ref messages,
                reached_start: true,
                ..
            } if messages.first().map(|m| m.id.as_str()) == Some("$e1")
        ),
        "final-page Timeline with oldest event must arrive BEFORE Paginated, got {ev5:?}"
    );
    assert!(matches!(
        ev6,
        crate::matrix::MatrixEvent::Paginated {
            generation: 7,
            reached_start: true,
        }
    ));

    // 4. Diffs applied BEFORE `Ctl` (after the settle window has elapsed so nothing is
    // pending or ready) release `Paginated` promptly without waiting for the 2 s backstop.
    tokio::time::sleep(Duration::from_millis(30)).await;
    diff_tx
        .send(vec![VectorDiff::Insert {
            index: 1,
            value: TestForwardItem::Event("$e0".to_owned()),
        }])
        .unwrap();
    let pre_ctl_tl = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        pre_ctl_tl,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. }
            if messages.first().map(|m| m.id.as_str()) == Some("$e0")
    ));
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: false,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e1".to_owned()),
            }),
        })
        .unwrap();
    let fast_ans = tokio::time::timeout(Duration::from_millis(500), events_rx.recv())
        .await
        .expect(
            "diffs already applied before Ctl must release Paginated well before the 2 s backstop",
        )
        .unwrap();
    assert!(matches!(
        fast_ans,
        crate::matrix::MatrixEvent::Paginated {
            generation: 7,
            reached_start: false,
        }
    ));

    drop(diff_tx);
    forwarder.await.unwrap();

    // 5. Empty page producing no front-event change still releases via the safety
    // backstop without wedging (tested with a dedicated short backstop).
    let (diff_tx2, diff_rx2) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx2, ctl_rx2) = unbounded_channel();
    let (events_tx2, mut events_rx2) = crate::matrix::matrix_event_channel();
    let (_ignored_tx2, ignored_rx2) = watch::channel(0u64);
    let (_own_tx2, own_rx2) = watch::channel(0u64);
    let mut init2 = Vector::new();
    init2.push_back(TestForwardItem::Event("$e0".to_owned()));
    let forwarder2 = tokio::spawn(async move {
        let changes = stream::unfold(diff_rx2, |mut rx| async move {
            rx.recv().await.map(|v| (v, rx))
        });
        crate::matrix::rooms::run_forward_loop(
            TestForwardHooks::new(7),
            "!r:example.org".to_owned(),
            events_tx2,
            init2,
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx2,
            own_rx2,
            None::<stream::Pending<()>>,
            None,
            ctl_rx2,
            Duration::from_millis(80),
        )
        .await;
    });
    let _ = tokio::time::timeout(Duration::from_secs(1), events_rx2.recv())
        .await
        .unwrap()
        .unwrap();
    ctl_tx2
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 7,
                reached_start: true,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e0".to_owned()),
            }),
        })
        .unwrap();
    let bounded = tokio::time::timeout(Duration::from_secs(1), events_rx2.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        bounded,
        crate::matrix::MatrixEvent::Paginated {
            generation: 7,
            reached_start: true,
        }
    ));
    drop(diff_tx2);
    forwarder2.await.unwrap();
}

/// A slow/stalled initial `load_pinned_events` fetch passed to `run_forward_loop` must
/// NOT block loop start-up or `ForwardCtl` pagination answers, and must still emit
/// `PinnedEvents` once the fetch resolves.
#[tokio::test]
async fn slow_initial_pin_load_does_not_block_forward_loop_or_pagination() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (pin_tx, pin_rx) = tokio::sync::oneshot::channel::<Vec<String>>();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (_own_tx, own_rx) = watch::channel(0u64);

    let forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            TestForwardHooks::new(3),
            "!r:example.org".to_owned(),
            events_tx,
            Vector::new(),
            changes,
            stream::pending::<Vec<String>>(),
            None,
            move || async move { pin_rx.await.ok() },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
        )
        .await;
    });

    // Initial empty PinnedEvents arrives immediately without waiting on `pin_rx`.
    let init = tokio::time::timeout(Duration::from_millis(150), events_rx.recv())
        .await
        .expect("run_forward_loop must not block start-up on slow initial pin load")
        .unwrap();
    assert!(matches!(
        init,
        crate::matrix::MatrixEvent::PinnedEvents { ref ids, .. } if ids.is_empty()
    ));

    // While initial pins are still pending (simulating a 502 retry), `ForwardCtl`
    // pagination answers immediately.
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 3,
                reached_start: false,
            },
            wait_for_diff: None,
        })
        .unwrap();
    let ev = tokio::time::timeout(Duration::from_millis(150), events_rx.recv())
        .await
        .expect("ForwardCtl must answer while initial pin fetch is still pending")
        .unwrap();
    assert!(matches!(
        ev,
        crate::matrix::MatrixEvent::Paginated {
            generation: 3,
            reached_start: false,
        }
    ));

    // When the off-startup pin fetch finishes, `PinnedEvents` surfaces cleanly.
    pin_tx.send(vec!["$pin1".to_owned()]).unwrap();
    let pin_ev = tokio::time::timeout(Duration::from_millis(150), events_rx.recv())
        .await
        .expect("initial pins must surface when ready")
        .unwrap();
    assert!(matches!(
        pin_ev,
        crate::matrix::MatrixEvent::PinnedEvents { ref ids, .. } if ids == &["$pin1"]
    ));

    drop(diff_tx);
    forwarder.await.unwrap();
}

/// Leaving a room while a live `Paginated` answer is deferred must flush that deferred
/// answer before `run_forward_loop` exits so the UI pagination spinner never wedges.
#[tokio::test]
async fn room_left_mid_page_flushes_deferred_paginated_before_forward_exits() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (_own_tx, own_rx) = watch::channel(0u64);

    let hooks = TestForwardHooks::new(9);
    let joined = Arc::clone(&hooks.joined);
    let mut initial_items = Vector::new();
    initial_items.push_back(TestForwardItem::Event("$e5".to_owned()));

    let forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            hooks,
            "!r:example.org".to_owned(),
            events_tx,
            initial_items,
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
        )
        .await;
    });

    let _ = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();

    // Defer a live back-page answer.
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 9,
                reached_start: false,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e5".to_owned()),
            }),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(events_rx.try_recv().is_err());

    // Room is left mid-page; the next stream event triggers the `!is_joined` exit.
    joined.store(false, Ordering::Release);
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$after_leave".to_owned()),
        }])
        .unwrap();

    tokio::time::timeout(Duration::from_secs(1), forwarder)
        .await
        .expect("forward loop must exit promptly once room is left")
        .unwrap();

    let flushed = tokio::time::timeout(Duration::from_millis(100), events_rx.recv())
        .await
        .expect("deferred Paginated must flush when room leaves mid-page")
        .unwrap();
    assert!(matches!(
        flushed,
        crate::matrix::MatrixEvent::Paginated {
            generation: 9,
            reached_start: false,
        }
    ));
}

/// On exit the forwarder sends the answer it deferred, then every answer still queued
/// in `ctl`, in that order, and takes no more.
#[tokio::test]
async fn drain_ctl_on_exit_sends_the_deferred_answer_then_every_queued_one_in_order() {
    use tokio::sync::mpsc::unbounded_channel;

    let (ctl_tx, mut ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let paginated = |generation| crate::matrix::MatrixEvent::Paginated {
        generation,
        reached_start: false,
    };
    for generation in [2, 3] {
        ctl_tx
            .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
                event: paginated(generation),
                wait_for_diff: None,
            })
            .unwrap();
    }
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushNow)
        .unwrap();
    let mut deferred = Some((
        paginated(1),
        crate::matrix::rooms::PageEffectFence {
            before_first_event: None,
        },
        crate::time::Instant::now(),
    ));
    crate::matrix::rooms::drain_ctl_on_exit(&mut ctl_rx, &mut deferred, &events_tx);

    assert!(deferred.is_none());
    let mut sent = Vec::new();
    while let Ok(event) = events_rx.try_recv() {
        match event {
            crate::matrix::MatrixEvent::Paginated { generation, .. } => sent.push(generation),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(sent, vec![1, 2, 3]);
    assert!(
        ctl_tx
            .send(crate::matrix::rooms::ForwardCtl::FlushNow)
            .is_err(),
        "nothing more is taken once the forwarder is gone"
    );
}

/// A plain flush (`NudgeSync`, a browser refocus) keeps a live page's deferred
/// answer until that page's diffs are in: it never comes before them.
#[tokio::test]
async fn a_plain_flush_never_releases_a_page_answer_before_the_pages_diffs() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (_own_tx, own_rx) = watch::channel(0u64);
    let mut initial_items = Vector::new();
    initial_items.push_back(TestForwardItem::Event("$e5".to_owned()));
    let _forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            TestForwardHooks::new(9),
            "!r:example.org".to_owned(),
            events_tx,
            initial_items,
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            Duration::from_secs(2),
        )
        .await;
    });
    let _pins = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();

    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 9,
                reached_start: false,
            },
            wait_for_diff: Some(crate::matrix::rooms::PageEffectFence {
                before_first_event: Some("$e5".to_owned()),
            }),
        })
        .unwrap();
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushNow)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Ok(event) = events_rx.try_recv() {
        assert!(
            !matches!(event, crate::matrix::MatrixEvent::Paginated { .. }),
            "a plain flush must not release the page's answer early"
        );
    }

    diff_tx
        .send(vec![VectorDiff::PushFront {
            value: TestForwardItem::Event("$e4".to_owned()),
        }])
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            first,
            crate::matrix::MatrixEvent::Timeline { ref messages, .. }
                if messages.first().map(|m| m.id.as_str()) == Some("$e4")
        ),
        "the page's Timeline comes first, got {first:?}"
    );
    assert!(matches!(
        second,
        crate::matrix::MatrixEvent::Paginated { generation: 9, .. }
    ));
}

/// A `ForwardCtl::FlushAndEmit` still queued in `ctl` when the forwarder exits (on
/// room-leave racing a diff in the same tick, or on a watch channel closing) is
/// drained and emitted so `loading_older` never wedges. (The two `select!` arms race
/// here, so this alone catches a missing drain only some of the time; the drain itself
/// is tested deterministically in
/// `drain_ctl_on_exit_sends_the_deferred_answer_then_every_queued_one_in_order`.)
#[tokio::test]
async fn queued_ctl_flush_and_emit_drains_on_every_forward_exit() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    // 1. Room left + diff + queued FlushAndEmit in the same tick.
    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored_rx) = watch::channel(0u64);
    let (_own_tx, own_rx) = watch::channel(0u64);

    let hooks = TestForwardHooks::new(11);
    let joined = Arc::clone(&hooks.joined);
    let forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            hooks,
            "!r:example.org".to_owned(),
            events_tx,
            Vector::new(),
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            Duration::from_secs(2),
        )
        .await;
    });
    let _ = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    // Queue a FlushAndEmit, flip joined=false, and send a diff in the same tick so
    // whichever select! arm runs first exits and MUST drain `ctl`.
    joined.store(false, Ordering::Release);
    ctl_tx
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 11,
                reached_start: false,
            },
            wait_for_diff: None,
        })
        .unwrap();
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$kicked".to_owned()),
        }])
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), forwarder)
        .await
        .expect("forwarder must exit promptly after room leave")
        .unwrap();
    let mut saw_paginated = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 11,
                reached_start: false,
            }
        ) {
            saw_paginated = true;
        }
    }
    assert!(
        saw_paginated,
        "queued FlushAndEmit must be drained even when diff arm sees !is_joined first"
    );

    // 2. Watch channel closes while a FlushAndEmit is queued in `ctl`.
    let (_diff_tx2, diff_rx2) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (ctl_tx2, ctl_rx2) = unbounded_channel();
    let (events_tx2, mut events_rx2) = crate::matrix::matrix_event_channel();
    let (ignored_tx2, ignored_rx2) = watch::channel(0u64);
    let (_own_tx2, own_rx2) = watch::channel(0u64);
    let forwarder2 = tokio::spawn(async move {
        let changes = stream::unfold(diff_rx2, |mut rx| async move {
            rx.recv().await.map(|v| (v, rx))
        });
        crate::matrix::rooms::run_forward_loop(
            TestForwardHooks::new(12),
            "!r:example.org".to_owned(),
            events_tx2,
            Vector::new(),
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx2,
            own_rx2,
            None::<stream::Pending<()>>,
            None,
            ctl_rx2,
            Duration::from_secs(2),
        )
        .await;
    });
    let _ = tokio::time::timeout(Duration::from_secs(1), events_rx2.recv())
        .await
        .unwrap()
        .unwrap();
    ctl_tx2
        .send(crate::matrix::rooms::ForwardCtl::FlushAndEmit {
            event: crate::matrix::MatrixEvent::Paginated {
                generation: 12,
                reached_start: true,
            },
            wait_for_diff: None,
        })
        .unwrap();
    drop(ignored_tx2);
    tokio::time::timeout(Duration::from_secs(1), forwarder2)
        .await
        .expect("forwarder must exit when ignored watch closes")
        .unwrap();
    let mut saw_paginated2 = false;
    while let Ok(ev) = events_rx2.try_recv() {
        if matches!(
            ev,
            crate::matrix::MatrixEvent::Paginated {
                generation: 12,
                reached_start: true,
            }
        ) {
            saw_paginated2 = true;
        }
    }
    assert!(
        saw_paginated2,
        "queued FlushAndEmit must be drained when ignored watch closes"
    );
}

/// `ignored.changed()` and `own_refresh.changed()` inside `run_forward_loop` both
/// flush any held diff and emit a fresh `Timeline` snapshot.
#[tokio::test]
async fn forward_loop_flushes_pending_diffs_on_ignored_and_own_refresh() {
    use futures::stream;
    use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::watch;

    let (diff_tx, diff_rx) = unbounded_channel::<Vec<VectorDiff<TestForwardItem>>>();
    let (_ctl_tx, ctl_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let (ignored_tx, ignored_rx) = watch::channel(0u64);
    let (own_tx, own_rx) = watch::channel(0u64);

    let hooks = TestForwardHooks::new(5);
    let ignored_flushes = Arc::clone(&hooks.ignored_flushes);
    let own_refresh_flushes = Arc::clone(&hooks.own_refresh_flushes);

    let forwarder = tokio::spawn(async move {
        let changes = stream::unfold(
            diff_rx,
            |mut rx| async move { rx.recv().await.map(|v| (v, rx)) },
        );
        crate::matrix::rooms::run_forward_loop(
            hooks,
            "!r:example.org".to_owned(),
            events_tx,
            Vector::new(),
            changes,
            stream::pending::<Vec<String>>(),
            Some(Vec::<String>::new()),
            || async { None },
            ignored_rx,
            own_rx,
            None::<stream::Pending<()>>,
            None,
            ctl_rx,
            crate::matrix::rooms::LIVE_PAGE_DIFF_WAIT,
        )
        .await;
    });

    let _ = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();

    // 1. First diff emits immediately (starts 20 ms settle window); second diff is held.
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$e1".to_owned()),
        }])
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        first,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 1
    ));
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$e2".to_owned()),
        }])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(3)).await;

    // Trigger ignored change while `$e2` is held -> flushes pending diff and emits len=2.
    ignored_tx.send(1).unwrap();
    let ev1 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev1,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 2
    ));
    assert_eq!(ignored_flushes.load(Ordering::SeqCst), 1);

    // 2. Third diff is held in the fresh settle window -> own_refresh flushes it too.
    diff_tx
        .send(vec![VectorDiff::PushBack {
            value: TestForwardItem::Event("$e3".to_owned()),
        }])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(3)).await;
    own_tx.send(1).unwrap();
    let ev2 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev2,
        crate::matrix::MatrixEvent::Timeline { ref messages, .. } if messages.len() == 3
    ));
    assert_eq!(own_refresh_flushes.load(Ordering::SeqCst), 1);

    drop(diff_tx);
    forwarder.await.unwrap();
}

/// Coalescing preserves `saw_clear` and `had_start` across buffered batches so a
/// `TimelineReset` is never lost when a clear is followed immediately by new items.
#[test]
fn timeline_due_preserves_clear_and_had_start_across_coalesced_batches() {
    let t0 = crate::time::Instant::now();
    let mut due = crate::matrix::rooms::TimelineDue::default();

    // First diff emits immediately.
    assert!(due.note(t0, false, false));
    assert_eq!(due.take_emitted(t0), (false, false));

    // 2 ms later: clear arrives while start was loaded -> buffered.
    let t1 = t0 + Duration::from_millis(2);
    assert!(!due.note(t1, true, true));
    assert!(due.pending());

    // 5 ms later: follow-up batch without clear and without start -> buffered, keeping flags.
    let t2 = t0 + Duration::from_millis(5);
    assert!(!due.note(t2, false, false));
    assert!(due.pending());

    // Flush consumes the preserved flags.
    let (saw_clear, had_start) = due.take_emitted(t0 + crate::matrix::rooms::TIMELINE_SETTLE);
    assert!(saw_clear, "saw_clear must survive coalescing");
    assert!(
        had_start,
        "had_start from before first buffered diff must survive"
    );
    assert!(!due.pending());
}

#[tokio::test]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn detached_timeline_reports_new_live_messages() {
    count_new_below("detached-new", false).await;
}

/// Six errors in a row have the worker start the sync anew (`sync_retry::SERVER_REPAIR_AFTER`):
/// the room's list of messages is built again then, with what came meanwhile already in it.
#[tokio::test]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn new_live_messages_count_when_the_sync_starts_anew() {
    count_new_below("detached-new-gap", true).await;
}

/// Alice reads far up in a room (`folder` holds her worker's files), and three messages come: one
/// of her own from elsewhere, two of bob's. Bob's are counted, also if the sync fails (`trouble`)
/// before they come and has to start anew.
async fn count_new_below(folder: &str, trouble: bool) {
    use crate::matrix::chaos::{Fault, Proxy, Rule};
    use matrix_sdk::Client;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use std::time::Duration;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let user = std::env::var("MATRIX_RAT_TEST_USER").unwrap_or_else(|_| "alice".to_owned());
    let password =
        std::env::var("MATRIX_RAT_TEST_PASSWORD").unwrap_or_else(|_| "alicepass".to_owned());
    let bob_name = std::env::var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|_| "bob".to_owned());
    let bob_pass =
        std::env::var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|_| "bobpass".to_owned());

    let alice_setup = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    alice_setup
        .matrix_auth()
        .login_username(&user, &password)
        .await
        .unwrap();
    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username(&bob_name, &bob_pass)
        .await
        .unwrap();

    let created = alice_setup.create_room(CreateRoom::new()).await.unwrap();
    let room_id = created.room_id().to_string();
    created
        .invite_user_by_id(bob.user_id().unwrap())
        .await
        .unwrap();
    let bob_room = bob.join_room_by_id(created.room_id()).await.unwrap();

    let mut first_event_id = None;
    for i in 0..65 {
        let sent = created
            .send(RoomMessageEventContent::text_plain(format!("old-{i:03}")))
            .await
            .unwrap();
        if i == 0 {
            first_event_id = Some(sent.response.event_id.to_string());
        }
    }
    let first_event_id = first_event_id.unwrap();

    let root = std::env::temp_dir().join(format!("matrix-rat-{folder}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let proxy = Proxy::start(&homeserver).await;
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: proxy.url.clone(),
        username: user,
        password: password.into(),
    });

    tokio::time::timeout(Duration::from_secs(30), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker event") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Sync(crate::matrix::SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(list) if list.iter().any(|r| r.id == room_id) => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for sync");

    // Open live first so the live timeline is warm and cached.
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let event = events.recv().await.expect("worker event");
            if let Some(ask) = asks_for_older(&event) {
                handle.send(ask);
            }
            match event {
                MatrixEvent::Timeline {
                    room_id: r,
                    generation: 1,
                    messages,
                    ..
                } if r == room_id && messages.iter().any(|m| m.body == "old-064") => return,
                MatrixEvent::ActionFailed(reason) => panic!("{reason}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out opening live room");

    // Jump to msg-000 into a detached `/context` timeline.
    handle.send(MatrixCmd::OpenEvent {
        room_id: room_id.clone(),
        event_id: first_event_id,
        thread_root: None,
        generation: 2,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::Timeline {
                    room_id: r,
                    generation: 2,
                    detached: Some(_),
                    ..
                } if r == room_id => return,
                MatrixEvent::JumpFailed { reason, .. } => panic!("{reason}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out opening detached timeline");

    if trouble {
        let error = Fault::Status {
            code: 500,
            errcode: "M_UNKNOWN",
            retry_after: None,
        };
        let on_the_room_list = Rule::on("/sync", error)
            .method("POST")
            .body("\"room-list\"");
        proxy.add(on_the_room_list.times(6));
    }

    // Alice sending from another client should NOT increment new count; Bob sending 2 should.
    created
        .send(RoomMessageEventContent::text_plain("own later message"))
        .await
        .unwrap();
    if trouble {
        // (Her message ends the question that waited at the server; the next one fails.)
        tokio::time::timeout(Duration::from_secs(30), async {
            while !matches!(
                events.recv().await.expect("worker event"),
                MatrixEvent::SyncTrouble(_)
            ) {}
        })
        .await
        .expect("timed out waiting for the sync to fail");
    }
    bob_room
        .send(RoomMessageEventContent::text_plain("bob while detached 1"))
        .await
        .unwrap();
    bob_room
        .send(RoomMessageEventContent::text_plain("bob while detached 2"))
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::DetachedNew {
                    generation: 2,
                    count,
                } if count >= 2 => {
                    assert_eq!(count, 2);
                    return;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for DetachedNew count == 2");

    let _ = created.leave().await;
    let _ = alice_setup.matrix_auth().logout().await;
    let _ = bob.matrix_auth().logout().await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}
