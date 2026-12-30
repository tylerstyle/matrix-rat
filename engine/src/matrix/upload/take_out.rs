//! The user takes a file out of a send that is still on its way: one that waits for the files before
//! it or for its room's turn, that is being read or made ready, or that waits for the send queue.
//! Not one that is being written into that: it is there in a moment, a message on its way in the
//! timeline, and can be cancelled as one.
//!
//! The user's word and the writing may come at the same moment. Which was first is decided here,
//! once ([`Files`]): either the file is out and never written, or it is written and stays.
//!
//! What is done for a file that is taken out is given up at once, and the next goes on. A read, or
//! the work on a picture, may have to run to its end all the same. Nobody waits for that, but it
//! keeps its place until then ([`crate::user_fs`], `places.rs`): however many files are taken
//! out, no more of them are in memory than otherwise.

use std::sync::Arc;

use tokio::sync::watch;

use super::Uploads;
use crate::matrix::big_upload::SentNotes;
use crate::matrix::lanes::{Lanes, Rest};
use crate::matrix::{MatrixEvent, MatrixEventTx};

/// A send that is on its way, for as long as a file can be taken out of it.
pub(super) struct OnWay {
    pub(super) send: u64,
    pub(super) files: Files,
    /// What is left of it in its lane.
    pub(super) rest: Rest,
    pub(super) noted: Option<SentNotes>,
}

impl Uploads {
    /// The user takes the file at `at` out of `send` (`MatrixCmd::TakeFileOut`), if that is still
    /// on its way and the file is not being written. The others go on in their order.
    pub(in crate::matrix) fn take_out(&mut self, send: u64, at: usize, lanes: &Lanes) {
        let mut all = self.on_way.iter();
        let on_way = all.find(|it| it.send == send && !it.files.is_over());
        if on_way.is_some_and(|it| it.files.is_out(at)) {
            // The user is impatient. The answer to the first time is on its way, or there.
            return;
        }
        let Some(on_way) = on_way.filter(|it| it.files.take_out(at)) else {
            let taken = false;
            let told = MatrixEvent::FileTakenOut { send, at, taken };
            let _ = self.events.send(told);
            return;
        };
        let out = Out {
            send,
            at,
            files: on_way.files.clone(),
            rest: on_way.rest.clone(),
            lanes: lanes.clone(),
            events: self.events.clone(),
        };
        // Its note for the next start goes before the app hears of it. So a file that the app knows
        // to be out does not come back, also if the worker crashes right then. The app hears of it
        // in any case: a note that cannot go now goes with the end of the send (`Batch::run`).
        match on_way.noted.clone() {
            Some(noted) => self.once_forgotten(async move { noted.forget(at).await }, out),
            None => drop(out),
        }
    }
}

/// A file that is taken out. As this is dropped the app hears of it, and what is left of its send
/// goes on. Nothing does before that, so it happens also if the session stops first. (Its note may
/// still be there then. It goes with the end of the session; if the worker crashes, the app knows
/// that this file is not lost.)
struct Out {
    send: u64,
    at: usize,
    files: Files,
    rest: Rest,
    lanes: Lanes,
    events: MatrixEventTx,
}

impl Drop for Out {
    fn drop(&mut self) {
        let told = MatrixEvent::FileTakenOut {
            send: self.send,
            at: self.at,
            taken: true,
        };
        let _ = self.events.send(told);
        self.files.told();
        self.lanes.take_out(&self.rest);
    }
}

/// The files of one send, by their places in it.
#[derive(Clone)]
pub(super) struct Files(Arc<watch::Sender<Now>>);

#[derive(Default)]
struct Now {
    /// The first that is not dealt with, nor being written.
    next: usize,
    /// Whether each is out.
    out: Vec<bool>,
    /// How many of these the app does not know of yet.
    untold: usize,
}

impl Files {
    pub(super) fn of(count: usize) -> Self {
        let out = vec![false; count];
        Self(Arc::new(watch::Sender::new(Now {
            out,
            ..Now::default()
        })))
    }

    /// Takes out the file at `at`, unless that is [begun](Self::begin). The app is to be
    /// [told](Self::told).
    fn take_out(&self, at: usize) -> bool {
        self.0.send_if_modified(|now| {
            let taken = at >= now.next && now.out.get(at) == Some(&false);
            if taken {
                now.out[at] = true;
                now.untold += 1;
            }
            taken
        })
    }

