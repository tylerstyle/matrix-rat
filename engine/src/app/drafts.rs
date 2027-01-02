//! Drafts that survive a restart. Unsent text already stays with its room or thread
//! while the app runs; here it is also handed to the worker, which keeps it in the
//! session's store: after a pause in typing, every few seconds without one, when a
//! conversation is left, and at quit.
//! The worker reports what is stored when a conversation is opened for the first time.
//! That may take a moment, and the user need not wait for it: a stored draft they have not
//! seen is never written over ([`Drafts::told`]), but put above what they wrote meanwhile
//! ([`App::on_stored_draft`]), and Enter does not send it along
//! ([`App::hold_unseen_draft`]).
//!
//! Only the text of a new message is kept. An edit is not a draft (the draft put aside
//! for it is), and a reply is stored as plain text: what it answered is not restored.
//!
//! In here is what the app knows of all drafts ([`Drafts`]) and which one is the open
//! conversation's. Where a draft can be, and what happens to it there:
//!
//! | File | Holds |
//! |---|---|
//! | `saving.rs` | noticing that it changed, and having it stored |
//! | `due.rs` | when it is stored by itself while it is being written |
//! | `stored.rs` | a stored one comes while the user may be writing already |
//! | `unseen.rs` | it came by itself and must not go out before the user saw it |
//! | `aside.rs` | it waits behind a command or a message that is being changed |
//! | `sends.rs` | it was sent, and is kept until that is certain |
//! | `new_chat.rs` | it was begun before there was a chat |
//! | `offline.rs` | no worker is there to store it, so the app keeps it |
//! | `last.rs` | the server has ended the session: what goes into its store at last |
//! | `known.rs` | what a logout would lose |
//!
//! The terminal app writes what is still not stored as it closes into `pending-drafts.json`:
//! `closing.rs` decides what, `file.rs` writes and reads it (with `limits.rs` and `accounts.rs`),
//! and `from_file.rs` puts it back at the next start, as the app hears who is logged in, and not
//! later: `at_login.rs`, or `slow_file.rs` if its folder does not answer. A page of the browser
//! leaves the same in the browser's storage, by the same functions: `reload.rs`. The worker's side
//! of all this is in `matrix/drafts.rs`; how the files work together is tested in `late.rs` and
//! `orders.rs`.

#[cfg(not(target_family = "wasm"))]
mod accounts;
mod aside;
mod at_login;
mod closing;
mod due;
mod file;
mod from_file;
mod known;
mod last;
#[cfg(not(target_family = "wasm"))]
mod limits;
mod new_chat;
mod offline;
mod reload;
mod saving;
mod sends;
mod slow_file;
mod stored;
mod unseen;

#[cfg(test)]
pub(super) mod late;
#[cfg(test)]
mod orders;

use std::collections::{HashMap, HashSet, VecDeque};

use aside::AsideDraft;
use due::Changed;
use sends::Handed;
use unseen::Unseen;

use super::attach::Scope;
use super::{App, ComposeMode};
#[cfg(test)]
use crate::matrix::holds;
use crate::model::ItemRef;
#[cfg(test)]
use crate::model::RoomKind;
use crate::time::Instant;

#[cfg(not(target_family = "wasm"))]
pub use accounts::bring_back as bring_back_pending_drafts;
pub(super) use aside::starts_with_slash;
pub(super) use due::IDLE;
#[cfg(test)]
pub use file::PendingDraft;
#[cfg(not(target_family = "wasm"))]
pub use file::{
    PendingDraftsFile, PendingDraftsLoad, empty_pending_drafts_in_place,
    load_pending_drafts_for_user, write_pending_drafts,
};
#[cfg(not(target_family = "wasm"))]
pub use limits::keep_left_out_drafts;
pub use offline::OfflineDrafts;
pub(super) use sends::Hand;
pub(super) use unseen::Hold;

