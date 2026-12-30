//! Asking a timeline for older messages, page by page, with a made-up timeline: when a page has come,
//! how large the next one is, and where it ends.

use std::sync::Arc;
use std::time::Duration;

use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};

use crate::collect::Cut;
use crate::matrix::collect::{LoadItem, MIN_PAGE, SettleTimes, UNREAD_EVENTS, load_from};

#[derive(Clone, Debug, PartialEq, Eq)]
enum FakeItem {
    Event(u32),
    Divider(u32),
    Start,
}

impl LoadItem for FakeItem {
    type Key = Self;

    fn is_event(&self) -> bool {
        matches!(self, Self::Event(_))
    }

    fn is_start(&self) -> bool {
        matches!(self, Self::Start)
    }

    fn key(&self) -> &Self::Key {
        self
    }
}

fn fake_events(range: std::ops::Range<u32>) -> Vector<FakeItem> {
    range.map(FakeItem::Event).collect()
}

fn push_front_events(range: std::ops::Range<u32>) -> Vec<VectorDiff<FakeItem>> {
    // Applied in order, pushing newest-of-batch first leaves `range` oldest-first.
    range
        .rev()
        .map(|id| VectorDiff::PushFront {
            value: FakeItem::Event(id),
        })
        .collect()
}

fn diff_stream(
    rx: tokio::sync::mpsc::UnboundedReceiver<Vec<VectorDiff<FakeItem>>>,
) -> impl futures::Stream<Item = Vec<VectorDiff<FakeItem>>> {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|diffs| (diffs, rx))
    })
}

fn fast_settle() -> SettleTimes {
    SettleTimes {
        page: Duration::from_millis(500),
        more: Duration::from_millis(250),
    }
}

#[tokio::test]
async fn loading_waits_for_the_cache_batch_after_a_short_lazy_page_and_does_not_overshoot() {
    // Reproduces a lazy-to-cache boundary (0 < skip_count < PAGE) followed by
    // 128-event disk chunks, with the read position at event 0. Without waiting
    // for the first call's follow-up disk chunk, a second page would be fired
    // while the first is still in flight and load past UNREAD_EVENTS into event 0.
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked_in = asked.clone();

    let (items, cut) = load_from(
        fake_events(440..460),
        diff_stream(rx),
        UNREAD_EVENTS,
        |_| {},
        |items| items.iter().any(|item| item == &FakeItem::Event(0)),
        move |ask| {
            let tx = tx.clone();
            let call = {
                let mut asked = asked_in.lock().unwrap();
                asked.push(ask);
                asked.len()
            };
            async move {
                match call {
                    1 => {
                        // Lazy skip tail arrives at once (< ask); disk chunk arrives later.
                        let _ = tx.send(push_front_events(410..440));
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            let _ = tx.send(push_front_events(282..410));
                        });
                        Some(false)
                    }
                    2 => {
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            let _ = tx.send(push_front_events(154..282));
                        });
                        Some(false)
                    }
                    3 => {
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            let _ = tx.send(push_front_events(26..154));
                        });
                        Some(false)
                    }
                    4 => {
                        // Reaching a 4th page would pull in the read marker at event 0.
                        let _ = tx.send(push_front_events(0..26));
                        Some(true)
                    }
                    _ => panic!("unexpected page {call}"),
                }
            }
        },
        fast_settle(),
    )
    .await;

    assert_eq!(cut, Some(Cut::Limit));
    assert_eq!(*asked.lock().unwrap(), vec![100, 100, 44]);
    assert!(!items.iter().any(|item| item == &FakeItem::Event(0)));
    assert_eq!(items.len(), 434);
    assert_eq!(items.front(), Some(&FakeItem::Event(26)));
    assert_eq!(items.back(), Some(&FakeItem::Event(459)));
}

#[tokio::test]
async fn loading_ignores_live_arrivals_and_updates_while_waiting_for_a_page() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked_in = asked.clone();

    let (items, cut) = load_from(
        fake_events(100..120),
        diff_stream(rx),
        120,
        |_| {},
        |_| false,
        move |ask| {
            let tx = tx.clone();
            asked_in.lock().unwrap().push(ask);
            async move {
                let _ = tx.send(vec![VectorDiff::PushBack {
                    value: FakeItem::Event(120),
                }]);
                let _ = tx.send(vec![VectorDiff::Set {
                    index: 0,
                    value: FakeItem::Event(100),
                }]);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = tx.send(push_front_events(0..100));
                });
                Some(false)
            }
        },
        fast_settle(),
    )
    .await;

    assert_eq!(cut, Some(Cut::Limit));
    assert_eq!(*asked.lock().unwrap(), vec![100]);
    assert_eq!(items.len(), 121);
    assert_eq!(items.front(), Some(&FakeItem::Event(0)));
    assert_eq!(items.back(), Some(&FakeItem::Event(120)));
}

