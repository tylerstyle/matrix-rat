//! What waits in the message boxes and goes with the app, because the files are ours: voice messages
//! recorded here, and pictures from the clipboard (`app::quitting`).

use super::{AttachState, Chosen};
use crate::clipboard::TempPicture;

impl AttachState {
    /// Every file that waits in a message box, and those with the worker, which has not said yet
    /// what became of them. (What waits behind a big upload is in neither, but that is only in the
    /// browser, which has no Quit.)
    fn unsent(&self) -> impl Iterator<Item = &Chosen> {
        let handed = self.handed.values();
        let handed = handed.flat_map(|send| send.files.iter().skip(send.from).flatten());
        self.pending.values().flatten().chain(handed)
    }

    pub(in crate::app) fn voices_unsent(&self) -> usize {
        self.unsent()
            .filter(|file| self.voice(file).is_some())
            .count()
    }

    pub(in crate::app) fn pasted_unsent(&self) -> usize {
        let waits = |picture: &&TempPicture| {
            self.unsent()
                .any(|file| file.path() == Some(picture.path()))
        };
        self.pasted.iter().filter(waits).count()
    }
}
