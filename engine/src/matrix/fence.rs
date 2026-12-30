//! The write fence. Only one page of the browser app may have the stores of a session at a time.
//! A page that the browser freezes, or whose place another tab takes, may not write into them any
//! more, nor send what the page after it may send again: it puts up the fence, at once and in the
//! middle of whatever it does ([`super::MatrixHandle::arm_write_fence`]), and takes it down when
//! the stores are its own again ([`super::MatrixHandle::disarm_write_fence`]). In the terminal the
//! stores have a lock of their own, and the fence stays down.
//!
//! It is one of two things that keep the stores in the browser. The other is the gate in front of the
//! browser's databases (`web/db_gate.js`), which is shut at the same moments:
//!
//! - The gate refuses every write, also one that the SDK begins by itself, and undoes those that are
//!   under way. It cannot say what was in them. So if it has refused one, the SDK's memory is ahead of its
//!   stores, and a page that is still the owner has to load again.
//! - The fence keeps it from coming to that: whoever has asked the server for something gives up, before
//!   the SDK hears the answer. So that gets neither into the stores nor into the memory, and is asked for
//!   anew once the fence is down.
//!
//! If a page was frozen and the gate had nothing to refuse, it opens again, for whatever comes. An answer
//! to a question from before that may come only then, when the sync has told of something newer. That
//! one is kept out by the fence alone, which counts for whoever asked before it went up, also when it
//! is down again ([`WentUp`]).
//!
//! Whoever is about to write asks whether it is up. Here is how those hear of its end who have to
//! make up for what they could not write ([`Unfenced`]), and those of its beginning who have asked the
//! server for something that they are to write down ([`WentUp`]). (What is sent waits for its end, and
//! is given up when it goes up, by the same word: `outbox::Outbox`.)

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::watch;

/// Puts the fence up for good or for now, wherever that happens: `fenced` is for those who ask,
/// `is_up` wakes those who wait. In this order, so that whoever hears of it finds it up.
pub(super) fn put_up(fenced: &AtomicBool, is_up: &watch::Sender<bool>) {
    fenced.store(true, Ordering::SeqCst);
    is_up.send_replace(true);
}

/// The word whether the write fence is up, for one of those who wait for it. Each hears it, and
/// also one that was busy when it came: nobody takes it from another.
#[derive(Clone)]
pub(super) struct Unfenced(watch::Receiver<bool>);

impl Unfenced {
    /// Of the fence of which `up` says whether it is.
    pub(super) fn of(up: &watch::Sender<bool>) -> Self {
        Self(up.subscribe())
    }

    /// Ends when the fence has come down since this last ended, and is not up again already.
    pub(super) async fn again(&mut self) {
        loop {
            if self.0.changed().await.is_err() {
                // Nobody is left who could take it down.
                std::future::pending::<()>().await;
            }
            if !*self.0.borrow_and_update() {
                return;
            }
        }
    }

    /// Of a fence that nobody moves.
    #[cfg(test)]
    pub(super) fn never() -> Self {
        Self(watch::channel(false).1)
    }
}

/// Whether the write fence is up or was, since somebody asked for something. Also if it is down again
/// by the time that they look: the page may have been frozen for long, and what was asked for before
/// that is old.
pub(super) struct WentUp(watch::Receiver<bool>);

impl WentUp {
    /// `fence` says whether it is up. What it did before this moment does not count.
    pub(super) fn from_now(fence: &watch::Receiver<bool>) -> Self {
        let mut fence = fence.clone();
        fence.mark_unchanged();
        Self(fence)
    }

    pub(super) fn is_so(&self) -> bool {
        let is_up = self.0.borrow();
        // (It was down, so whatever was told of it since, it went up. The receiver itself says nothing of
        // that any more once nobody is left who could move the fence.)
        is_up.has_changed() || *is_up || super::is_browser_write_fenced_any()
    }

