//! Inviting somebody, and whether they may read what was written before: what is known of the
//! room's past and of the person (`PersonCheck`), when the switch for past messages goes off by
//! itself, and what the user is told.
//!
//! The window is `NewPopup` in `new_room.rs`; asking the worker is in `app/rooms/invite.rs`.

use super::address::parse_user;
use super::new_room::{NewPopup, Stage};
use crate::matrix::Doubt;
use crate::not_yet::UNREACHED;
use crate::time::Instant;
use crate::verify::GUARD;

/// Said when an invitation is sent off before it is known what it would share.
pub const PAST_NOT_YET: &str =
    "Still checking what they can read of the past. Try again in a moment.";

/// What someone invited can read of what was written before; `share`: whether they are to
/// be sent the keys, where that is the user's to say.
fn past_note(past: crate::matrix::PastMessages, share: bool) -> &'static str {
    use crate::matrix::PastMessages;
    match past {
        PastMessages::Shareable if share => "They can read what was written before they came.",
        PastMessages::Shareable => "They can read only what is written from now on.",
        PastMessages::Open => {
            "They can read what was written before they came: this room is not encrypted."
        }
        PastMessages::FromInvite => {
            "This room shows them only what is written after the invitation."
        }
        PastMessages::FromJoin => "This room shows them only what is written after they join.",
        PastMessages::NoCrossSigning => {
            "They can read only what is written from now on: sharing past messages takes \
             cross-signing keys, which your account does not have yet."
        }
        PastMessages::Unverified => {
            "They can read only what is written from now on: to share past messages, verify \
             this device first."
        }
        PastMessages::Unknown => {
            "What they can read of the past could not be found out. No keys to past messages \
             are sent."
        }
    }
}

/// What the user is told of an invitation that went out: `accepted` a request to join, or
/// sent of their own accord.
pub fn invited_text(accepted: bool, past: crate::matrix::PastShared) -> &'static str {
    use crate::matrix::PastShared;
    match (accepted, past) {
        (false, PastShared::Given) => "Invited · past messages shared",
        (false, PastShared::NoVerifiedDevice) => {
            "Invited · no past messages: they have no verified device"
        }
        (false, PastShared::Unsure) => "Invited · past shared if they have a verified device",
        (false, PastShared::Changed) => {
            "Invitation sent · past messages shared, but their identity changed meanwhile: ask them whether they reset it"
        }
        (false, PastShared::No) => "Invitation sent",
        (true, PastShared::Given) => "Accepted · past messages shared",
        (true, PastShared::NoVerifiedDevice) => {
            "Accepted · no past messages: they have no verified device"
        }
        (true, PastShared::Unsure) => "Accepted · past shared if they have a verified device",
        (true, PastShared::Changed) => {
            "Join request accepted · past messages shared, but their identity changed meanwhile: ask them whether they reset it"
        }
        (true, PastShared::No) => "Join request accepted",
    }
}

/// What the user is told when an invitation or accepted join request went out without
/// past messages: `not_shared` when the room stopped allowing sharing while the popup was
/// open, otherwise because the switch had gone off by itself and stayed off.
pub fn invited_without_text(accepted: bool, not_shared: bool) -> &'static str {
    match (accepted, not_shared) {
        (false, true) => "Invited · past messages not shared",
        (false, false) => "Invited · no past messages",
        (true, true) => "Accepted · past messages not shared",
        (true, false) => "Accepted · no past messages",
    }
}

/// Said above the requests to join a room whose past newcomers can read.
pub const ACCEPTED_READ_PAST: &str = "Whoever you accept can read what was written before.";

/// What is known of the person in the field of an invitation, before they are sent the keys
/// to past messages.
#[derive(Clone)]
pub struct PersonCheck {
    /// Whom this is about.
    user_id: String,
    /// Number of the question, until it is answered.
    request: Option<u64>,
    /// What there is to say about them; it turned the switch off.
    doubt: Option<Doubt>,
    /// What the switch said before that, which holds for everybody else.
    share_usual: bool,
    /// When this was said: the switch and the button take nothing for a moment
    /// ([`crate::verify::GUARD`]), so that a key meant for the switch as it was does not
    /// turn it on again.
    since: Instant,
    /// What there is to say was on screen when the popup was drawn last.
    on_screen: bool,
}

impl NewPopup {
    /// Whether the user has a say in sharing past messages with the person invited.
    pub fn share_offered(&self) -> bool {
        self.past_shareable() && !matches!(self.doubt(), Some(Doubt::NoLongerVerified))
    }

    /// Inviting the person in the field accepts their request to join. (The field can be
    /// changed: then it is an invitation as any other.)
    pub fn accepts(&self) -> bool {
        let asked = self.join_request.as_ref();
        self.stage == Stage::Invite
            && asked.is_some_and(|user_id| parse_user(self.user.as_str()).as_ref() == Ok(user_id))
    }

    /// The person goes without past messages because the switch went off by itself, or is not
    /// there: not because the user turned it off.
    pub fn holds_past_back(&self) -> bool {
        self.doubt().is_some() && !(self.share_offered() && self.share_past)
    }

    /// Whether the room's past could go along with this invitation.
    fn past_shareable(&self) -> bool {
        self.stage == Stage::Invite && self.past == Some(crate::matrix::PastMessages::Shareable)
    }

