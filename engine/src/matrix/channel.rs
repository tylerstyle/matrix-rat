//! Coalescing worker-to-UI event channel.
//!
//! Latest-value snapshots (`Timeline`, `Rooms`, `Spaces`, `Typing`, `DetachedNew`,
//! `PinnedEvents`, `OwnProfile`) overwrite their single slot per snapshot key in
//! [`HeldEvents`] (respecting session boundaries and keeping at most one
//! `TimelineReset` + one `Timeline` per `(room_id, generation)`), keeping queued
//! snapshot memory `O(1)` per snapshot key even if the UI thread stalls on a frozen SSH
//! terminal. Replies and one-shot events (`Paginated*`, `FileSaved`, `Archived`,
//! `Notice`, `LoggedOut`, `WorkerCrashed`, etc.) stay lossless in FIFO order, replaced
//! payloads are freed outside the mutex lock, and sending never blocks or deadlocks the
//! worker.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use tokio::sync::mpsc::error::{SendError, TryRecvError};

use super::MatrixEvent;
use crate::locks::lock_or_recover;
use crate::shell::held_events::HeldEvents;

struct Inner {
    held: HeldEvents,
    senders: usize,
    closed: bool,
    waker: Option<Waker>,
}

struct Shared {
    inner: Mutex<Inner>,
    /// Answers that work under way owes and has not given yet (the worker's `Owed`).
    owed: AtomicUsize,
}

/// Sender half of the coalescing worker-to-UI [`MatrixEvent`] channel.
pub struct MatrixEventTx {
    shared: Arc<Shared>,
}

/// Receiver half of the coalescing worker-to-UI [`MatrixEvent`] channel.
pub struct MatrixEventRx {
    shared: Arc<Shared>,
}

/// Creates a coalescing worker-to-UI [`MatrixEvent`] channel pair.
pub fn matrix_event_channel() -> (MatrixEventTx, MatrixEventRx) {
    let shared = Arc::new(Shared {
        inner: Mutex::new(Inner {
            held: HeldEvents::default(),
            senders: 1,
            closed: false,
            waker: None,
        }),
        owed: AtomicUsize::new(0),
    });
    (
        MatrixEventTx {
            shared: Arc::clone(&shared),
        },
        MatrixEventRx { shared },
    )
}

impl Clone for MatrixEventTx {
    fn clone(&self) -> Self {
        let mut inner = lock_or_recover(&self.shared.inner);
        inner.senders = inner.senders.saturating_add(1);
        drop(inner);
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for MatrixEventTx {
    fn drop(&mut self) {
        let waker = {
            let mut inner = lock_or_recover(&self.shared.inner);
            inner.senders = inner.senders.saturating_sub(1);
            if inner.senders == 0 {
                inner.waker.take()
            } else {
                None
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for MatrixEventTx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixEventTx").finish_non_exhaustive()
    }
}

impl MatrixEventTx {
    /// Queues `event` without blocking, coalescing latest-value snapshots in place.
    /// Returns `Err(Box::new(SendError(event)))` if [`MatrixEventRx`] has been dropped.
    pub fn send(&self, event: MatrixEvent) -> Result<(), Box<SendError<MatrixEvent>>> {
        let (waker, dropped) = {
            let mut inner = lock_or_recover(&self.shared.inner);
            if inner.closed {
                return Err(Box::new(SendError(event)));
            }
            let dropped = inner.held.push_returning_replaced(event);
            (inner.waker.take(), dropped)
        };
        drop(dropped);
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        lock_or_recover(&self.shared.inner).closed
    }

    /// Counts one more answer owed by work under way, until [`Self::answer_given`].
    pub(crate) fn answer_owed(&self) {
        self.shared.owed.fetch_add(1, Ordering::SeqCst);
    }

    /// An answer owed was given (or its work let it go).
    pub(crate) fn answer_given(&self) {
        let _ = self
            .shared
            .owed
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |owed| {
                owed.checked_sub(1)
            });
    }

    /// How many answers owed are not given yet (for the crash's supervisor).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn answers_owed(&self) -> usize {
        self.shared.owed.load(Ordering::SeqCst)
    }
}

impl Drop for MatrixEventRx {
    fn drop(&mut self) {
        let dropped = {
            let mut inner = lock_or_recover(&self.shared.inner);
            inner.closed = true;
            inner.waker = None;
            inner.held.clear_returning()
        };
        drop(dropped);
    }
}

impl std::fmt::Debug for MatrixEventRx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixEventRx").finish_non_exhaustive()
    }
}

