//! Calls in a room: whether one runs or rings, opening it in the browser, and turning a ringing one
//! down. The app takes no part in a call itself. The banner over the messages is drawn in
//! `ui/timeline.rs`; the worker's side is `matrix/calls.rs`.

use super::App;
use crate::matrix::MatrixCmd;

/// What the user is told where a click on a button of a call was not taken: by then that is for
/// another call.
pub(super) const CALL_CHANGED: &str = "The call just changed: please try again";

impl App {
    pub(crate) fn can_open_call(&self) -> bool {
        self.call_to_open().is_some()
    }

    /// The room whose call would be opened: the one that rings, or else the one of the open chat.
    pub(super) fn call_to_open(&self) -> Option<&str> {
        let here = || {
            self.room()
                .filter(|room| !room.is_pending() && room.call_participants > 0)
        };
        let ringing = self.ringing_call.as_ref().map(|ring| ring.room_id.as_str());
        ringing.or_else(|| here().map(|room| room.id.as_str()))
    }

    pub(super) fn open_call(&mut self) {
        let room_id = self.call_to_open().map(str::to_owned);
        self.ringing_call = None;
        match room_id {
            Some(room_id) => {
                if !self.is_demo() {
                    if !self.worker_live() {
                        self.show_toast("Not connected; cannot open call right now");
                        return;
                    }
                    self.send_matrix(MatrixCmd::OpenCallLink { room_id });
                }
            }
            None => self.show_toast("No call in progress"),
        }
    }

    pub(super) fn decline_call(&mut self) {
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; cannot decline call right now");
            return;
        }
        let Some(ring) = self.ringing_call.take() else {
            return;
        };
        if !self.is_demo() {
            self.send_matrix(MatrixCmd::DeclineCall {
                room_id: ring.room_id,
                event_id: ring.event_id,
            });
        }
    }
}

#[cfg(test)]
mod tests;
