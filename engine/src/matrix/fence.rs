//! The write fence. Only one page of the browser app may have the stores of a session at a time.
//! A page that the browser freezes, or whose place another tab takes, may not write into them any
//! more, nor send what the page after it may send again: it puts up the fence, at once and in the
//! middle of whatever it does ([`super::MatrixHandle::arm_write_fence`]), and takes it down when
//! the stores are its own again ([`super::MatrixHandle::disarm_write_fence`]). In the terminal the
//! stores have a lock of their own, and the fence stays down.
//!
//! Whoever is about to write asks whether it is up. Here is how those hear of it who wait: for its
//! end, to make up for what they could not write, or for its beginning, to give up what they have
//! under way.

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

    /// Whether the fence is up.
    pub(super) fn is_up(&self) -> bool {
        *self.0.borrow()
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

    /// Ends when the fence is up: at once if it is already.
    pub(super) async fn goes_up(mut self) {
        if self.0.wait_for(|up| *up).await.is_err() {
            // Nobody is left who could put it up.
            std::future::pending::<()>().await;
        }
    }

    /// Ends when `fenced` says that the fence is not up, maybe at once.
    pub(super) async fn while_fenced(mut self, fenced: impl Fn() -> bool) {
        // How often it came down until now says nothing about the next time.
        self.0.borrow_and_update();
        while fenced() {
            self.again().await;
        }
    }

    /// Of a fence that nobody moves.
    pub(super) fn never() -> Self {
        Self(watch::channel(false).1)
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
        handle.disarm_write_fence();
        for waits in &mut all {
            let heard = tokio::time::timeout(Duration::from_secs(5), waits.again()).await;
            assert!(heard.is_ok(), "the word was lost");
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

    /// The worker puts it up as well, when it is abandoned.
    #[tokio::test]
    async fn whoever_puts_the_fence_up_wakes_those_who_wait_for_that() {
        let (fenced, is_up) = (AtomicBool::new(false), watch::Sender::new(false));
        let waits = Unfenced::of(&is_up);
        let mut waits = pin!(waits.goes_up());
        assert!(now(waits.as_mut()).await.is_none());
        put_up(&fenced, &is_up);
        assert!(now(waits).await.is_some());
        assert!(fenced.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn whoever_has_to_give_up_hears_that_the_fence_goes_up_and_also_that_it_is() {
        let (handle, _commands) = MatrixHandle::for_test();
        let waits = Unfenced::of(&handle.fence_is_up);
        let mut before = pin!(waits.clone().goes_up());
        assert!(now(before.as_mut()).await.is_none(), "it is down");
        handle.arm_write_fence();
        assert!(now(before.as_mut()).await.is_some());
        // Only began to wait as it was up already.
        assert!(now(pin!(waits.clone().goes_up())).await.is_some());
        // Up and down again meanwhile: a sending that begins now has nothing to fear.
        handle.disarm_write_fence();
        assert!(now(pin!(waits.goes_up())).await.is_none());
        assert!(now(pin!(Unfenced::never().goes_up())).await.is_none());
    }
}