impl MatrixEventRx {
    /// Polls for the next event, registering `cx.waker()` if the queue is currently empty.
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<MatrixEvent>> {
        let mut inner = lock_or_recover(&self.shared.inner);
        if let Some(event) = inner.held.pop() {
            return Poll::Ready(Some(event));
        }
        if inner.senders == 0 {
            return Poll::Ready(None);
        }
        inner.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// Receives the next event, waiting asynchronously until one arrives or all senders
    /// are dropped (`None`). Cancel-safe inside `tokio::select!`.
    pub async fn recv(&mut self) -> Option<MatrixEvent> {
        std::future::poll_fn(|cx| self.poll_recv(cx)).await
    }

    /// Pops the next queued event immediately without waiting.
    pub fn try_recv(&mut self) -> Result<MatrixEvent, TryRecvError> {
        let mut inner = lock_or_recover(&self.shared.inner);
        if let Some(event) = inner.held.pop() {
            return Ok(event);
        }
        if inner.senders == 0 {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    /// Returns `true` when no events are currently queued.
    pub fn is_empty(&self) -> bool {
        lock_or_recover(&self.shared.inner).held.is_empty()
    }

    /// Number of coalesced events currently buffered (for tests).
    #[cfg(test)]
    pub fn queued_len(&self) -> usize {
        lock_or_recover(&self.shared.inner).held.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matrix::{OwnProfile, RoomCategory, RoomSummary, SpaceSummary};
    use crate::model::Message;

    fn timeline_event(n: usize) -> MatrixEvent {
        MatrixEvent::Timeline {
            room_id: "!r:example.org".to_owned(),
            generation: 1,
            messages: vec![Message {
                id: format!("m{n}"),
                body: format!("msg {n}"),
                ..Message::default()
            }],
            reached_start: false,
            detached: None,
        }
    }

    fn rooms_event(n: usize) -> MatrixEvent {
        MatrixEvent::Rooms(vec![RoomSummary {
            id: "!r:example.org".to_owned(),
            name: format!("Room {n}"),
            category: RoomCategory::Room,
            notifications: n as u64,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: true,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        }])
    }

    /// Pushing thousands of high-rate latest-value snapshots while the
    /// receiver is paused (e.g. frozen SSH stdout) stays strictly O(1) in memory while
    /// preserving all one-shot events in exact FIFO order and delivering the latest snapshots.
    #[tokio::test]
    async fn paused_receiver_coalesces_snapshots_to_o1_while_preserving_one_shots() {
        let (tx, mut rx) = matrix_event_channel();

        for i in 0..1_000usize {
            tx.send(timeline_event(i)).unwrap();
            tx.send(rooms_event(i)).unwrap();
            if i < 500 {
                tx.send(MatrixEvent::Spaces(vec![SpaceSummary {
                    id: "!s:example.org".to_owned(),
                    name: format!("Space {i}"),
                    ..SpaceSummary::default()
                }]))
                .unwrap();
                tx.send(MatrixEvent::OwnProfile(OwnProfile {
                    display_name: Some(format!("Alice {i}")),
                    avatar: None,
                    room_names: Default::default(),
                }))
                .unwrap();
                tx.send(MatrixEvent::PinnedEvents {
                    room_id: "!r:example.org".to_owned(),
                    ids: vec![format!("$pin{i}")],
                })
                .unwrap();
            }
            if i % 20 == 0 {
                tx.send(MatrixEvent::Paginated {
                    generation: i as u64,
                    reached_start: false,
                })
                .unwrap();
            }
        }

        // 5 snapshot slots (Timeline, Rooms, Spaces, OwnProfile, PinnedEvents) + 50 one-shot
        // Paginated replies = 55 total entries despite 3,550 sends!
        assert_eq!(
            rx.queued_len(),
            55,
            "snapshots must coalesce in place to O(1) slots"
        );

        let mut paginated_gens = Vec::new();
        let mut last_timeline_body = None;
        let mut last_room_name = None;
        let mut last_space_name = None;
        let mut last_own_name = None;
        let mut last_pin = None;

        while let Ok(ev) = rx.try_recv() {
            match ev {
                MatrixEvent::Timeline { messages, .. } => {
                    last_timeline_body = messages.first().map(|m| m.body.clone());
                }
                MatrixEvent::Rooms(rooms) => {
                    last_room_name = rooms.first().map(|r| r.name.clone());
                }
                MatrixEvent::Spaces(spaces) => {
                    last_space_name = spaces.first().map(|s| s.name.clone());
                }
                MatrixEvent::OwnProfile(profile) => {
                    last_own_name = profile.display_name;
                }
                MatrixEvent::PinnedEvents { ids, .. } => {
                    last_pin = ids.first().cloned();
                }
                MatrixEvent::Paginated { generation, .. } => {
                    paginated_gens.push(generation);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }

        assert_eq!(last_timeline_body.as_deref(), Some("msg 999"));
        assert_eq!(last_room_name.as_deref(), Some("Room 999"));
        assert_eq!(last_space_name.as_deref(), Some("Space 499"));
        assert_eq!(last_own_name.as_deref(), Some("Alice 499"));
        assert_eq!(last_pin.as_deref(), Some("$pin499"));
        let expected_gens: Vec<u64> = (0..1_000).step_by(20).map(|i| i as u64).collect();
        assert_eq!(paginated_gens, expected_gens);
    }

    /// Sender drop wakes awaiting `recv()` with `None`, receiver drop closes sends, and
    /// repeated `TimelineReset` + `Timeline` bursts keep at most one reset and one
    /// timeline per key while preserving ordering after intervening one-shots.
    #[tokio::test]
    async fn channel_close_wakeups_and_barriers_work() {
        let (tx, mut rx) = matrix_event_channel();
        tx.send(timeline_event(1)).unwrap();
        tx.send(MatrixEvent::Paginated {
            generation: 1,
            reached_start: true,
        })
        .unwrap();
        for i in 0..50usize {
            tx.send(MatrixEvent::TimelineReset {
                room_id: "!r:example.org".to_owned(),
                generation: 1,
            })
            .unwrap();
            tx.send(timeline_event(10 + i)).unwrap();
        }
        // Intervening Paginated + at most one TimelineReset + latest Timeline (59): 3 total!
        assert_eq!(rx.queued_len(), 3);

        assert!(matches!(
            rx.recv().await,
            Some(MatrixEvent::Paginated {
                generation: 1,
                reached_start: true,
            })
        ));
        assert!(matches!(
            rx.recv().await,
            Some(MatrixEvent::TimelineReset { .. })
        ));
        assert!(matches!(
            rx.recv().await,
            Some(MatrixEvent::Timeline { messages, .. }) if messages[0].body == "msg 59"
        ));

        // Dropping the last sender wakes a blocked `recv().await` with `None`.
        let tx2 = tx.clone();
        drop(tx);
        let waiter = tokio::spawn(async move { rx.recv().await });
        tokio::task::yield_now().await;
        drop(tx2);
        assert!(waiter.await.unwrap().is_none());

        // Dropping the receiver marks senders closed and refuses sends without blocking.
        let (tx, rx) = matrix_event_channel();
        assert!(!tx.is_closed());
        drop(rx);
        assert!(tx.is_closed());
        assert!(tx.send(MatrixEvent::WorkerCrashed).is_err());
    }
}
