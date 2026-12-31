//! State and redacting Debug implementations for User Info and Own Profile popups.

use std::fmt;

use crate::lineedit::LineEdit;
use crate::lists::Move;
use crate::manage::{Confirm, OnTop, enter_or_tap};
use crate::matrix::{
    Membership, OwnProfile, OwnProfileAction, RoomMember, UserProfile, UserSharedRoom,
    UserVerifyStatus, fallback_localpart,
};
use crate::person::{self, Own, Person, PersonStep};
use crate::scroll::Drawn;
use crate::text::is_blank;

/// The longest display name servers accept: its input stops there.
pub const PROFILE_NAME_MAX: usize = 255;

/// Context about the app session that controls which User Info rows are shown and enabled.
#[derive(Debug, Clone, Copy, Default)]
pub struct UserInfoCtx {
    /// There is an account to act with: not the demo. (Whether its connection is up just now
    /// is looked at when something is sent.)
    pub connected: bool,
    pub can_mention: bool,
    pub is_self: bool,
    pub ignored: bool,
    /// The user's own identity is another one than this device had verified
    /// ([`crate::matrix::Security::replaced`]).
    pub own_replaced: bool,
    /// What to do before this device can verify another person, if it is known that it cannot
    /// ([`crate::verify::VerifyState::people_refusal`]).
    pub verify_refusal: Option<&'static str>,
}

/// Interactive actions available inside the User Info popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserAction {
    DirectChat,
    Mention,
    /// Take the identity that changed as theirs (it had not been verified).
    AcceptIdentity,
    /// Their verified identity changed, or the verification does not count any more: no
    /// longer take them as verified.
    WithdrawVerification,
    Verify,
    IgnoreToggle,
    Role,
    Kick,
    Ban,
    Unban,
}

impl UserAction {
    pub fn label(self, ignored: bool) -> &'static str {
        match self {
            Self::DirectChat => "Direct chat",
            Self::Mention => "Mention in composer",
            Self::AcceptIdentity => "Accept new identity",
            Self::WithdrawVerification => "Withdraw verification",
            Self::Verify => "Verify user",
            Self::IgnoreToggle => {
                if ignored {
                    "Stop ignoring"
                } else {
                    "Ignore user"
                }
            }
            Self::Role => "Change role…",
            Self::Kick => "Remove from room",
            Self::Ban => "Ban from room…",
            Self::Unban => "Unban from room",
        }
    }

    pub fn is_destructive(self) -> bool {
        matches!(self, Self::Kick | Self::Ban)
    }
}

/// One selectable row in the User Info popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserInfoRow {
    Action(UserAction),
    SharedRoom(usize),
}

/// Pending worker operation owned by the open User Info popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserPending {
    Chat(u64),
    /// Accepting a new identity or withdrawing a verification: the request.
    Identity(u64),
    /// A step on them in the room, by the number of the request.
    Step(u64),
    /// They are to be ignored, or no longer, by the number of the request.
    Ignore(u64),
}

/// Modal showing another user's (or own) profile, shared rooms, and contextual actions.
#[derive(Clone)]
pub struct UserInfoPopup {
    pub user_id: String,
    pub room_id: Option<String>,
    pub initial_name: Option<String>,
    pub initial_member: Option<RoomMember>,
    pub own_is_creator: bool,
    pub own_power_level: i64,
    pub admin_count: usize,
    pub loading: bool,
    pub request: u64,
    /// They were looked up once more, because the room's permissions overtook the answer.
    pub overtaken: bool,
    pub profile: Option<UserProfile>,
    pub error: Option<String>,
    /// Why they could not be looked up the last time. What `error` says of that is over once they
    /// are, and what it says of something else is not.
    pub not_loaded: Option<String>,
    pub notice: Option<String>,
    pub selected: usize,
    pub scroll: usize,
    pub page: usize,
    pub reveal: bool,
    /// The line the highlighted row was on then. `None` before the first draw.
    pub line: Option<usize>,
    /// How it was drawn last: a row that asks stays where it was.
    pub drawn: Option<Drawn>,
    /// What is typed or chosen about them on top of the rows.
    pub on_top: OnTop,
    pub busy: Option<&'static str>,
    pub pending: Option<UserPending>,
}