    /// Ends when it is so, maybe at once.
    pub(super) async fn until_so(&self) {
        if self.is_so() {
            return;
        }
        // (On a copy, which has seen as much: this one is to go on saying it.)
        if self.0.clone().changed().await.is_err() {
            // Nobody is left who could put it up.
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::time::Duration;

    use super::*;
    use crate::matrix::MatrixHandle;
    use crate::wakers::now;

    /// The token saver is not the only one that waits for the fence: everyone hears that it came
    /// down, also one that was busy meanwhile, and each time.
    #[tokio::test]
    async fn everyone_who_waits_for_the_write_fence_hears_that_it_came_down() {
        let (handle, _commands) = MatrixHandle::for_test();
        let waits = Unfenced::of(&handle.fence_is_up);
        let mut all = [waits.clone(), waits.clone(), waits];
        for _ in 0..2 {
            handle.arm_write_fence();
            let heard = futures::future::join_all(all.iter_mut().map(Unfenced::again));
            let heard = tokio::time::timeout(Duration::from_secs(5), heard);
            let comes_down = async { handle.disarm_write_fence() };
            let (heard, ()) = futures::join!(heard, comes_down);
            assert!(heard.is_ok(), "somebody was not told");
        }
        // Busy as it came down.
        handle.arm_write_fence();
        handle.disarm_write_fence();
        for waits in &mut all {
            let heard = tokio::time::timeout(Duration::from_secs(5), waits.again()).await;
            assert!(heard.is_ok(), "the word was lost");
        }
    }

    /// What was asked for before the fence is old after it, however short it was up.
    #[tokio::test]
    async fn that_the_fence_went_up_holds_for_whoever_asked_before_it_and_for_nobody_else() {
        let (handle, _commands) = MatrixHandle::for_test();
        let fence = handle.fence_is_up.subscribe();
        let before = WentUp::from_now(&fence);
        assert!(!before.is_so());
        {
            let mut waits = pin!(before.until_so());
            assert!(now(waits.as_mut()).await.is_none());
            handle.arm_write_fence();
            assert!(now(waits.as_mut()).await.is_some());
        }
        let behind = WentUp::from_now(&fence);
        assert!(before.is_so() && behind.is_so());
        handle.disarm_write_fence();
        let after = WentUp::from_now(&fence);
        for (since, is_so) in [(before, true), (behind, true), (after, false)] {
            assert_eq!(since.is_so(), is_so);
            // (Whoever waits for it changes nothing for who looks later.)
            assert_eq!(now(pin!(since.until_so())).await.is_some(), is_so);
            assert_eq!(since.is_so(), is_so);
        }
    }

    /// The end of a session lets go of the fence while somebody may still wait for an answer.
    #[tokio::test]
    async fn that_the_fence_went_up_is_known_also_once_nobody_is_left_who_could_move_it() {
        for moves in [&[true, false][..], &[true], &[]] {
            let fence = watch::Sender::new(false);
            let since = WentUp::from_now(&fence.subscribe());
            for is_up in moves {
                fence.send_replace(*is_up);
            }
            drop(fence);
            assert_eq!(since.is_so(), !moves.is_empty(), "{moves:?}");
        }
    }

    /// Somebody who has to make up for what the fence put off can do nothing while it is up.
    #[tokio::test]
    async fn that_the_fence_goes_up_wakes_nobody_who_waits_for_its_end() {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut waits = Unfenced::of(&handle.fence_is_up);
        {
            let mut again = pin!(waits.again());
            assert!(now(again.as_mut()).await.is_none());
            handle.arm_write_fence();
            assert!(now(again.as_mut()).await.is_none(), "it went up");
            handle.disarm_write_fence();
            assert!(now(again.as_mut()).await.is_some(), "it came down");
        }
        // Down and up again before anybody looked.
        handle.arm_write_fence();
        handle.disarm_write_fence();
        handle.arm_write_fence();
        assert!(now(pin!(waits.again())).await.is_none(), "it is up again");
        handle.disarm_write_fence();
        assert!(now(pin!(waits.again())).await.is_some());
    }
}
