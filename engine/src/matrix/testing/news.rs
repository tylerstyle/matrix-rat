//! Waiting for two pieces of news when either can come first.
//!
//! The worker tells much only when it changes: who is in a room, what its picture is, the list of
//! the rooms. A test that gives a command, waits for its answer and drops everything that comes
//! meanwhile has dropped what the command changed too, if that was told before the answer. It then
//! waits for it for nothing. [`News`] keeps what came, and the next wait looks there first:
//!
//! ```text
//! let mut news = alice.ask(ManageCmd::Kick { … });
//! done(&mut news, Change::Kick).await;
//! info(&mut news, &room_id, |d| d.members.len() == 1).await;
//! ```
//!
//! **One `News` is for one command.** It begins with the command and holds nothing from before it,
//! because what was true then can look like the answer: a room has no picture after it was removed,
//! and had none before it was set. What the worker was about to tell when the command came is heard
//! after it all the same. So where the old state looks like the new one, the test first waits until
//! it has seen the state between the two (here, the picture).

use crate::matrix::{MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle};

/// What a test hears the worker with: [`MatrixEventRx`] drops what was not waited for, and
/// [`News`] keeps it.
pub(in crate::matrix) trait Listen {
    /// What `pick` takes from the first piece of news that it takes something from. That piece is
    /// used up: the next wait does not get it again.
    async fn hear<T>(&mut self, pick: impl FnMut(&MatrixEvent) -> Option<T>) -> T;
}

impl Listen for MatrixEventRx {
    async fn hear<T>(&mut self, mut pick: impl FnMut(&MatrixEvent) -> Option<T>) -> T {
        loop {
            let event = self.recv().await.expect("worker stopped");
            if let Some(found) = pick(&event) {
                return found;
            }
        }
    }
}

/// What a worker told since a moment of the test's choosing.
pub(in crate::matrix) struct News<'a> {
    events: &'a mut MatrixEventRx,
    /// What came and was not waited for yet, the oldest first.
    kept: Vec<MatrixEvent>,
}

impl<'a> News<'a> {
    /// What comes from now on. For a worker that hears of what another one is told to do: call
    /// this before the command is given.
    pub(in crate::matrix) fn from_now(events: &'a mut MatrixEventRx) -> Self {
        while let Ok(old) = events.try_recv() {
            if let MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) = old {
                panic!("{err}");
            }
        }
        Self {
            events,
            kept: Vec::new(),
        }
    }

    /// Gives `command` to the worker and hears what comes from then on.
    pub(in crate::matrix) fn of(
        handle: &MatrixHandle,
        events: &'a mut MatrixEventRx,
        command: MatrixCmd,
    ) -> Self {
        let news = Self::from_now(events);
        handle.send(command);
        news
    }
}

impl Listen for News<'_> {
    async fn hear<T>(&mut self, mut pick: impl FnMut(&MatrixEvent) -> Option<T>) -> T {
        let mut kept = self.kept.iter().enumerate();
        if let Some((at, found)) = kept.find_map(|(at, event)| Some((at, pick(event)?))) {
            self.kept.remove(at);
            return found;
        }
        loop {
            let event = self.events.recv().await.expect("worker stopped");
            match pick(&event) {
                Some(found) => return found,
                None => self.kept.push(event),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;

    use super::*;
    use crate::matrix::matrix_event_channel;

    const BOB: &str = "@bob:localhost";

    /// The list of who is ignored, with Bob in it or not.
    fn ignored(bob: bool) -> MatrixEvent {
        MatrixEvent::IgnoredUsers(bob.then(|| BOB.to_owned()).into_iter().collect())
    }

    /// Waits for a list with Bob in it, or for one without him.
    async fn list(events: &mut impl Listen, bob: bool) {
        let wanted = |event: &MatrixEvent| matches!(event, MatrixEvent::IgnoredUsers(who) if who.iter().any(|one| one == BOB) == bob);
        events.hear(|event| wanted(event).then_some(())).await;
    }

    /// Waits for the next answer about a report.
    async fn answer(events: &mut impl Listen) -> Result<(), String> {
        let wait = events.hear(|event| match event {
            MatrixEvent::ReportResult(result) => Some(result.clone()),
            _ => None,
        });
        wait.await
    }

    #[tokio::test]
    async fn what_came_before_the_answer_is_there_for_the_wait_after_it() {
        let (worker, mut events) = matrix_event_channel();
        let tell = || {
            worker.send(ignored(true)).unwrap();
            worker.send(MatrixEvent::ReportResult(Ok(()))).unwrap();
        };
        let mut news = News::from_now(&mut events);
        tell();
        answer(&mut news).await.unwrap();
        list(&mut news, true).now_or_never().expect("it was kept");

        // The channel itself has dropped it by then.
        tell();
        answer(&mut events).await.unwrap();
        assert!(list(&mut events, true).now_or_never().is_none());
    }

    #[tokio::test]
    async fn what_was_told_before_the_command_answers_nothing_after_it() {
        let (worker, mut events) = matrix_event_channel();
        let (handle, mut commands) = MatrixHandle::for_test();
        worker.send(ignored(false)).unwrap();
        let mut news = News::of(&handle, &mut events, MatrixCmd::Logout);
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
        assert!(list(&mut news, false).now_or_never().is_none());
        worker.send(ignored(true)).unwrap();
        worker.send(ignored(false)).unwrap();
        list(&mut news, false).now_or_never().expect("it is new");
    }

    /// Two answers of the same kind, as the steps of one exchange: the first wait gets the first of
    /// them, and no wait gets one that another had.
    #[tokio::test]
    async fn each_piece_of_news_answers_one_wait_and_the_oldest_first() {
        let (worker, mut events) = matrix_event_channel();
        let mut news = News::from_now(&mut events);
        for result in [Ok(()), Err("no".to_owned())] {
            worker.send(MatrixEvent::ReportResult(result)).unwrap();
        }
        worker.send(ignored(true)).unwrap();
        list(&mut news, true).await;
        assert_eq!(answer(&mut news).await, Ok(()));
        assert_eq!(answer(&mut news).await, Err("no".to_owned()));
        assert!(answer(&mut news).now_or_never().is_none());
        assert!(list(&mut news, true).now_or_never().is_none());
    }

    /// An error of the worker that came before the command is not passed over.
    #[test]
    #[should_panic(expected = "the store is gone")]
    fn an_error_from_before_the_command_fails_the_test_all_the_same() {
        let (worker, mut events) = matrix_event_channel();
        let gone = MatrixEvent::Error("the store is gone".to_owned());
        worker.send(gone).unwrap();
        let _ = News::from_now(&mut events);
    }
}