    /// The file at `at` is written now, or told of as one that cannot be sent, and cannot be taken
    /// out any more. False if it is out.
    pub(super) fn begin(&self, at: usize) -> bool {
        self.0.send_if_modified(|now| {
            let stays = !now.is_out(at);
            if stays {
                now.next = at + 1;
            }
            stays
        })
    }

    /// The app was told of one that is out.
    fn told(&self) {
        self.0.send_modify(|now| now.untold -= 1);
    }

    /// Waits until the app knows of all that are out. What comes after them it is told later.
    pub(super) async fn all_told(&self) {
        let _ = self.0.subscribe().wait_for(|now| now.untold == 0).await;
    }

    /// The send ends, and with it what can be taken out: what is said of the send now is true of
    /// all that are left. Whether there are any from `from` on that are not out.
    pub(super) fn close(&self, from: usize) -> bool {
        let mut is_left = false;
        self.0.send_modify(|now| {
            now.next = now.out.len();
            is_left = now.out.iter().skip(from).any(|is_out| !is_out);
        });
        is_left
    }

    /// Its send is over: nothing else asks here any more.
    pub(super) fn is_over(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    /// Whether the file at `at` is out.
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

    /// What `look` at the file at `at` has against sending any of them: nothing if that one is
    /// taken out, also in the same moment. The one that is to blame stays.
    pub(super) async fn against(
        &self,
        at: usize,
        look: impl Future<Output = Option<String>>,
    ) -> Option<String> {
        let why = self.unless_out(at, look).await.flatten();
        why.filter(|_| self.begin(at))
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
    use std::time::Duration;

    use super::*;

    /// Both words come at the same moment, many times: one of them is first, and only one.
    #[test]
    fn a_file_is_taken_out_or_begun_and_never_both() {
        for _ in 0..2_000 {
            let files = Files::of(3);
            let together = Barrier::new(2);
            let (taken, begun) = std::thread::scope(|scope| {
                let takes = scope.spawn(|| {
                    together.wait();
                    files.take_out(1)
                });
                together.wait();
                let begun = files.begin(1);
                (takes.join().unwrap(), begun)
            });
            assert_ne!(taken, begun);
            assert_eq!(taken, files.is_out(1));
        }
    }

    #[test]
    fn only_a_file_that_is_there_and_not_begun_is_taken_out_and_once() {
        let files = Files::of(3);
        assert!(files.begin(0));
        let taken = [0, 1, 1, 2, 3].map(|at| files.take_out(at));
        assert_eq!(taken, [false, true, false, true, false]);
        assert_eq!([0, 1, 2].map(|at| files.begin(at)), [true, false, false]);
    }

    /// What is said of the end of a send is true of the files that are not out by then, and stays
    /// so.
    #[test]
    fn no_file_is_taken_out_once_the_send_ends() {
        let files = Files::of(3);
        assert!(files.begin(0));
        assert!(files.take_out(2));
        assert!(files.close(1));
        assert!(!files.take_out(1));
        assert!(!files.close(2), "the last one is out");
    }

    #[tokio::test]
    async fn work_for_a_file_that_is_taken_out_is_given_up() {
        let files = Files::of(2);
        let read = async { "read" };
        assert_eq!(files.unless_out(0, read).await, Some("read"));
        let never = files.unless_out(1, std::future::pending::<()>());
        let never = tokio::time::timeout(Duration::from_secs(5), never);
        let takes = async { assert!(files.take_out(1)) };
        assert_eq!(futures::join!(never, takes).0, Ok(None));
        let read = async { "read" };
        assert_eq!(files.unless_out(1, read).await, None);
    }

    /// The user takes out a picture in the moment in which its metadata turns out to stay: that
    /// one is no reason any more to send none of the others.
    #[tokio::test]
    async fn a_file_that_is_taken_out_has_nothing_against_the_others() {
        let files = Files::of(2);
        let look = async {
            assert!(files.take_out(0));
            Some("why".to_owned())
        };
        assert_eq!(files.against(0, look).await, None);
        let look = async { Some("why".to_owned()) };
        assert_eq!(files.against(1, look).await.as_deref(), Some("why"));
        assert!(!files.take_out(1), "what is to blame is not taken out");
    }
}
