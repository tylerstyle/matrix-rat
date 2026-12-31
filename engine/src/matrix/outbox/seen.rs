//! What the session loop sees of the sync, told to the owner of the send queues.

use super::{Input, Outbox};
use crate::matrix::sync_start_stop::SyncStarted;

/// (That a sync begins is told by whoever starts it: [`SyncStarted::begins`].)
pub(in crate::matrix) struct SyncSeen {
    outbox: Outbox,
    started: SyncStarted,
    /// An answer came while the state did not say that the sync runs. How many had begun by then.
    early: Option<u64>,
}

impl SyncSeen {
    pub(in crate::matrix) fn new(outbox: Outbox, started: SyncStarted) -> Self {
        Self {
            outbox,
            started,
            early: None,
        }
    }

    /// An answer has come. `runs`: whether the state says that the sync runs.
    ///
    /// The SDK does not say of which sync it is. One that the loop comes to only when the next sync has
    /// begun counts for that, and ends the outage too soon. The room list is out of date then, and goes
    /// on holding the rooms until the next sync has brought it up to date, or its time is over.
    pub(in crate::matrix) fn has_answered(&mut self, runs: bool) {
        if runs {
            self.outbox.tell(Input::Answered);
        } else {
            self.early = Some(self.started.times());
        }
    }

    /// The state says that the sync runs. Its first answer may have come a moment before that: then
    /// the owner hears of it now, and does not wait for the next one, which may be half a minute away.
    /// But not of one that came before this sync began.
    pub(in crate::matrix) fn runs(&mut self) {
        if self.early.take() == Some(self.started.times()) {
            self.outbox.tell(Input::Answered);
        }
    }

    /// The state says that the sync has failed or stopped. The loop sees that also of a stop of its
    /// own, when the next sync may have begun, and even answered, already. So an early answer is kept.
    /// Nor does this say that a sync is to come (`Restarts`), or the answers of that one would not
    /// count: whoever starts it does, before the start.
    pub(in crate::matrix) fn has_ended(&self) {
        self.outbox.tell(Input::NetworkGone);
    }
}
