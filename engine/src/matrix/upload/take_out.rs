//! The user takes a file out of a send that is still on its way: one that waits for the files before
//! it, or for its room's turn. Not one that is begun: that is read, and in the send queue soon.
//!
//! The user's word and the reading may come at the same moment. Which was first is decided here,
//! once ([`Files`]): either the file is out and never begun, or it is begun and stays.

use std::sync::Arc;

use tokio::sync::watch;

use super::Uploads;
use crate::matrix::MatrixEvent;
use crate::matrix::big_upload::SentNotes;
use crate::matrix::lanes::{Lanes, Rest};

/// A send that is on its way, for as long as a file can be taken out of it.
pub(super) struct OnWay {
    pub(super) send: u64,
    pub(super) files: Files,
    /// What is left of it in its lane.
    pub(super) rest: Rest,
    pub(super) noted: Option<SentNotes>,
}

impl Uploads {
    /// The user takes the file at `at` out of `send` (`MatrixCmd::TakeFileOut`), if it is not
    /// begun. The others go on in their order. What this gives back has the file noted for the
    /// next start, and is to forget it.
    pub(in crate::matrix) fn take_out(
        &self,
        send: u64,
        at: usize,
        lanes: &Lanes,
    ) -> Option<SentNotes> {
        let tell = |taken| {
            let told = MatrixEvent::FileTakenOut { send, at, taken };
            let _ = self.events.send(told);
        };
        let on_way = self.on_way.iter().find(|on_way| on_way.send == send);
        let Some(on_way) = on_way.filter(|it| it.files.take_out(at, || tell(true))) else {
            tell(false);
            return None;
        };
        lanes.take_out(&on_way.rest);
        on_way.noted.clone()
    }
}

/// The files of one send, by their places in it.
#[derive(Clone)]
pub(super) struct Files(Arc<watch::Sender<Now>>);

struct Now {
    /// The first that is not begun.
    next: usize,
    /// Whether each is out.
    out: Vec<bool>,
}

impl Files {
    pub(super) fn of(count: usize) -> Self {
        let out = vec![false; count];
        Self(Arc::new(watch::Sender::new(Now { next: 0, out })))
    }

    /// Takes out the file at `at`, unless that is begun. `tell` runs before the send can go on
    /// without it: the app is to hear of this before it hears that the send is over.
    fn take_out(&self, at: usize, tell: impl FnOnce()) -> bool {
        self.0.send_if_modified(|now| {
            let taken = at >= now.next && now.out.get(at) == Some(&false);
            if taken {
                now.out[at] = true;
                tell();
            }
            taken
        })
    }

    /// The file at `at` cannot be taken out any more from here on. False if it is out.
    pub(super) fn begin(&self, at: usize) -> bool {
        self.0.send_if_modified(|now| {
            let stays = !now.is_out(at);
            if stays {
                now.next = at + 1;
            }
            stays
        })
    }

    /// Its send is over: nothing else asks here any more.
    pub(super) fn is_over(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    pub(super) fn is_out(&self, at: usize) -> bool {
        self.0.borrow().is_out(at)
    }

    /// `work` for the file at `at`, given up if that is taken out: `None` then.
    pub(super) async fn unless_out<T>(
        &self,
        at: usize,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let mut now = self.0.subscribe();
        tokio::select! {
            biased;
            _ = now.wait_for(|now| now.is_out(at)) => None,
            made = work => Some(made),
        }
    }
}

impl Now {
    fn is_out(&self, at: usize) -> bool {
        self.out.get(at) == Some(&true)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    /// Both words come at the same moment, many times: one of them is first, and only one.
    #[test]
    fn a_file_is_taken_out_or_begun_and_never_both() {
        for _ in 0..2_000 {
            let files = Files::of(3);
            let together = Barrier::new(2);
            let told = AtomicBool::new(false);
            let (taken, begun) = std::thread::scope(|scope| {
                let takes = scope.spawn(|| {
                    together.wait();
                    files.take_out(1, || told.store(true, Ordering::SeqCst))
                });
                together.wait();
                let begun = files.begin(1);
                (takes.join().unwrap(), begun)
            });
            assert_ne!(taken, begun);
            assert_eq!(taken, files.is_out(1));
            assert_eq!(taken, told.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn only_a_file_that_is_there_and_not_begun_is_taken_out_and_once() {
        let files = Files::of(3);
        assert!(files.begin(0));
        let takes = |at| files.take_out(at, || {});
        let taken = [0, 1, 1, 2, 3].map(takes);
        assert_eq!(taken, [false, true, false, true, false]);
        assert_eq!([0, 1, 2].map(|at| files.begin(at)), [true, false, false]);
    }

    #[tokio::test]
    async fn work_for_a_file_that_is_taken_out_is_given_up() {
        let files = Files::of(2);
        let read = async { "read" };
        assert_eq!(files.unless_out(0, read).await, Some("read"));
        let never = files.unless_out(1, std::future::pending::<()>());
        let never = tokio::time::timeout(Duration::from_secs(5), never);
        let takes = async { assert!(files.take_out(1, || {})) };
        assert_eq!(futures::join!(never, takes).0, Ok(None));
        let read = async { "read" };
        assert_eq!(files.unless_out(1, read).await, None);
    }
}