    /// What there is to say about the person in the field before the past is shared with them.
    pub fn doubt(&self) -> Option<&Doubt> {
        self.check.as_ref()?.doubt.as_ref()
    }

    /// What there is to say about the person is what the popup says now.
    pub fn says_doubt(&self) -> bool {
        self.busy.is_none()
            && self.doubt().is_some_and(|doubt| {
                let said = self.error.as_deref();
                said.is_some_and(|said| said.contains(doubt.headline()))
            })
    }

    /// Something was said about the person only a moment ago.
    pub fn just_doubted(&self) -> bool {
        self.check
            .as_ref()
            .is_some_and(|check| check.doubt.is_some() && check.since.elapsed() < GUARD)
    }

    /// Nothing there is to say about the person is missing on the screen.
    pub(super) fn doubt_on_screen(&self) -> bool {
        self.check
            .as_ref()
            .is_none_or(|check| check.doubt.is_none() || check.on_screen)
    }

    /// The popup was drawn with these `lines` of its message in view.
    pub fn message_drawn(&mut self, lines: &[String]) {
        if let Some(check) = &mut self.check
            && let Some(doubt) = &check.doubt
        {
            check.on_screen = lines.join(" ").contains(doubt.headline());
        }
    }

    /// The guard time is over.
    #[cfg(test)]
    pub fn settle(&mut self) {
        if let Some(check) = &mut self.check
            && let Some(before) = check.since.checked_sub(GUARD)
        {
            check.since = before;
        }
    }

    /// The person in the field, if the past could go to them and nobody asked yet how they
    /// stand.
    pub fn person_to_check(&self) -> Option<String> {
        if !self.past_shareable() || self.busy.is_some() {
            return None;
        }
        let user_id = parse_user(self.user.as_str()).ok()?;
        (!self.is_checked(&user_id)).then_some(user_id)
    }

    fn is_checked(&self, user_id: &str) -> bool {
        self.check
            .as_ref()
            .is_some_and(|check| check.user_id == user_id)
    }

    /// The worker was asked about `user_id`, with this number.
    pub fn check_asked(&mut self, user_id: String, request: u64) {
        self.forget_person();
        self.check = Some(PersonCheck {
            user_id,
            request: Some(request),
            doubt: None,
            share_usual: self.share_past,
            since: Instant::now(),
            on_screen: false,
        });
    }

    /// The answer about the person does not come, because the connection stopped: they can be
    /// asked about again.
    pub fn stop_checking(&mut self) {
        self.check.take_if(|check| check.request.is_some());
    }

    /// The worker's answer to the question `request`. One about somebody who is no longer in
    /// the field is dropped, and so is one that comes when the invitation is on its way: the
    /// worker has looked again for that.
    pub fn answer_check(&mut self, request: u64, doubt: Option<Doubt>) {
        if self.busy.is_some() {
            return;
        }
        let Some(check) = &mut self.check else {
            return;
        };
        if check.request != Some(request) {
            return;
        }
        check.request = None;
        if let Some(doubt) = doubt {
            let user_id = check.user_id.clone();
            self.error = Some(doubt.reason().to_owned());
            self.set_doubt(user_id, doubt);
        }
    }

    /// There is something to say about `user_id`, the person in the field: the past is not
    /// shared with them unless the user turns it on now.
    pub fn set_doubt(&mut self, user_id: String, doubt: Doubt) {
        self.forget_person();
        self.check = Some(PersonCheck {
            user_id,
            request: None,
            doubt: Some(doubt),
            share_usual: self.share_past,
            since: Instant::now(),
            on_screen: false,
        });
        self.share_past = false;
        self.focus = self.focus.min(self.slots() - 1);
    }

    /// The field was typed into. What was said of one person says nothing of the next.
    pub fn person_edited(&mut self) {
        match parse_user(self.user.as_str()) {
            // A space more, or the like: what was said still holds.
            Ok(user_id) if self.is_checked(&user_id) => {
                if let Some(doubt) = self.doubt() {
                    self.error = Some(doubt.reason().to_owned());
                }
            }
            _ => self.forget_person(),
        }
    }

    pub(super) fn forget_person(&mut self) {
        if let Some(check) = self.check.take()
            && check.doubt.is_some()
        {
            self.share_past = check.share_usual;
        }
    }

    /// What the person invited will be able to read of the past, in a line for the popup.
    pub fn past_note(&self) -> Option<&'static str> {
        if self.stage != Stage::Invite {
            return None;
        }
        match self.past {
            Some(past) => Some(past_note(past, self.share_past)),
            None => self
                .past_request
                .map(|_| "Checking what they can read of the past…"),
        }
    }

    /// The worker's answer to `request`. The first one counts: what the popup says does not
    /// change under a user who has read it.
    pub fn answer_past(&mut self, request: u64, past: crate::matrix::PastMessages) {
        if self.past.is_some() || self.past_request.is_none_or(|first| request < first) {
            return;
        }
        self.past = Some(past);
        // "Still checking" is over, and so is what stood there instead while nobody could be asked.
        let waited = [Some(PAST_NOT_YET), Some(UNREACHED)].contains(&self.error.as_deref());
        if self.busy.is_none() && waited {
            self.error = None;
        }
        self.focus = self.focus.min(self.slots() - 1);
    }
}

#[cfg(test)]
mod tests;
