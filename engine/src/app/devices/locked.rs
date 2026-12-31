//! A message that could not be decrypted: "Try decrypting again", and what the user is told of the
//! outcome.

use crate::app::{App, NOT_CONNECTED_NOTICE};
use crate::matrix::{MatrixCmd, Retried};
use crate::model::{ItemRef, MsgKind};

impl App {
    /// "Try again" on the selected message: looks for its key once more.
    pub(in crate::app) fn retry_decryption(&mut self) {
        let Some(message) = self
            .timeline
            .selected
            .and_then(|index| self.messages().get(index))
        else {
            return;
        };
        if message.kind != MsgKind::Undecryptable {
            return self.show_toast("This message is not waiting for a key");
        }
        let (Some(ItemRef::Event(event_id)), Some(why)) = (&message.item, message.utd) else {
            return self.show_toast("There is nothing to try again here");
        };
        let event_id = event_id.clone();
        let Some(room_id) = self.room_id() else {
            return;
        };
        if self.is_demo() || self.logged_out {
            return self.show_toast("Not connected to an account");
        }
        if !self.worker_live() {
            return self.show_toast(NOT_CONNECTED_NOTICE);
        }
        // Answers name their message; a few may be under way at once.
        if self.devices.retried.len() >= crate::devices::DevicesState::RETRIES {
            self.devices.retried.clear();
        }
        self.devices.retried.insert(event_id.clone(), why);
        self.send_matrix(MatrixCmd::RetryDecryption { room_id, event_id });
        self.show_toast("Looking for the key again…");
    }

    pub(in crate::app) fn on_decryption_retried(
        &mut self,
        event_id: &str,
        result: Result<Retried, String>,
    ) {
        if self.user_id.is_none() || self.logged_out {
            return;
        }
        let why = self.devices.retried.remove(event_id);
        match (result, why) {
            (Ok(Retried::Decrypted), _) => self.show_toast("Decrypted"),
            (Ok(Retried::Gone), _) => self.show_toast(
                "That message is no longer shown here: it was decrypted into an edit or a \
                 reaction, or it scrolled out of what is loaded.",
            ),
            (Ok(Retried::StillLocked), Some(why)) => {
                let why = match &self.verify.security {
                    Some(security) => why.here(security),
                    None => why,
                };
                self.show_toast(why.advice());
            }
            (Ok(Retried::StillLocked), None) => self.show_toast("Still no key for that message"),
            (Err(err), _) => self.show_toast(format!("Could not try again: {err}")),
        }
    }
}

#[cfg(test)]
mod tests;