/// Never logs user IDs, names, error text, or ban reasons.
impl fmt::Debug for UserInfoPopup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserInfoPopup")
            .field("loading", &self.loading)
            .field("has_profile", &self.profile.is_some())
            .field("has_room", &self.room_id.is_some())
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl UserInfoPopup {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        user_id: String,
        room_id: Option<String>,
        initial_name: Option<String>,
        initial_member: Option<RoomMember>,
        own_is_creator: bool,
        own_power_level: i64,
        admin_count: usize,
        request: u64,
        loading: bool,
    ) -> Self {
        Self {
            user_id,
            room_id,
            initial_name,
            initial_member,
            own_is_creator,
            own_power_level,
            admin_count,
            loading,
            request,
            overtaken: false,
            profile: None,
            error: None,
            not_loaded: None,
            notice: None,
            selected: 0,
            scroll: 0,
            page: 10,
            reveal: true,
            line: None,
            drawn: None,
            on_top: OnTop::Nothing,
            busy: None,
            pending: None,
        }
    }

    /// Locks the window until the answer `pending` is there. What was chosen or typed about
    /// them closes, whatever it is that begins.
    pub fn wait_for(&mut self, pending: UserPending, label: &'static str) {
        self.clear_subprompts();
        self.busy = Some(label);
        self.pending = Some(pending);
    }

    /// Something is pressed: what was said of the last thing is no news any more. Why they could
    /// not be looked up is still true while nothing is known of them, and is said again.
    pub fn forget_what_was_said(&mut self) {
        let why = self.not_loaded.as_ref().filter(|_| self.profile.is_none());
        self.error = why.cloned();
        self.notice = None;
    }

    /// They could not be looked up. What is shown stays, with the reason it may be out of date.
    pub fn not_looked_up(&mut self, why: String) {
        self.not_loaded = Some(why.clone());
        self.error = Some(why);
    }

    pub fn answered(&mut self, answer: UserPending) -> bool {
        if self.pending != Some(answer) {
            return false;
        }
        self.pending = None;
        self.busy = None;
        true
    }

    /// The person as a member of the room, as last looked up. What the window was opened with
    /// stands only until then, and where it could not be looked up.
    pub fn effective_member(&self) -> Option<&RoomMember> {
        match self.profile.as_ref().map(|profile| &profile.room_member) {
            Some(Membership::Member(member)) => Some(member),
            Some(Membership::Gone) => None,
            Some(Membership::Unknown) | None => self.initial_member.as_ref(),
        }
    }

    /// They were looked up before the room's power levels arrived: what may be done to them
    /// there is not known.
    pub fn permissions_pending(&self) -> bool {
        let pending = |profile: &UserProfile| profile.permissions_pending;
        self.profile.as_ref().is_some_and(pending)
    }

    pub fn display_name(&self) -> String {
        if let Some(name) = self
            .profile
            .as_ref()
            .and_then(|p| p.display_name.as_deref())
            .filter(|n| !is_blank(n))
        {
            return name.to_owned();
        }
        if let Some(name) = self
            .initial_member
            .as_ref()
            .map(|m| m.name.as_str())
            .filter(|n| !is_blank(n))
        {
            return name.to_owned();
        }
        if let Some(name) = self.initial_name.as_deref().filter(|n| !is_blank(n)) {
            return name.to_owned();
        }
        fallback_localpart(&self.user_id)
    }

    /// Whom `step` would be about: them, unless it is one for whoever is in the room, and they
    /// are not. `own`: the window is about us.
    pub fn person(&self, step: PersonStep, own: bool) -> Option<Person> {
        let member = self
            .effective_member()
            .map(|member| Person::from_member(member, !self.permissions_pending()));
        match step {
            PersonStep::Ignore | PersonStep::Unignore => {
                Some(Person::outside(&self.user_id, self.display_name(), own))
            }
            PersonStep::Remove | PersonStep::Ban | PersonStep::Unban | PersonStep::Role => {
                let name = self.display_name();
                member.map(|person| Person { name, ..person })
            }
            // (These are for a request to join, which only Room info shows.)
            PersonStep::Accept | PersonStep::Decline | PersonStep::BanKnock => None,
        }
    }

    /// What we are in the room ourselves.
    pub fn own_rank(&self) -> Own {
        Own {
            creator: self.own_is_creator,
            level: self.own_power_level,
            admins: self.admin_count,
        }
    }

    pub fn avatar_url(&self) -> Option<&str> {
        self.profile.as_ref()?.avatar.as_deref()
    }

    pub fn verify_status(&self) -> UserVerifyStatus {
        self.profile
            .as_ref()
            .map_or(UserVerifyStatus::Unknown, |p| p.verify)
    }

    pub fn shared_rooms(&self) -> &[UserSharedRoom] {
        self.profile
            .as_ref()
            .map_or(&[], |p| p.shared_rooms.as_slice())
    }

    pub fn shared_rooms_incomplete(&self) -> bool {
        self.profile
            .as_ref()
            .is_some_and(|p| p.shared_rooms_incomplete)
    }

    pub fn rows(&self, ctx: &UserInfoCtx) -> Vec<UserInfoRow> {
        let mut rows = Vec::new();
        if !ctx.is_self {
            rows.push(UserInfoRow::Action(UserAction::DirectChat));
        }
        if ctx.can_mention {
            rows.push(UserInfoRow::Action(UserAction::Mention));
        }
        if !ctx.is_self {
            // A changed identity: what to do about it comes first.
            match self.verify_status() {
                UserVerifyStatus::Changed => {
                    rows.push(UserInfoRow::Action(UserAction::AcceptIdentity));
                }
                UserVerifyStatus::Violation => {
                    rows.push(UserInfoRow::Action(UserAction::WithdrawVerification));
                }
                UserVerifyStatus::Verified
                | UserVerifyStatus::Unverified
                | UserVerifyStatus::Lapsed
                | UserVerifyStatus::NoKeys
                | UserVerifyStatus::Unknown => {}
            }
            if self.verify_status() != UserVerifyStatus::Verified {
                rows.push(UserInfoRow::Action(UserAction::Verify));
            }
            // No change of theirs is known: verifying them again is what fits, and comes first.
            if self.verify_status() == UserVerifyStatus::Lapsed {
                rows.push(UserInfoRow::Action(UserAction::WithdrawVerification));
            }
            rows.push(UserInfoRow::Action(UserAction::IgnoreToggle));
        }
        if let Some(member) = self.effective_member()
            && !self.permissions_pending()
        {
            if member.role_editable {
                rows.push(UserInfoRow::Action(UserAction::Role));
            }
            if member.removable {
                rows.push(UserInfoRow::Action(UserAction::Kick));
            }
            if member.bannable {
                rows.push(UserInfoRow::Action(UserAction::Ban));
            }
            if member.unbannable {
                rows.push(UserInfoRow::Action(UserAction::Unban));
            }
        }
        for index in 0..self.shared_rooms().len() {
            rows.push(UserInfoRow::SharedRoom(index));
        }
        rows
    }

    pub fn action_disabled_reason(
        &self,
        action: UserAction,
        ctx: &UserInfoCtx,
    ) -> Option<&'static str> {
        match action {
            UserAction::Mention => (!ctx.can_mention).then_some("Open a joined room to mention."),
            UserAction::WithdrawVerification if ctx.connected && ctx.own_replaced => {
                Some(crate::verify::PeopleRefusal::Unverified.short())
            }
            UserAction::DirectChat
            | UserAction::IgnoreToggle
            | UserAction::Role
            | UserAction::Kick
            | UserAction::Ban
            | UserAction::Unban
            | UserAction::AcceptIdentity
            | UserAction::WithdrawVerification => {
                (!ctx.connected).then_some("The demo has no account to do this with.")
            }
            UserAction::Verify => {
                if !ctx.connected {
                    Some("The demo has no account to do this with.")
                } else if self.loading {
                    Some("Loading encryption keys…")
                } else if self.verify_status() == UserVerifyStatus::Verified {
                    Some("This user is already verified.")
                } else if self.verify_status() == UserVerifyStatus::NoKeys {
                    Some("This user has no encryption keys yet.")
                } else {
                    ctx.verify_refusal
                }
            }
        }
    }

    pub fn current(&self, ctx: &UserInfoCtx) -> Option<UserInfoRow> {
        let rows = self.rows(ctx);
        rows.get(self.selected.min(rows.len().saturating_sub(1)))
            .copied()
    }

    /// Whether `question` is about the row that is highlighted, and what it asks can be done
    /// there: a yes would be meant for it.
    pub fn question_stands(&self, question: &Confirm, ctx: &UserInfoCtx) -> bool {
        let Some(UserInfoRow::Action(row)) = self.current(ctx).filter(|_| self.busy.is_none())
        else {
            return false;
        };
        // (There is a row only for what can be done.)
        match question {
            Confirm::NewChat(user_id) => (row, user_id) == (UserAction::DirectChat, &self.user_id),
            Confirm::Ignore(user_id) | Confirm::Unignore(user_id) => {
                (row, user_id) == (UserAction::IgnoreToggle, &self.user_id)
            }
            Confirm::Remove(user_id) => (row, user_id) == (UserAction::Kick, &self.user_id),
            Confirm::Unban(user_id) => (row, user_id) == (UserAction::Unban, &self.user_id),
            Confirm::DeclineKnock(_)
            | Confirm::Leave
            | Confirm::RemoveFromSpace(_)
            | Confirm::RemoveChild(_) => false,
        }
    }

    /// The highlighted row asks something now: it comes into view, with room for the words.
    pub fn show_question(&mut self) {
        self.reveal = true;
        if let Some(drawn) = &mut self.drawn {
            drawn.asked = None;
        }
    }

    /// What is chosen or typed at the highlighted row closes.
    pub fn clear_subprompts(&mut self) {
        self.on_top.close_about_them();
    }

    /// They are looked up: what is typed or chosen about them closes where that is for nothing
    /// now, and the window says so.
    pub fn follow_them(&mut self) {
        let mut on_top = std::mem::take(&mut self.on_top);
        let own = self.profile.as_ref().is_some_and(|profile| profile.own);
        let who = |step, _: &str| self.person(step, own);
        if let Some(why) = person::follow(&mut on_top, self.own_rank(), who) {
            self.error = Some(why);
        }
        self.on_top = on_top;
    }

    pub fn step(&mut self, delta: isize, ctx: &UserInfoCtx) {
        let count = self.rows(ctx).len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        self.clear_subprompts();
        self.selected = self.selected.saturating_add_signed(delta).min(count - 1);
        self.reveal = true;
    }

    pub fn select(&mut self, index: usize, ctx: &UserInfoCtx) {
        let count = self.rows(ctx).len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let target = index.min(count - 1);
        if target != self.selected {
            self.clear_subprompts();
        }
        self.selected = target;
        self.reveal = true;
    }

    /// A key moves through the rows.
    pub fn go(&mut self, to: Move, ctx: &UserInfoCtx) {
        // The row at the edge of one page is on the next one, too.
        self.step(to.rows(self.page.saturating_sub(1)), ctx);
        if to == Move::First {
            // All the way: what stands above the first row, too.
            self.scroll = 0;
            self.reveal = false;
        }
    }

    /// What `question` says, where it is one of this window's. `touch`: see [`enter_or_tap`].
    pub fn confirm_prompt(&self, question: &Confirm, touch: bool) -> Option<String> {
        let name = self.display_name();
        let key = enter_or_tap(touch);
        Some(match question {
            Confirm::NewChat(_) => format!(
                "{key} again to start one, Esc to stay · no chat with {name} yet; they get an invitation"
            ),
            Confirm::Remove(_) => {
                format!("{key} again to remove, Esc to keep · {name} will be out of the room")
            }
            Confirm::Unban(_) => {
                format!("{key} again to unban, Esc to keep · {name} will be allowed back")
            }
            Confirm::Ignore(_) => {
                format!("{key} again to ignore, Esc to stay · {name}'s messages will be hidden")
            }
            Confirm::Unignore(_) => format!(
                "{key} again to stop ignoring, Esc to stay · {name}'s messages will show again"
            ),
            Confirm::DeclineKnock(_)
            | Confirm::Leave
            | Confirm::RemoveFromSpace(_)
            | Confirm::RemoveChild(_) => return None,
        })
    }
}