#[derive(Default)]
pub struct Drafts {
    /// What the store holds per conversation, as far as known: what the worker
    /// reported, or what it was last told to save.
    stored: HashMap<Scope, String>,
    /// The open conversation and its draft as last looked at, to notice changes.
    seen: Option<(Scope, String)>,
    /// The draft changed since that conversation was opened.
    touched: bool,
    /// Since when the draft has changes that have not been dealt with yet, if it has any.
    changed: Option<Changed>,
    /// The conversations whose stored draft came here, or gave way to a newer one that
    /// was written with it in view. For all others the store may hold one nobody has seen
    /// yet, and what is written there goes below it (`MatrixCmd::SaveDraft`). Stays over
    /// a restart of the worker, which tells every draft again: what is here is newer.
    told: HashSet<Scope>,
    /// When the composer's text was last changed in the shell's own field.
    edited: Option<Instant>,
    /// Stored drafts the worker told while the user was typing there, in this order: they
    /// come at the next pause ([`App::hear_late_drafts`]), as if they were told then.
    late: Vec<(Scope, String)>,
    /// The stored draft that came into the open conversation last, until the user has
    /// had a look at it.
    unseen: Option<Unseen>,
    /// The same of conversations that were left while it waited for a command there: opened
    /// again, they do not show it either.
    unseen_elsewhere: HashMap<Scope, Unseen>,
    /// Saved drafts (with their mention marks) kept aside while a `/command` is still in
    /// the composer, so running, cancelling, or turning the command into plain text puts
    /// the draft back untouched.
    aside: HashMap<Scope, AsideDraft>,
    /// Sends whose text was the draft of their conversation, handed to the worker and
    /// not answered yet. Until the send queue holds such a message its text is still
    /// that draft: the store keeps it (a crash or a kill meanwhile loses nothing), and
    /// it comes back to its conversation if the message never gets there.
    handed: HashMap<Hand, Handed>,
    /// Messages numbered so far; kept by `clear`, so that an answer from before a logout
    /// is never taken for that of a new message.
    sends: u64,
    /// Texts handed so far (`Handed::order`).
    hands: u64,
    /// Conversations whose draft the store refused, and when: written again after a
    /// pause, whatever the UI thinks is stored.
    unsaved: HashMap<Scope, Instant>,
    /// How often in a row the store refused a conversation's draft since it last
    /// changed: the pause before the next try grows with it (`RETRY_PAUSES`).
    refusals: HashMap<Scope, usize>,
    /// When the user was last told that a draft could not be stored.
    told_unsaved: Option<Instant>,
    /// Messages not sent that were discarded lately (their text put back), until the
    /// timeline shows them gone: another Del on one puts nothing back again.
    discarded: VecDeque<ItemRef>,
    /// Scopes for which this session sent `MatrixCmd::SaveDraft` and when (as opposed to
    /// drafts merely reported from the store). Moved into offline storage on crash or
    /// session restart backoff so a dropped `SaveDraft` is re-sent once logged in again.
    sent_by_us: HashMap<Scope, Instant>,
}

/// Hand-written: drafts are what was typed, kept under the ids of rooms and threads.
impl std::fmt::Debug for Drafts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drafts")
            .field("stored", &self.stored.len())
            .field("seen", &self.seen.is_some())
            .field("touched", &self.touched)
            .field("changed", &self.changed.is_some())
            .field("told", &self.told.len())
            .field("edited", &self.edited.is_some())
            .field("late", &self.late.len())
            .field("unseen", &self.unseen.is_some())
            .field("unseen_elsewhere", &self.unseen_elsewhere.len())
            .field("aside", &self.aside.len())
            .field("handed", &self.handed)
            .field("sends", &self.sends)
            .field("hands", &self.hands)
            .field("unsaved", &self.unsaved.len())
            .field("refusals", &self.refusals.len())
            .field("told_unsaved", &self.told_unsaved.is_some())
            .field("discarded", &self.discarded.len())
            .field("sent_by_us", &self.sent_by_us.len())
            .finish()
    }
}

impl Drafts {
    /// Forgets everything (a logout), keeping the count of messages.
    pub(super) fn clear(&mut self) {
        let sends = self.sends;
        *self = Self::default();
        self.sends = sends;
    }
}

/// `upper`, which was written first, above `lower`.
pub(super) fn above(upper: &str, lower: &str) -> String {
    if upper.trim().is_empty() {
        lower.to_owned()
    } else if lower.trim().is_empty() {
        upper.to_owned()
    } else {
        format!("{upper}\n\n{lower}")
    }
}

impl App {
    /// The conversation whose draft is kept: the open room or thread, with an account
    /// (the demo stores nothing). Works even while the live worker is restarting/stopped
    /// so edits made during an outage are tracked for reconnect or quit persistence.
    fn draft_scope(&self) -> Option<Scope> {
        if self.is_demo() || self.logged_out {
            return None;
        }
        if self.room()?.is_pending() {
            return None;
        }
        self.attach_scope()
    }

    /// The unsent new message of the open conversation, as it is to be stored.
    pub(super) fn draft_text(&self, scope: &Scope) -> String {
        // An edit is not a draft; what was put aside for it is.
        let text = match self.compose_mode {
            ComposeMode::Edit(_) => self.edit_stash.as_deref().unwrap_or_default(),
            ComposeMode::Normal | ComposeMode::Reply(_) => self.composer.text(),
        };
        self.with_waiting(scope, text)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Drafts {
    stored,
    seen,
    touched,
    changed,
    told,
    edited,
    late,
    unseen,
    unseen_elsewhere,
    aside,
    handed,
    sends,
    hands,
    unsaved,
    refusals,
    told_unsaved,
    discarded,
    sent_by_us,
});

#[cfg(test)]
mod tests;
