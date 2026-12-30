//! Whether an upload can still be cancelled: until its message is handed to the send queue, and not
//! from then on. The upload and a cancel can meet at that moment; one of them is first.

use super::BigUploadState;

/// Where an upload is, for a cancel: until its message is handed to the send queue it
/// can be stopped, and nothing is sent; from then on it goes. The task and a cancel each
/// take the step under the lock, so that one of them is first: never held across a wait.
#[derive(Default)]
pub(super) struct Control(pub(super) std::sync::Mutex<Step>);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Reading, encrypting, uploading: a cancel stops it, and nothing is sent.
    #[default]
    Uploading,
    /// Its message is being handed to the send queue: it is not stopped there (it may
    /// be in the queue already), and `cancel` says a cancel came meanwhile.
    Queueing { cancel: bool },
    /// Its message is in the send queue: it goes out.
    Queued,
    /// Nothing more is to be said of it: it failed, was cancelled, or a cancel was
    /// answered.
    Ended,
}

impl Control {
    pub(super) fn step(&self) -> Step {
        self.0.lock().map_or(Step::Ended, |step| *step)
    }

    /// The task is about to hand the message to the send queue: whether it may (no
    /// cancel came first).
    pub(super) fn begin_queueing(&self) -> bool {
        let Ok(mut step) = self.0.lock() else {
            return false;
        };
        if *step != Step::Uploading {
            return false;
        }
        *step = Step::Queueing { cancel: false };
        true
    }

    /// A cancel came: whether the message went to the queue, if that is known now (the
    /// task is to be stopped when it did not); `None` while it is being handed over,
    /// when the task answers once that is done.
    pub(super) fn cancel(&self) -> Option<bool> {
        let Ok(mut step) = self.0.lock() else {
            return Some(false);
        };
        match *step {
            Step::Uploading | Step::Ended => {
                *step = Step::Ended;
                Some(false)
            }
            Step::Queueing { .. } => {
                *step = Step::Queueing { cancel: true };
                None
            }
            Step::Queued => {
                *step = Step::Ended;
                Some(true)
            }
        }
    }

    /// The lane ended without a word on what became of the message: whether it was being handed
    /// over then. (The app has been told that it may be in the queue.)
    pub(super) fn unsure(&self) -> bool {
        let Ok(mut step) = self.0.lock() else {
            return false;
        };
        let unsure = matches!(*step, Step::Queueing { .. });
        if unsure {
            *step = Step::Ended;
        }
        unsure
    }

    /// The upload's end, with `outcome`: what to tell the app, if anything is left to tell
    /// (nothing after a cancel that stopped it).
    pub(super) fn end(&self, outcome: Result<(), String>) -> Option<BigUploadState> {
        let Ok(mut step) = self.0.lock() else {
            return None;
        };
        let state = match (*step, outcome) {
            (Step::Ended | Step::Queued, _) => return None,
            (Step::Queueing { cancel: true }, outcome) => BigUploadState::Cancelled {
                sent: outcome.is_ok(),
            },
            (Step::Uploading | Step::Queueing { cancel: false }, Ok(())) => {
                *step = Step::Queued;
                return Some(BigUploadState::Sent);
            }
            (Step::Uploading | Step::Queueing { cancel: false }, Err(reason)) => {
                BigUploadState::Failed(reason)
            }
        };
        *step = Step::Ended;
        Some(state)
    }
}

#[cfg(test)]
mod tests;