/// Form for viewing and changing the account's own display name and avatar.
#[derive(Clone)]
pub struct OwnProfilePopup {
    pub user_id: Option<String>,
    pub current_name: Option<String>,
    pub current_avatar: Option<String>,
    pub display_name: LineEdit,
    /// The path typed or dropped; in the browser the name of the picture picked.
    pub avatar_path: LineEdit,
    /// In the browser: the picture picked (or pasted, or dropped), checked, waiting for
    /// Set avatar.
    pub avatar_file: Option<crate::files::Source>,
    pub dirty_name: bool,
    pub focus: usize,
    pub busy: Option<&'static str>,
    pub pending: Option<OwnProfileAction>,
    pub error: Option<String>,
    pub notice: Option<String>,
}

/// Never prints display names, user IDs, file paths, or messages to logs.
impl fmt::Debug for OwnProfilePopup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnProfilePopup")
            .field("has_name", &self.current_name.is_some())
            .field("has_avatar", &self.current_avatar.is_some())
            .field("focus", &self.focus)
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl OwnProfilePopup {
    pub const NAME_INPUT: usize = 0;
    pub const SAVE_NAME: usize = 1;
    pub const AVATAR_PATH: usize = 2;
    pub const SET_AVATAR: usize = 3;
    pub const REMOVE_AVATAR: usize = 4;

    pub fn new(user_id: Option<String>, profile: Option<&OwnProfile>) -> Self {
        let current_name = profile.and_then(|p| p.display_name.clone());
        let current_avatar = profile.and_then(|p| p.avatar.clone());
        let mut display_name = LineEdit::new().with_max_bytes(PROFILE_NAME_MAX);
        if let Some(name) = &current_name {
            display_name.set(name);
        }
        Self {
            user_id,
            current_name,
            current_avatar,
            display_name,
            avatar_path: LineEdit::new().with_max_bytes(4096),
            avatar_file: None,
            dirty_name: false,
            focus: Self::NAME_INPUT,
            busy: None,
            pending: None,
            error: None,
            notice: None,
        }
    }

    pub fn slots(&self) -> &'static [usize] {
        if self.current_avatar.is_some() {
            &[
                Self::NAME_INPUT,
                Self::SAVE_NAME,
                Self::AVATAR_PATH,
                Self::SET_AVATAR,
                Self::REMOVE_AVATAR,
            ]
        } else {
            &[
                Self::NAME_INPUT,
                Self::SAVE_NAME,
                Self::AVATAR_PATH,
                Self::SET_AVATAR,
            ]
        }
    }

    pub fn step(&mut self, delta: isize) {
        let slots = self.slots();
        let pos = slots.iter().position(|s| *s == self.focus).unwrap_or(0);
        let next = (pos as isize + delta).rem_euclid(slots.len() as isize) as usize;
        self.focus = slots[next];
    }

    pub fn set_focus(&mut self, slot: usize) {
        if self.slots().contains(&slot) {
            self.focus = slot;
        }
    }

    pub fn sync_from(&mut self, profile: &OwnProfile) {
        self.current_name = profile.display_name.clone();
        self.current_avatar = profile.avatar.clone();
        if !self.dirty_name {
            self.display_name
                .set(profile.display_name.as_deref().unwrap_or(""));
        }
        if !self.slots().contains(&self.focus) {
            self.focus = Self::AVATAR_PATH;
        }
    }

    pub fn effective_name(&self) -> String {
        if let Some(name) = self.current_name.as_deref().filter(|n| !is_blank(n)) {
            return name.to_owned();
        }
        if let Some(uid) = &self.user_id {
            return fallback_localpart(uid);
        }
        "you".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::BanPrompt;
    use crate::matrix::MemberRole;

    fn sample_member(own: bool) -> RoomMember {
        RoomMember {
            user_id: if own {
                "@me:hs".into()
            } else {
                "@bob:hs".into()
            },
            name: if own { "Me".into() } else { "Bob".into() },
            role: MemberRole::User,
            power_level: 0,
            invited: false,
            banned: false,
            own,
            removable: !own,
            bannable: !own,
            unbannable: false,
            role_editable: true,
        }
    }

    /// Where fingers press, a question asks for a tap and names no key but Esc (which the key
    /// bar has).
    #[test]
    fn a_question_on_a_phone_asks_for_a_tap() {
        let bob = || "@bob:hs".to_owned();
        for confirm in [
            Confirm::NewChat(bob()),
            Confirm::Remove(bob()),
            Confirm::Unban(bob()),
            Confirm::Ignore(bob()),
            Confirm::Unignore(bob()),
        ] {
            let popup =
                UserInfoPopup::new(bob(), None, Some("Bob".into()), None, false, 0, 1, 1, false);
            let tap = popup.confirm_prompt(&confirm, true).unwrap();
            assert!(tap.starts_with("Tap again to "), "{tap}");
            assert!(!tap.contains("Enter"), "{tap}");
            let key = popup.confirm_prompt(&confirm, false).unwrap();
            assert_eq!(key.replacen("Enter", "Tap", 1), tap);
        }
    }

    #[test]
    fn user_info_popup_redacts_debug_output() {
        let mut popup = UserInfoPopup::new(
            "@secret_target:hs".into(),
            Some("!secret_room:hs".into()),
            Some("Secret Display Name".into()),
            None,
            false,
            0,
            1,
            7,
            false,
        );
        popup.error = Some("secret failure detail".into());
        popup.notice = Some("secret notice".into());
        popup.on_top = OnTop::Reason(BanPrompt::new("@secret_target:hs".into(), "Secret".into()));
        if let Some(bp) = popup.on_top.reason_mut() {
            bp.reason.set("top secret reason");
        }
        let dbg = format!("{popup:?}");
        assert!(!dbg.contains("secret_target"));
        assert!(!dbg.contains("secret_room"));
        assert!(!dbg.contains("Secret Display Name"));
        assert!(!dbg.contains("secret failure detail"));
        assert!(!dbg.contains("top secret reason"));
    }

    #[test]
    fn own_profile_popup_redacts_debug_and_skips_remove_when_no_avatar() {
        let profile = OwnProfile {
            display_name: Some("Alice Secret".into()),
            avatar: None,
            ..OwnProfile::default()
        };
        let mut popup = OwnProfilePopup::new(Some("@alice:hs".into()), Some(&profile));
        popup.avatar_path.set("/home/alice/private/pic.png");
        popup.error = Some("private upload err".into());
        let dbg = format!("{popup:?}");
        assert!(!dbg.contains("Alice Secret"));
        assert!(!dbg.contains("@alice:hs"));
        assert!(!dbg.contains("private/pic.png"));
        assert!(!dbg.contains("private upload err"));

        assert_eq!(popup.slots(), &[0, 1, 2, 3]);
        popup.focus = OwnProfilePopup::SET_AVATAR;
        popup.step(1);
        assert_eq!(popup.focus, OwnProfilePopup::NAME_INPUT);

        let with_avatar = OwnProfile {
            display_name: Some("Alice Updated".into()),
            avatar: Some("mxc://hs/av1".into()),
            ..OwnProfile::default()
        };
        popup.sync_from(&with_avatar);
        assert_eq!(popup.display_name.as_str(), "Alice Updated");
        assert_eq!(popup.slots(), &[0, 1, 2, 3, 4]);
    }

    #[test]
    fn user_info_rows_and_permissions_match_context() {
        let popup = UserInfoPopup::new(
            "@bob:hs".into(),
            Some("!room:hs".into()),
            Some("Bob".into()),
            Some(sample_member(false)),
            false,
            100,
            2,
            1,
            false,
        );
        let ctx = UserInfoCtx {
            connected: true,
            can_mention: true,
            is_self: false,
            ignored: true,
            own_replaced: false,
            verify_refusal: None,
        };
        let rows = popup.rows(&ctx);
        assert_eq!(
            rows,
            vec![
                UserInfoRow::Action(UserAction::DirectChat),
                UserInfoRow::Action(UserAction::Mention),
                UserInfoRow::Action(UserAction::Verify),
                UserInfoRow::Action(UserAction::IgnoreToggle),
                UserInfoRow::Action(UserAction::Role),
                UserInfoRow::Action(UserAction::Kick),
                UserInfoRow::Action(UserAction::Ban),
            ]
        );
        assert_eq!(UserAction::IgnoreToggle.label(ctx.ignored), "Stop ignoring");

        let mut verified_popup = popup.clone();
        verified_popup.profile = Some(UserProfile {
            verify: UserVerifyStatus::Verified,
            ..UserProfile::default()
        });
        assert!(
            !verified_popup
                .rows(&ctx)
                .contains(&UserInfoRow::Action(UserAction::Verify))
        );
        assert!(
            verified_popup
                .action_disabled_reason(UserAction::Verify, &ctx)
                .is_some()
        );

        let self_popup = UserInfoPopup::new(
            "@me:hs".into(),
            Some("!room:hs".into()),
            Some("Me".into()),
            Some(sample_member(true)),
            false,
            100,
            1,
            2,
            false,
        );
        let self_ctx = UserInfoCtx {
            connected: true,
            can_mention: false,
            is_self: true,
            ignored: false,
            own_replaced: false,
            verify_refusal: None,
        };
        assert_eq!(
            self_popup.rows(&self_ctx),
            vec![UserInfoRow::Action(UserAction::Role)]
        );
    }
}
