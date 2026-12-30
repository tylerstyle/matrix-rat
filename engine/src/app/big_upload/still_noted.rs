//! Files that the store of a session still names as waiting ([`WaitingFile`]) as the session ends,
//! though the app has them itself, in a message box or as handed to the worker. The next login tells
//! of all that is named there, so whoever counts what the app had (`app::ended`) leaves these out.
//!
//! [`WaitingFile`]: crate::matrix::WaitingFile

use super::{BigUploads, NotLost};
use crate::app::attach::Scope;
use crate::matrix::noted_name;
use crate::upload::Chosen;

impl BigUploads {
    /// Whether the files of `send` are, which had waited and went to the worker. A session that ends
    /// answers every send it has taken up, and forgets their notes. So one without an answer came
    /// too late for it, as when a big upload is refused because the session is over, and those
    /// behind it go on.
    pub(in crate::app) fn still_names(&self, send: u64) -> bool {
        self.dispatched.contains_key(&send)
    }

    /// `waiting` without those that are: they had waited as the worker crashed, and are in the
    /// message box again ([`BigUploads::not_lost`]). No session has begun since that would have
    /// looked at the notes.
    pub(in crate::app) fn without_named<'a>(
        &self,
        waiting: impl Iterator<Item = (&'a Scope, &'a Chosen)>,
    ) -> impl Iterator<Item = &'a Chosen> {
        let mut named: Vec<&NotLost> = self.not_lost.iter().collect();
        waiting.filter_map(move |(scope, file)| {
            let is_it = |noted: &&NotLost| {
                noted.size == file.size
                    && noted.room_id == scope.0
                    && noted.name == noted_name(&file.name)
            };
            match named.iter().position(is_it) {
                // (Each note is of one file.)
                Some(at) => {
                    named.swap_remove(at);
                    None
                }
                None => Some(file),
            }
        })
    }
}
