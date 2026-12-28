//! While another tab of the browser has the stores, or is about to, the worker may not write into
//! them (the write fence, see [`super::MatrixHandle::arm_write_fence`]). Here is how those who want
//! to write hear that they may again.

use tokio::sync::watch;

/// The word that the write fence came down ([`super::MatrixHandle::disarm_write_fence`]), for one of
/// those who wait for it. Each hears it, and also one that was busy when it came: nobody takes it
/// from another.
#[derive(Clone)]
pub(super) struct Unfenced(watch::Receiver<()>);

impl Unfenced {
    /// Of the fence whose end `comes_down` tells.
    pub(super) fn of(comes_down: &watch::Sender<()>) -> Self {
        Self(comes_down.subscribe())
    }

    /// Ends when the fence has come down since this last ended.
    pub(super) async fn again(&mut self) {
        if self.0.changed().await.is_err() {
            // Nobody is left who could take it down.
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

    /// Of a fence that nobody takes down.
    pub(super) fn never() -> Self {
        Self(watch::channel(()).1)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The token saver is not the only one that waits for the fence: everyone hears that it came
    /// down, also one that was busy meanwhile, and each time.
    #[tokio::test]
    async fn everyone_who_waits_for_the_write_fence_hears_that_it_came_down() {
        let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
        let waits = Unfenced::of(&handle.unfenced);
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
}
