//! What a logout loses: keys without a backup, messages not sent yet, drafts, saved messages, older
//! stores. The sentences for its question are made here, and what the account kept on this machine
//! is removed. The login screen with its own "Log out" is another subject.

use super::App;
use super::queued::so_many;
use crate::modal::LoginForm;
use crate::storage::Key;

/// What the logout's confirmation says it loses (`App::logout_losses`).
const LOGOUT_NO_BACKUP: &str = "Key backup is not on: encrypted messages read here may not \
     open again after logging out.";
const LOGOUT_EARLIER_STORE: &str = "Logging out also deletes the store kept here from an \
     earlier login of this account, with its keys.";
/// The logout's question says this too where the worker found it so.
pub(crate) const LOGOUT_CAUGHT: &str = "Messages sent while you are logged out are caught: \
     your recovery key fetches them.";

impl App {
    /// Whether messages may be caught after a logout: not where it is known that they are not.
    pub(crate) fn may_catch(&self) -> bool {
        use crate::matrix::Catching;
        !matches!(
            self.devices.catching,
            Some(Catching::Off | Catching::Unsupported)
        )
    }

    /// What the "Log out" of the login screen (of a session to log in to again) asks: what
    /// that always loses, and what else ([`App::losses_at_login`]).
    pub(crate) fn logout_offer(&self) -> String {
        let offer = LoginForm::LOGOUT_OFFER;
        match self.losses_at_login() {
            Some(losses) => format!("{offer} {losses}"),
            None => offer.to_owned(),
        }
    }

    /// The same in few words, for where these have no room.
    pub(crate) fn logout_offer_in_short(&self) -> String {
        let mut offer = LoginForm::LOGOUT_OFFER_SHORT.to_owned();
        let [unsent, saved] = self.unsent_and_saved_in_short();
        let lost = [unsent, saved, self.old_stores_lost()];
        for lost in lost.into_iter().flatten() {
            offer.push_str(", ");
            offer.push_str(&lost);
        }
        offer
    }

    /// What a logout at the login screen loses beside what it always says there: what
    /// still waits to be sent, drafts, the saved messages, and the stores of earlier logins.
    pub(crate) fn losses_at_login(&self) -> Option<String> {
        let unsent = self.unsent_words();
        let unsent = unsent.map(|(some, them)| format!("{some}: logging out drops {them}."));
        let lost = [unsent, self.saved_lost(), self.earlier_stores_lost()];
        let lost: Vec<String> = lost.into_iter().flatten().collect();
        (!lost.is_empty()).then(|| lost.join(" "))
    }

    /// The saved messages go with a logout: they are on this device only.
    fn saved_lost(&self) -> Option<String> {
        let saved = so_many(self.bookmarks.go_with_a_logout(), "saved message")?;
        Some(format!("Logging out also deletes {saved}."))
    }

    /// What is not sent and what is saved, in few words. (Beside each other they need fewer: on a
    /// phone with its keyboard open there are two rows for all that is lost.)
    fn unsent_and_saved_in_short(&self) -> [Option<String>; 2] {
        let saved = self.bookmarks.go_with_a_logout();
        let unsent = self.unsent_in_short(saved == 0);
        let saved = match unsent {
            Some(_) => (saved > 0).then(|| format!("{saved} saved")),
            None => so_many(saved, "saved message"),
        };
        [unsent, saved]
    }

    /// The stores that go with a logout, in few words, and beside saved messages in fewer, too.
    fn old_stores_lost(&self) -> Option<String> {
        let what = match self.bookmarks.go_with_a_logout() {
            0 => "old store",
            _ => "store",
        };
        so_many(self.earlier_stores, what)
    }

    /// What a logout also deletes: the stores set aside at earlier logins of the
    /// account ([`MatrixEvent::EarlierStores`](crate::matrix::MatrixEvent::EarlierStores)), if any.
    pub(crate) fn earlier_stores_lost(&self) -> Option<String> {
        match self.earlier_stores {
            0 => None,
            1 => Some(LOGOUT_EARLIER_STORE.to_owned()),
            count => Some(format!(
                "Logging out also deletes the {count} stores kept here from earlier logins \
                 of this account, with their keys."
            )),
        }
    }

    /// What a logout loses that the user may not know of, for its confirmation:
    /// messages not sent yet (or a change to one, or a file on its way), drafts, where key
    /// backup is known not to be on, the keys of what can be read here, the saved messages, and
    /// the stores set aside at earlier logins of the account. None when it loses only what the
    /// setting's hint says.
    pub(crate) fn logout_losses(&self) -> Option<String> {
        let lost = match (self.unsent_words(), self.loses_keys()) {
            (None, false) => None,
            (Some((some, them)), false) => Some(format!("{some}: logging out drops {them}.")),
            (None, true) => Some(LOGOUT_NO_BACKUP.to_owned()),
            (Some((some, them)), true) => Some(format!(
                "{some}, and key backup is not on: logging out drops {them}, and encrypted \
                 messages read here may not open again."
            )),
        };
        let lost = [lost, self.saved_lost(), self.earlier_stores_lost()];
        let lost: Vec<String> = lost.into_iter().flatten().collect();
        (!lost.is_empty()).then(|| lost.join(" "))
    }

    /// The same losses as [`App::logout_losses`] names, in few words, for where its
    /// sentences have no room.
    pub(crate) fn logout_losses_in_short(&self) -> Option<String> {
        let [unsent, saved] = self.unsent_and_saved_in_short();
        let lost = [
            unsent,
            saved,
            self.loses_keys().then(|| "keys (no backup)".to_owned()),
            self.old_stores_lost(),
        ];
        let lost: Vec<String> = lost.into_iter().flatten().collect();
        (!lost.is_empty()).then(|| format!("Lost: {}", lost.join(", ")))
    }

    /// Whether a logout loses the keys, since key backup is known not to be on.
    fn loses_keys(&self) -> bool {
        self.verify.security.is_some_and(|security| {
            !matches!(
                security.backup,
                crate::matrix::BackupStatus::Enabled | crate::matrix::BackupStatus::Downloading
            )
        })
    }

    /// The user logs out: what the account kept in the storage goes, with everything
    /// set aside or half written for it. The saved messages name its rooms and
    /// messages; the kept notes are message text in plain form. Done the moment the
    /// user confirms (the app may be closed before the worker has removed the
    /// session) and again once the worker says it has (`MatrixEvent::LoggedOut`), for
    /// anything written in between. Best effort; a failure is logged by its kind.
    /// (A session that merely ended keeps the saved messages: see `NeedLogin`.)
    pub(super) fn forget_what_the_account_kept(&mut self) {
        if self.bookmarks.stored
            && let Err(err) = self
                .storage
                .remove(&Key::Saved, crate::storage::Removal::All)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove the saved messages");
        }
        self.bookmarks.at_login = 0;
        if self.bookmarks.stored
            && let Err(err) = self
                .storage
                .remove(&Key::RecentEmoji, crate::storage::Removal::All)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove recent emoji");
        }
        self.recent_emoji = Default::default();
        self.offline_drafts.clear();
        self.reopen_room = None;
        self.explicit_logout = true;
        #[cfg(not(target_family = "wasm"))]
        {
            self.pending_drafts_load_user = None;
            self.pending_drafts_remove_requested = true;
        }
        self.remove_all_notes();
        self.pending_pastes.clear();
        // This device's subscription goes with the account (the worker removes its
        // pusher before it logs out).
        self.forget_push();
    }
}

#[cfg(test)]
mod tests;
