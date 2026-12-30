//! What waits in the message boxes or is with the worker, and goes: with the app, because the files
//! are ours, voice messages recorded here and pictures from the clipboard (`app::quitting`); or with
//! a session that the server ends, whatever it is (`app::ended`).

use super::{AttachState, Chosen};
use crate::app::big_upload::BigUploads;
use crate::clipboard::TempPicture;

/// So many files, and the voice messages recorded here beside them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct Files {
    pub(in crate::app) files: usize,
    pub(in crate::app) voice: usize,
}

impl Files {
    pub(in crate::app) fn add(&mut self, other: Self) {
        self.files += other.files;
        self.voice += other.voice;
    }
}

impl AttachState {
    /// Every file that waits in a message box, and those with the worker, which has not said yet
    /// what became of them. (What waits behind a big upload is in neither: that is only in the
    /// browser, which has no Quit, and whose store has it noted.)
    fn unsent(&self) -> impl Iterator<Item = &Chosen> {
        let waiting = self.pending.values().flatten();
        waiting.chain(self.on_their_way().map(|(_, file)| file))
    }

    pub(in crate::app) fn voices_unsent(&self) -> usize {
        self.count(self.unsent()).voice
    }

    pub(in crate::app) fn pasted_unsent(&self) -> usize {
        let waits = |picture: &&TempPicture| {
            self.unsent()
                .any(|file| file.path() == Some(picture.path()))
        };
        self.pasted.iter().filter(waits).count()
    }

    /// All of these as their session ends, and those that are being read. One that is with the worker
    /// may have gone, but nobody will know. Not those that the store of the session still names, for
    /// from there they are told, too (`big_upload::still_noted`).
    pub(in crate::app) fn end_with_the_session(&self, uploads: &BigUploads) -> Files {
        let boxes = self.pending.iter();
        let waiting = boxes.flat_map(|(scope, files)| files.iter().map(move |file| (scope, file)));
        let handed = self.handed.iter();
        let handed = handed.filter(|(send, _)| !uploads.still_names(**send));
        let handed = handed.flat_map(|(_, send)| send.on_their_way());
        let mut all = self.count(uploads.without_named(waiting).chain(handed));
        all.files += self.reading_files;
        all
    }

    /// Those of `send` from the one at `from` on, as the worker is about to say what became of it.
    pub(in crate::app) fn unsent_of(&self, send: u64, from: usize) -> Files {
        let handed = self.handed.get(&send).into_iter();
        self.count(handed.flat_map(|send| send.files.iter().skip(from).flatten()))
    }

    pub(in crate::app) fn count<'a>(&self, files: impl IntoIterator<Item = &'a Chosen>) -> Files {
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
