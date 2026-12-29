//! Work with a file that is in memory already (a pasted picture, a recording) is done beside the
//! worker, for a few at a time in all rooms together. (Files on the disk have places of their own:
//! [`crate::user_fs`]. The browser has the page's thread only, and does such work in place.)
//!
//! What is begun cannot be stopped. The user may take the file out meanwhile and send the next,
//! which goes on at once: so a place is free only when its work has really ended, whether or not
//! somebody waits for it. However fast files are sent and taken out again, there are never more
//! of them in memory than there are places.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::task::JoinError;
use tokio::time::error::Elapsed;

use crate::rt;

/// How many there are.
pub(super) const PLACES: usize = 4;

/// The places of a session.
#[derive(Clone)]
pub(super) struct Places(Arc<Semaphore>);

impl Places {
    pub(super) fn new() -> Self {
        Self(Arc::new(Semaphore::new(PLACES)))
    }

    /// Does `work` once there is a place for it. An [`Elapsed`] if there is none, or if the work is
    /// not done, for as long as `longest`.
    pub(super) async fn work<T: Send + 'static>(
        &self,
        longest: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<Result<T, JoinError>, Elapsed> {
        // (An error would be that there are no places any more: nobody takes them away.)
        let place = rt::timeout(longest, Arc::clone(&self.0).acquire_owned()).await?;
        let work = tokio::task::spawn_blocking(move || {
            let _place = place;
            work()
        });
        rt::timeout(longest, work).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    /// Files are sent and taken out again, one after the other, faster than they are made ready.
    #[tokio::test(flavor = "multi_thread")]
    async fn work_that_is_given_up_keeps_its_place_until_it_ends() {
        let places = Places::new();
        let (begins, begun) = channel();
        let (let_go, held): (Sender<()>, Receiver<()>) = channel();
        let held = Arc::new(Mutex::new(held));
        let works = |n: usize| {
            let (places, begins, held) = (places.clone(), begins.clone(), Arc::clone(&held));
            let work = move || {
                begins.send(n).unwrap();
                // (Each is let go by a word of its own.)
                let _ = held.lock().unwrap().recv();
            };
            tokio::spawn(async move { places.work(LONG, work).await })
        };
        let begins = async |n: usize| {
            while begun.try_recv() != Ok(n) {
                rt::sleep(Duration::from_millis(5)).await;
            }
        };
        for n in 0..10 {
            let work = works(n);
            if n < PLACES {
                let begins = rt::timeout(LONG, begins(n)).await;
                begins.expect("there is a place");
            } else {
                rt::sleep(Duration::from_millis(20)).await;
            }
            assert!(!work.is_finished());
            work.abort();
            let _ = work.await;
        }
        assert!(begun.try_recv().is_err(), "there is no place for a fifth");
        // One of them ends, and there is a place for the next. The others that found none are gone.
        let_go.send(()).unwrap();
        let next = works(10);
        let begins = rt::timeout(LONG, begins(10)).await;
        begins.expect("there is a place again");
        drop(let_go);
        assert!(matches!(next.await, Ok(Ok(Ok(())))));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn work_that_panics_leaves_its_place() {
        let places = Places::new();
        for _ in 0..2 * PLACES {
            let work = places.work(LONG, || panic!("on purpose"));
            assert!(matches!(work.await, Ok(Err(_))));
        }
        assert!(matches!(places.work(LONG, || 1).await, Ok(Ok(1))));
    }
}