#[tokio::test]
async fn loading_keeps_the_oldest_page_when_timeline_start_arrives_first() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

    let (items, cut) = load_from(
        fake_events(30..50),
        diff_stream(rx),
        500,
        |_| {},
        |_| false,
        move |_| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(vec![VectorDiff::PushFront {
                    value: FakeItem::Start,
                }]);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let diffs = (0..30)
                        .map(|id| VectorDiff::Insert {
                            index: usize::try_from(id).unwrap() + 1,
                            value: FakeItem::Event(id),
                        })
                        .collect();
                    let _ = tx.send(diffs);
                });
                Some(true)
            }
        },
        fast_settle(),
    )
    .await;

    assert_eq!(cut, None);
    assert_eq!(items.front(), Some(&FakeItem::Start));
    let events: Vec<u32> = items
        .iter()
        .filter_map(|item| match item {
            FakeItem::Event(id) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(events, (0..50).collect::<Vec<_>>());
}

#[tokio::test]
async fn loading_keeps_the_oldest_page_across_a_lazy_boundary_at_the_start() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked_in = asked.clone();

    let (items, cut) = load_from(
        fake_events(40..60),
        diff_stream(rx),
        500,
        |_| {},
        |_| false,
        move |ask| {
            let tx = tx.clone();
            asked_in.lock().unwrap().push(ask);
            async move {
                // Lazy tail first, then TimelineStart, then the final cache chunk.
                let _ = tx.send(push_front_events(30..40));
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let _ = tx.send(vec![VectorDiff::PushFront {
                        value: FakeItem::Start,
                    }]);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let diffs = (0..30)
                        .map(|id| VectorDiff::Insert {
                            index: usize::try_from(id).unwrap() + 1,
                            value: FakeItem::Event(id),
                        })
                        .collect();
                    let _ = tx.send(diffs);
                });
                Some(true)
            }
        },
        fast_settle(),
    )
    .await;

    assert_eq!(cut, None);
    assert_eq!(*asked.lock().unwrap(), vec![100]);
    assert_eq!(items.front(), Some(&FakeItem::Start));
    let events: Vec<u32> = items
        .iter()
        .filter_map(|item| match item {
            FakeItem::Event(id) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(events, (0..60).collect::<Vec<_>>());
}

#[tokio::test]
async fn loading_clamps_page_size_near_the_limit_with_a_minimum_floor() {
    // 30 remaining -> asks for 30, not PAGE (100).
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked_in = asked.clone();
    let (items, cut) = load_from(
        fake_events(30..350),
        diff_stream(rx),
        UNREAD_EVENTS,
        |_| {},
        |_| false,
        move |ask| {
            let tx = tx.clone();
            asked_in.lock().unwrap().push(ask);
            async move {
                let count = u32::from(ask);
                let _ = tx.send(push_front_events((30 - count)..30));
                Some(false)
            }
        },
        fast_settle(),
    )
    .await;
    assert_eq!(cut, Some(Cut::Limit));
    assert_eq!(*asked.lock().unwrap(), vec![30]);
    assert_eq!(items.len(), UNREAD_EVENTS);

    // 5 remaining -> floored at MIN_PAGE (20).
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked_in = asked.clone();
    let (_, cut) = load_from(
        fake_events(20..365),
        diff_stream(rx),
        UNREAD_EVENTS,
        |_| {},
        |_| false,
        move |ask| {
            let tx = tx.clone();
            asked_in.lock().unwrap().push(ask);
            async move {
                let _ = tx.send(push_front_events(0..u32::from(ask)));
                Some(false)
            }
        },
        fast_settle(),
    )
    .await;
    assert_eq!(cut, Some(Cut::Limit));
    assert_eq!(*asked.lock().unwrap(), vec![MIN_PAGE]);
}

#[tokio::test]
async fn loading_tracks_prepended_events_when_a_front_date_divider_is_replaced() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut initial = Vector::new();
    initial.push_back(FakeItem::Divider(1));
    for id in 50..70 {
        initial.push_back(FakeItem::Event(id));
    }

    let started = tokio::time::Instant::now();
    let (items, cut) = load_from(
        initial,
        diff_stream(rx),
        50,
        |_| {},
        |_| false,
        move |_| {
            let tx = tx.clone();
            async move {
                // DateDividerAdjuster removes the front divider, prepends the page
                // of 30 events and inserts a new front divider: net +30 items.
                let mut diffs = vec![VectorDiff::Remove { index: 0 }];
                diffs.extend(push_front_events(20..50));
                diffs.push(VectorDiff::PushFront {
                    value: FakeItem::Divider(0),
                });
                let _ = tx.send(diffs);
                Some(false)
            }
        },
        SettleTimes {
            page: Duration::from_secs(5),
            more: Duration::from_secs(5),
        },
    )
    .await;

    assert_eq!(cut, Some(Cut::Limit));
    assert!(started.elapsed() < Duration::from_secs(1));
    let events: Vec<u32> = items
        .iter()
        .filter_map(|item| match item {
            FakeItem::Event(id) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(events, (20..70).collect::<Vec<_>>());
}

#[tokio::test]
async fn loading_stops_at_once_when_pagination_fails() {
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let started = tokio::time::Instant::now();

    let (items, cut) = load_from(
        fake_events(0..20),
        diff_stream(rx),
        100,
        |_| {},
        |_| false,
        |_| async { None },
        SettleTimes {
            page: Duration::from_secs(5),
            more: Duration::from_secs(5),
        },
    )
    .await;

    assert_eq!(cut, Some(Cut::LoadFailed));
    assert_eq!(items.len(), 20);
    assert!(started.elapsed() < Duration::from_secs(1));
}
