//! How many files of the app go with a session that the server ends (`app::ended`).

use super::{AttachState, Chosen};

/// So many files, and the voice messages recorded here beside them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct Files {
    pub(in crate::app) files: usize,
    pub(in crate::app) voice: usize,
}

impl AttachState {
    /// All that wait in a message box, and those with the worker that has not said what became of
    /// them: one of these may have gone, but nobody will know. (Those that are being read are
    /// files, too.)
    pub(in crate::app) fn all_unsent(&self) -> Files {
        let waiting = self.pending.values().flatten();
        let handed = self.handed.values();
        let handed = handed.flat_map(|send| send.files.iter().skip(send.from).flatten());
        let mut all = self.count(waiting.chain(handed));
        all.files += self.reading_files + usize::from(self.reading.is_some());
        all
    }

    /// Those of `send` from the one at `from` on, as the worker is about to say what became of it.
    pub(in crate::app) fn unsent_of(&self, send: u64, from: usize) -> Files {
        let handed = self.handed.get(&send).into_iter();
        self.count(handed.flat_map(|send| send.files.iter().skip(from).flatten()))
    }

    fn count<'a>(&self, files: impl Iterator<Item = &'a Chosen>) -> Files {
        let mut all = Files::default();
        for file in files {
            match self.voice(file) {
                Some(_) => all.voice += 1,
                None => all.files += 1,
            }
        }
        all
    }
}
