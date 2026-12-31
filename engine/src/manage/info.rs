//! The window about one room or space, Room info (`InfoPopup`): what it knows of the room, which
//! row is highlighted, what is open on top of the rows (`OnTop`), what it asks before it acts
//! (`Confirm`) and which answer it waits for (`Pending`).
//!
//! Which rows there are is in `rows.rs`, the room's settings in `subviews.rs`, what is asked about
//! a person in `moderation.rs`. Its keys are in `app/rooms.rs`; it is drawn in `ui/roominfo.rs`.

use std::collections::HashMap;

use super::invite::ACCEPTED_READ_PAST;
use super::moderation::{BanPrompt, RoleChooser};
use super::rows::{CachedRows, InfoRow, InfoRows, RowId};
use super::subviews::{
    AddressEntry, Asked, BRIDGED_NO_UPGRADE, PERMISSIONS_NOT_YET, RoomSetting, SettingSubview,
    UPGRADED_ALREADY, address_entries, follow_allow,
};
use super::{Ask, FIELD_MAX, enter_or_tap};
use crate::lineedit::LineEdit;
use crate::lists::Move;
use crate::matrix::{
    PermissionsEdit, RoomDetails, RoomGuestAccess, RoomImagePackInfo, RoomKnockRequest, RoomMember,
    SpaceChild,
};
use crate::model::{RoomKind, disambiguated};
use crate::person::{self, Own, Person, PersonStep};
use crate::rowguard::RowGuard;
use crate::scroll::Drawn;

/// What the user was asked to confirm by doing it a second time.
#[derive(Clone, PartialEq, Eq)]
pub enum Confirm {
    Leave,
    /// Remove the member with this user id.
    Remove(String),
    /// Decline the incoming knock request from this user id.
    DeclineKnock(String),
    /// Unban the member with this user id.
    Unban(String),
    /// Ignore the member with this user id.
    Ignore(String),
    /// Stop ignoring the member with this user id.
    Unignore(String),
    /// There is no direct chat with this user yet: create one and invite them.
    NewChat(String),
    /// Take this room out of the space with this id, the one the room list is narrowed to.
    RemoveFromSpace(String),
    /// Take the room with this id out of this space.
    RemoveChild(String),
}

/// Hand-written: who it is about stays out of logs.
impl std::fmt::Debug for Confirm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Leave => "Confirm::Leave",
            Self::Remove(_) => "Confirm::Remove",
            Self::DeclineKnock(_) => "Confirm::DeclineKnock",
            Self::Unban(_) => "Confirm::Unban",
            Self::Ignore(_) => "Confirm::Ignore",
            Self::Unignore(_) => "Confirm::Unignore",
            Self::NewChat(_) => "Confirm::NewChat",
            Self::RemoveFromSpace(_) => "Confirm::RemoveFromSpace",
            Self::RemoveChild(_) => "Confirm::RemoveChild",
        })
    }
}

/// What is open on top of the rows of Room info or user info. That is one thing at most, the one
/// that is drawn there and that the keys are for: what opens takes the place of what was open.
#[derive(Clone, Default)]
pub enum OnTop {
    #[default]
    Nothing,
    /// The name, the topic or our own name, while it is typed in its row.
    Field(InfoRow, LineEdit),
    /// The reason for a ban, while it is typed.
    Reason(BanPrompt),
    /// The roles to choose one from for somebody.
    Roles(RoleChooser),
    /// The page of one of the room's settings.
    Page(SettingSubview),
}

impl OnTop {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Nothing)
    }

    /// Whether the rows below can be used. What is chosen or typed about somebody closes then;
    /// a row that is typed in keeps the keys and the clicks, and a page covers them all.
    pub fn leaves_the_rows(&self) -> bool {
        match self {
            Self::Nothing | Self::Reason(_) | Self::Roles(_) => true,
            Self::Field(..) | Self::Page(_) => false,
        }
    }

    /// The reason or the list of roles closes, if that is what is open.
    pub fn close_about_them(&mut self) {
        if matches!(self, Self::Reason(_) | Self::Roles(_)) {
            *self = Self::Nothing;
        }
    }

    /// The row that is typed in, and what.
    pub fn field(&self) -> Option<(InfoRow, &LineEdit)> {
        match self {
            Self::Field(row, typed) => Some((*row, typed)),
            Self::Nothing | Self::Reason(_) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn field_mut(&mut self) -> Option<(InfoRow, &mut LineEdit)> {
        match self {
            Self::Field(row, typed) => Some((*row, typed)),
            Self::Nothing | Self::Reason(_) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn reason(&self) -> Option<&BanPrompt> {
        match self {
            Self::Reason(prompt) => Some(prompt),
            Self::Nothing | Self::Field(..) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn reason_mut(&mut self) -> Option<&mut BanPrompt> {
        match self {
            Self::Reason(prompt) => Some(prompt),
            Self::Nothing | Self::Field(..) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn roles(&self) -> Option<&RoleChooser> {
        match self {
            Self::Roles(chooser) => Some(chooser),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Page(_) => None,
        }
    }

    pub fn roles_mut(&mut self) -> Option<&mut RoleChooser> {
        match self {
            Self::Roles(chooser) => Some(chooser),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Page(_) => None,
        }
    }

    pub fn page(&self) -> Option<&SettingSubview> {
        match self {
            Self::Page(page) => Some(page),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Roles(_) => None,
        }
    }

    pub fn page_mut(&mut self) -> Option<&mut SettingSubview> {
        match self {
            Self::Page(page) => Some(page),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Roles(_) => None,
        }
    }
}

/// The answer the room info view is waiting for. Any other answer leaves it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    /// A direct chat to open, by the number of the request.
    Chat(u64),
    Change(crate::matrix::Change),
    /// A step on a person, by the number of the request.
    Step(u64),
    /// Somebody to be ignored, or no longer, by the number of the request.
    Ignore(u64),
    /// Someone who asked to join to be let in, by the number of the request: the next one
    /// can be accepted while this answer is still to come.
    Accept(u64),
    Leave,
    /// A change of a space, by the number of the request.
    Space(u64),
    /// An upgrade of the room, by the number of the request: the new room is opened.
    Upgrade(u64),
}

/// A space as the room info of a room in it needs it: the one the room list is
/// narrowed to.
#[derive(Clone, PartialEq, Eq)]
pub struct SpaceRef {
    pub id: String,
    pub name: String,
    /// We may take rooms out of it.
    pub can_edit: bool,
}

impl std::fmt::Debug for SpaceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SpaceRef(can_edit: {})", self.can_edit)
    }
}

/// What to highlight once the details are in: most rows come only with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// The row the window was opened for.
    Row(InfoRow),
    /// The first one that changes nothing, or somebody the user looks for by then.
    Harmless,
}

#[derive(Clone)]
pub struct InfoPopup {
    pub room_id: String,
    /// Name and kind as the room list has them, until the details arrive.
    pub name: String,
    pub kind: RoomKind,
    /// The room is a space: its rooms are listed, and what only fits a chat is left out.
    pub space: bool,
    /// The space the room list is narrowed to, if this room is directly in it.
    pub in_space: Option<SpaceRef>,
    /// There is a space this room could be put into.
    pub can_add_to_space: bool,
    /// The room is bridged to another network, as the room list knows: it is not
    /// upgraded from here.
    pub bridged: bool,
    pub details: Option<RoomDetails>,
    pub error: Option<String>,
    /// Why the details did not come the last time. What `error` says of that is over once they
    /// do, and what it says of something else is not.
    pub not_loaded: Option<String>,
    pub notice: Option<String>,
    /// Narrows the member list.
    pub filter: LineEdit,
    /// The row that was highlighted when [`Self::filter_mut`] gave the filter away.
    before_filter: Option<InfoRow>,
    /// The filter was typed last and matches nobody, so the selection is just where
    /// it was left: until a row is chosen, the filter's line is what is in view and
    /// the keys for a row go to the filter.
    pub blind: bool,
    /// Index into `Self::rows`. The highlighted row, unless none is: see `Self::current`.
    pub selected: usize,
    /// Keeps the keys and the clicks to the row that was seen as the rows change.
    pub guard: RowGuard,
    /// The same for the list of the room's addresses.
    pub address_guard: RowGuard,
    /// First line shown, and how many fit (as of the last draw).
    pub scroll: usize,
    pub page: usize,
    /// Ask the next draw to bring the selected row into view.
    pub reveal: bool,
    /// The first and last line of the selected row as of the last draw. `None` before the
    /// first.
    pub line: Option<(usize, usize)>,
    /// How it was drawn last: a row that asks stays where it was.
    pub drawn: Option<Drawn>,
    /// Whether the collapsible Room settings section above Members is expanded.
    pub settings_open: bool,
    /// What is typed, chosen or shown on top of the rows.
    pub on_top: OnTop,
    /// Whether the room is in the homeserver's public directory, as the server says.
    pub listed: Asked<bool>,
    /// Whether guests may join, as the server says: the sync does not bring it.
    pub guests: Asked<RoomGuestAccess>,
    /// A change is on its way to the server.
    pub busy: Option<&'static str>,
    /// Which answer ends `busy`.
    pub pending: Option<Pending>,
    /// By room of this space: the number of the newest request known here to suggest it, or
    /// no longer.
    pub suggested: HashMap<String, u64>,
    /// See [`Wanted`]. `None` once the user has chosen for themselves.
    wanted: Option<Wanted>,
    /// Counts replacements of the room details so the row list knows when to rebuild.
    pub(super) details_rev: u64,
    /// The popup's rows as last built, kept until one of their inputs changes.
    pub(super) rows_cache: std::cell::RefCell<Option<CachedRows>>,
}

/// Hand-written: which room, names and topics stay out of logs.
impl std::fmt::Debug for InfoPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InfoPopup")
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl InfoPopup {
    pub fn new(room_id: &str, name: &str, kind: RoomKind) -> Self {
        Self {
            room_id: room_id.to_owned(),
            name: name.to_owned(),
            kind,
            space: false,
            in_space: None,
            can_add_to_space: false,
            bridged: false,
            details: None,
            error: None,
            not_loaded: None,
            notice: None,
            filter: LineEdit::new().with_max_bytes(FIELD_MAX),
            before_filter: None,
            blind: false,
            selected: 0,
            guard: RowGuard::default(),
            address_guard: RowGuard::default(),
            scroll: 0,
            page: 10,
            reveal: true,
            line: None,
            drawn: None,
            settings_open: false,
            on_top: OnTop::Nothing,
            listed: Asked::default(),
            guests: Asked::default(),
            busy: None,
            pending: None,
            suggested: HashMap::new(),
            wanted: None,
            details_rev: 0,
            rows_cache: std::cell::RefCell::new(None),
        }
    }

    /// The info of a space. Until its details are in, there is hardly more to do than to leave it:
    /// nothing is highlighted then, so that Enter in a window that has just opened does not ask
    /// about that. With the details the first row that changes nothing is.
    pub fn for_space(space_id: &str, name: &str) -> Self {
        let mut popup = Self {
            space: true,
            wanted: Some(Wanted::Harmless),
            ..Self::new(space_id, name, RoomKind::Room)
        };
        popup.guard.let_go(0);
        popup
    }

    /// The details are still to come, and with them what is to be highlighted.
    pub fn opening(&self) -> bool {
        self.wanted.is_some()
    }

    /// What the room list says about this room and the spaces. The selection stays on its
    /// row, and nothing is selected where the row is gone.
    pub fn set_space_context(&mut self, in_space: Option<SpaceRef>, can_add: bool) {
        if self.in_space == in_space && self.can_add_to_space == can_add {
            return;
        }
        let before = self.rows();
        self.in_space = in_space;
        self.can_add_to_space = can_add;
        self.rows_changed(&before);
    }

    /// The rows are other ones than `before`, of the same details: the highlight stays with
    /// its row.
    fn rows_changed(&mut self, before: &InfoRows) {
        let details = self.details.as_ref();
        let ids = RowId::all(before, details);
        let now = RowId::all(&self.rows(), details);
        self.selected = self.guard.changed(&ids, &now, self.selected);
    }

    /// Locks the view until the answer `pending` is there. What was chosen or typed about
    /// somebody closes, whatever it is that begins.
    pub fn wait_for(&mut self, pending: Pending, label: &'static str) {
        self.clear_subprompts();
        self.busy = Some(label);
        self.pending = Some(pending);
    }

    /// Whether `question` is about the row that is highlighted, and what it asks can be done
    /// there: a yes would be meant for it.
    pub fn question_stands(&self, question: &Confirm) -> bool {
        let Some(row) = self.current().filter(|_| self.busy.is_none()) else {
            return false;
        };
        let member = |user_id: &String| self.member(row).filter(|it| it.user_id == *user_id);
        // Without the room's permissions the rows go by the defaults.
        let pending = |details: &RoomDetails| details.permissions_pending;
        let known = !self.details.as_ref().is_some_and(pending);
        match question {
            Confirm::Leave => row == InfoRow::Leave,
            Confirm::Remove(user_id) => member(user_id).is_some_and(|it| known && it.removable),
            Confirm::Unban(user_id) => member(user_id).is_some_and(|it| known && it.unbannable),
            Confirm::Ignore(user_id) | Confirm::Unignore(user_id) | Confirm::NewChat(user_id) => {
                member(user_id).is_some()
            }
            Confirm::DeclineKnock(user_id) => self
                .knock_request(row)
                .is_some_and(|it| known && it.user_id == *user_id && it.declinable),
            Confirm::RemoveFromSpace(space_id) => {
                let this = |space: &SpaceRef| space.id == *space_id && space.can_edit;
                row == InfoRow::RemoveFromSpace && self.in_space.as_ref().is_some_and(this)
            }
            Confirm::RemoveChild(room_id) => {
                let this = |it: &SpaceChild| it.room_id == *room_id;
                known && self.can_edit_children() && self.child(row).is_some_and(this)
            }
        }
    }

    /// Whether `address` is the one that is highlighted among the room's, and can be deleted.
    pub fn may_delete(&self, address: &str) -> bool {
        let Some(SettingSubview::Addresses { selected, .. }) = self.on_top.page() else {
            return false;
        };
        let entries = self.details.as_ref().map(address_entries);
        let entry = self
            .address_guard
            .highlighted(*selected)
            .and_then(|at| entries?.into_iter().nth(at));
        self.busy.is_none()
            && self.setting_editable(RoomSetting::Addresses)
            && entry.is_some_and(|entry| entry.is_local && entry.alias == address)
    }

    /// The highlighted row asks something now: it comes into view, with room for the words.
    pub fn show_question(&mut self) {
        self.reveal = true;
        if let Some(drawn) = &mut self.drawn {
            drawn.asked = None;
        }
    }

    /// What is chosen or typed about the highlighted person closes.
    pub fn clear_subprompts(&mut self) {
        self.on_top.close_about_them();
    }

    /// What is typed where typing goes while a row or an address may ask something, and which
    /// field or button of the page has the focus.
    pub fn typed(&self) -> (&str, usize) {
        match self.on_top.page() {
            Some(SettingSubview::Addresses { input, focus, .. }) => (input.as_str(), *focus),
            _ => (self.filter.as_str(), 0),
        }
    }

    /// Ends the wait if `answer` is the one waited for.
    pub fn answered(&mut self, answer: Pending) -> bool {
        if self.pending != Some(answer) {
            return false;
        }
        self.pending = None;
        self.busy = None;
        true
    }

    pub fn invited(&self) -> bool {
        self.kind == RoomKind::Invite
    }

    pub fn knocked(&self) -> bool {
        self.kind == RoomKind::Knock
    }

    pub fn pending(&self) -> bool {
        self.kind.is_pending()
    }

    pub fn direct(&self) -> bool {
        !self.space
            && self
                .details
                .as_ref()
                .map_or(self.kind == RoomKind::Person, |details| details.direct)
    }

    /// Whether the room is bridged, as its bridges were found. Found bridged while the
    /// upgrade is being confirmed: the confirmation is withdrawn and says why, as
    /// [`Self::set_details`] does when the power to upgrade goes; an upgrade under way
    /// already is waited for.
    pub fn set_bridged(&mut self, bridged: bool) {
        self.bridged = bridged;
        let upgrading = matches!(self.pending, Some(Pending::Upgrade(_)));
        if bridged
            && !upgrading
            && matches!(
                self.on_top.page(),
                Some(SettingSubview::UpgradeConfirm { .. })
            )
        {
            self.on_top = OnTop::Nothing;
            self.error = Some(BRIDGED_NO_UPGRADE.to_owned());
        }
    }

    /// The rooms of the space, if this is one and they are known.
    pub fn children(&self) -> &[SpaceChild] {
        self.details
            .as_ref()
            .and_then(|details| details.space.as_ref())
            .map_or(&[], |space| space.children.as_slice())
    }

    /// The server answered `request`: `taken`, and then the room `child_id` of this space is
    /// suggested from now on, or no longer. Not if something newer is known of that room: the
    /// answer to what an earlier window on the space asked for may come after it.
    pub fn suggest(&mut self, request: u64, child_id: &str, on: bool, taken: bool) {
        let newest = self.suggested.get(child_id).copied().unwrap_or_default();
        if request < newest {
            return;
        }
        if !taken {
            // An earlier one that the server takes counts again, even if its answer comes after
            // the details were fetched anew. They may be older than somebody else's change then,
            // until they are fetched the next time.
            self.suggested.remove(child_id);
            return;
        }
        self.suggested.insert(child_id.to_owned(), request);
        let space = self.details.as_mut().and_then(|it| it.space.as_mut());
        let children = space.map_or(&mut [][..], |space| &mut space.children[..]);
        if let Some(child) = children.iter_mut().find(|child| child.room_id == child_id) {
            child.suggested = on;
        }
    }

    /// We may put rooms into this space and take them out.
    pub fn can_edit_children(&self) -> bool {
        self.details
            .as_ref()
            .and_then(|details| details.space.as_ref())
            .is_some_and(|space| space.can_edit)
    }

    pub fn child(&self, row: InfoRow) -> Option<&SpaceChild> {
        if let InfoRow::Child(index) = row {
            self.children().get(index)
        } else {
            None
        }
    }

    pub fn selected_child(&self) -> Option<&SpaceChild> {
        self.child(self.current()?)
    }

    /// The highlighted row: none where the one that was is gone, until the user chooses.
    pub fn current(&self) -> Option<InfoRow> {
        let rows = self.rows();
        let at = self.guard.highlighted(self.selected)?;
        rows.get(at.min(rows.len().saturating_sub(1))).copied()
    }

    pub fn knock_request(&self, row: InfoRow) -> Option<&RoomKnockRequest> {
        if let InfoRow::KnockRequest(index) = row {
            self.details.as_ref()?.knock_requests.get(index)
        } else {
            None
        }
    }

    /// What accepting a request to join gives away, in a line for above them.
    pub fn accepting_shares(&self) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        (details.newcomers_read_past && details.knock_requests.iter().any(|req| req.acceptable))
            .then_some(ACCEPTED_READ_PAST)
    }

    pub fn selected_knock_request(&self) -> Option<&RoomKnockRequest> {
        self.knock_request(self.current()?)
    }

    pub fn image_pack(&self, row: InfoRow) -> Option<&RoomImagePackInfo> {
        if let InfoRow::ImagePack(index) = row {
            self.details.as_ref()?.image_packs.get(index)
        } else {
            None
        }
    }

    pub fn member(&self, row: InfoRow) -> Option<&RoomMember> {
        if let InfoRow::Member(index) = row {
            self.details.as_ref()?.members.get(index)
        } else {
            None
        }
    }

    pub fn selected_member(&self) -> Option<&RoomMember> {
        self.member(self.current()?)
    }

    /// Whom `step` would be about: `user_id`, or else who is highlighted, where the step is one
    /// for such a row.
    pub fn person(&self, step: PersonStep, user_id: Option<&str>) -> Option<Person> {
        let details = self.details.as_ref()?;
        let known = !details.permissions_pending;
        match step {
            PersonStep::Accept | PersonStep::Decline | PersonStep::BanKnock => match user_id {
                Some(id) => details.knock_requests.iter().find(|it| it.user_id == id),
                None => self.selected_knock_request(),
            }
            .map(|request| Person {
                name: self.label(&request.user_id),
                ..Person::from_knock(request, known)
            }),
            PersonStep::Remove
            | PersonStep::Ban
            | PersonStep::Unban
            | PersonStep::Role
            | PersonStep::Ignore
            | PersonStep::Unignore => match user_id {
                Some(id) => details.members.iter().find(|it| it.user_id == id),
                None => self.selected_member(),
            }
            .map(|member| Person {
                name: self.label(&member.user_id),
                ..Person::from_member(member, known)
            }),
        }
    }

    /// What somebody in the room is called, or who asks to join. Empty where they have no name,
    /// or are not there.
    pub fn name_of(&self, user_id: &str) -> &str {
        let Some(details) = &self.details else {
            return "";
        };
        let members = details.members.iter().map(|it| (&it.user_id, &it.name));
        let requests = details.knock_requests.iter();
        let mut everybody = members.chain(requests.map(|it| (&it.user_id, &it.name)));
        everybody
            .find(|(id, _)| *id == user_id)
            .map_or("", |(_, name)| name.as_str())
    }

    /// The same, with their ID where somebody else there goes by the same name, and their ID
    /// where they have none.
    pub fn label(&self, user_id: &str) -> String {
        let Some(details) = &self.details else {
            return user_id.to_owned();
        };
        let members = details.members.iter().map(|it| (&it.user_id, &it.name));
        let requests = details
            .knock_requests
            .iter()
            .map(|it| (&it.user_id, &it.name));
        let name = self.name_of(user_id);
        if name.is_empty() {
            return user_id.to_owned();
        }
        let mut others = members.chain(requests).filter(|(id, _)| *id != user_id);
        match others.any(|(_, other)| other == name) {
            true => disambiguated(name, user_id),
            false => name.to_owned(),
        }
    }

    /// What we are in the room ourselves.
    pub fn own_rank(&self) -> Own {
        let own = |details: &RoomDetails| Own {
            creator: details.own_is_creator,
            level: details.own_power_level,
            admins: details.admin_count,
        };
        self.details.as_ref().map(own).unwrap_or_default()
    }

    /// Selects `row` if it is shown; before the details are in, as soon as it is.
    pub fn select(&mut self, row: InfoRow) {
        if let Some(at) = self.rows().iter().position(|r| *r == row) {
            if at != self.selected {
                self.clear_subprompts();
            }
            self.point_at(at);
            self.reveal = true;
        } else if self.details.is_none() {
            self.wanted = Some(Wanted::Row(row));
        }
    }

    /// The row at `at` is highlighted.
    pub fn point_at(&mut self, at: usize) {
        self.wanted = None;
        self.selected = at;
        self.blind = false;
        self.guard.chosen(at);
    }

    pub fn step(&mut self, delta: isize) {
        self.notice = None;
        self.clear_subprompts();
        // The user has chosen for themselves.
        self.wanted = None;
        let was_blind = std::mem::take(&mut self.blind);
        // Up from the first row: what stands above it (name, topic, facts) comes
        // back into view; in a low window the rows alone can fill it. (Not while the
        // row itself was out of view behind a filter: then it is shown first.)
        let on_the_first = delta < 0 && self.selected == 0 && !was_blind && !self.guard.nobody();
        if on_the_first {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
        }
        // Then too: the row the user meant may just have gone.
        let len = self.rows().len();
        self.selected = self.guard.step(self.selected, delta, len);
        self.reveal = !on_the_first;
    }

    /// A key moves through the rows.
    pub fn go(&mut self, to: Move) {
        if to.is_page() {
            self.guard.paging();
        }
        // The row at the edge of one page is on the next one, too.
        self.step(to.rows(self.page.saturating_sub(1)));
        if to == Move::First {
            // All the way: what stands above the first row, too.
            self.scroll = 0;
            self.reveal = false;
        }
    }

    /// The members are looked for with this: what stands in the filter, without the spaces around
    /// it. (A phone's keyboard puts one after a word that it offers.)
    pub fn looks_for(&self) -> &str {
        self.filter.trim()
    }

    /// The member filter, to change what is typed there: [`Self::filter_changed`] comes after a
    /// change. The row that is highlighted now is noted for it.
    pub fn filter_mut(&mut self) -> &mut LineEdit {
        self.before_filter = self.current();
        &mut self.filter
    }

    /// Another text is in the member filter: the first match gets the selection, or, where
    /// nobody is looked for (any more), the row that had it before.
    pub fn filter_changed(&mut self) {
        let before = self.before_filter.take();
        self.clear_subprompts();
        let rows = self.rows();
        let all = self.looks_for().is_empty();
        let wanted = if all {
            // Emptied, or only spaces: the selection stays where it was.
            rows.iter().position(|r| Some(*r) == before)
        } else {
            rows.iter().position(|r| matches!(r, InfoRow::Member(_)))
        };
        let nobody = self.guard.nobody();
        self.guard.narrowed();
        if nobody && wanted.is_none() {
            // Nor is anybody now.
            self.guard.let_go(self.selected);
        }
        self.blind = !all && wanted.is_none();
        self.selected = wanted.unwrap_or(self.selected.min(rows.len().saturating_sub(1)));
        self.reveal = true;
        if all && !self.opening() {
            self.highlight_somebody();
        }
    }

    /// Where nobody is highlighted: the first one that is looked for, or, where nobody is, the first
    /// row that changes nothing.
    fn highlight_somebody(&mut self) {
        if !self.guard.nobody() {
            return;
        }
        let looked_for = !self.looks_for().is_empty();
        let first = self.rows().iter().position(|row| match looked_for {
            true => matches!(row, InfoRow::Member(_)),
            false => row.changes_nothing(),
        });
        if let Some(at) = first {
            self.point_at(at);
        }
    }

    /// Whether the filter's line is in view rather than the selected row: see `blind`.
    pub fn typing_blind(&self) -> bool {
        self.blind
            && !self.looks_for().is_empty()
            && self.on_top.field().is_none()
            && !matches!(self.current(), Some(InfoRow::Member(_)))
    }

    /// The arrows are for the highlighted row, whatever stands in the filter.
    pub fn row_has_arrows(&self) -> bool {
        !self.typing_blind()
            && matches!(
                self.current(),
                Some(InfoRow::Notify | InfoRow::SettingsToggle | InfoRow::ImagePack(_))
            )
    }

    /// Changes the member filter; the first match gets the selection.
    pub fn set_filter(&mut self, filter: String) {
        if self.filter.as_str() != filter {
            self.filter_mut().set(filter);
            self.filter_changed();
        }
    }

    /// Something is pressed: what was said of the last thing is no news any more. Why there are no
    /// details is still true, and is said again.
    pub fn forget_what_was_said(&mut self) {
        let why = self.not_loaded.as_ref().filter(|_| self.details.is_none());
        self.error = why.cloned();
        self.notice = None;
    }

    /// The details did not come. What is shown stays, with the reason it may be out of date.
    pub fn details_failed(&mut self, why: String) {
        self.not_loaded = Some(why.clone());
        self.error = Some(why);
    }

    /// Takes new details, keeping the selection on the same row (members move when
    /// the list is reloaded).
    pub fn set_details(&mut self, details: RoomDetails) {
        let why = self.not_loaded.take();
        if why.is_some() && self.error == why {
            self.error = None;
        }
        let rows_before = self.rows();
        self.name.clone_from(&details.name);
        let details_before = self.details.replace(details);
        self.details_rev = self.details_rev.wrapping_add(1);
        // What we no longer have the right to do is withdrawn. (A question has a rule of its
        // own: [`Self::question_stands`].)
        let mut on_top = std::mem::take(&mut self.on_top);
        let who = |step, user_id: &str| self.person(step, Some(user_id));
        if let Some(why) = person::follow(&mut on_top, self.own_rank(), who) {
            self.error = Some(why);
        }
        self.on_top = on_top;
        let Some(details) = self.details.as_ref() else {
            return;
        };
        let allowed = match self.on_top.field().map(|(row, _)| row) {
            Some(InfoRow::Name) => details.can_rename,
            Some(InfoRow::Topic) => details.can_set_topic,
            _ => true,
        };
        if !allowed {
            self.on_top = OnTop::Nothing;
            self.error = Some("You are no longer allowed to change this.".to_owned());
        }
        // The upgrade under way closes the room itself: its answer is waited for.
        let upgrading = matches!(self.pending, Some(Pending::Upgrade(_)));
        match self.on_top.page_mut() {
            Some(SettingSubview::JoinRule { .. } | SettingSubview::JoinSpaces { .. })
                if !details.settings_power.can_join_rule =>
            {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to change who can join.".to_owned());
            }
            Some(SettingSubview::JoinSpaces { rows, selected, .. }) => {
                if let Some(lock) = details.allow.locked {
                    self.on_top = OnTop::Nothing;
                    self.error = Some(lock.reason().to_owned());
                } else {
                    follow_allow(rows, &details.allow);
                    *selected = (*selected).min(rows.len().saturating_sub(1));
                }
            }
            Some(SettingSubview::GuestAccess { .. }) if !details.settings_power.can_guests => {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to change guest access.".to_owned());
            }
            Some(SettingSubview::History { .. }) if !details.settings_power.can_history => {
                self.on_top = OnTop::Nothing;
                self.error =
                    Some("You are no longer allowed to change history visibility.".to_owned());
            }
            Some(SettingSubview::EncryptConfirm { .. }) if details.encrypted == Some(true) => {
                self.on_top = OnTop::Nothing;
                self.notice = Some("Encryption is already enabled in this room.".to_owned());
            }
            Some(SettingSubview::EncryptConfirm { .. }) if !details.settings_power.can_encrypt => {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to turn on encryption.".to_owned());
            }
            Some(SettingSubview::UpgradeConfirm { .. }) if upgrading => {}
            Some(SettingSubview::UpgradeConfirm { .. }) if details.tombstoned => {
                self.on_top = OnTop::Nothing;
                self.notice = Some(UPGRADED_ALREADY.to_owned());
            }
            Some(SettingSubview::UpgradeConfirm { .. }) if details.permissions_pending => {
                self.on_top = OnTop::Nothing;
                self.error = Some(PERMISSIONS_NOT_YET.to_owned());
            }
            Some(SettingSubview::UpgradeConfirm { .. }) if !details.settings_power.can_upgrade => {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to upgrade this room.".to_owned());
            }
            Some(SettingSubview::Picture { .. }) if !details.settings_power.can_avatar => {
                self.on_top = OnTop::Nothing;
                self.error =
                    Some("You are no longer allowed to change the room picture.".to_owned());
            }
            Some(SettingSubview::Addresses { selected, .. }) => {
                let entries = address_entries(details);
                let before = details_before.as_ref().map(address_entries);
                let names = |entries: &[AddressEntry]| -> Vec<String> {
                    entries.iter().map(|entry| entry.alias.clone()).collect()
                };
                let before = names(&before.unwrap_or_default());
                let now = names(&entries);
                *selected = self.address_guard.changed(&before, &now, *selected);
            }
            Some(SettingSubview::Permissions { draft, .. })
                if !details.settings_power.can_permissions =>
            {
                *draft = PermissionsEdit::of(details.permissions);
            }
            _ => {}
        }
        let before = RowId::all(&rows_before, details_before.as_ref());
        let now = RowId::all(&self.rows(), self.details.as_ref());
        self.selected = self.guard.changed(&before, &now, self.selected);
        if details_before.is_none() {
            // They were loaded: what stood there before was no list of the room's yet.
            self.guard.loaded();
        }
        if let Some(wanted) = self.wanted.take() {
            if let Wanted::Row(row) = wanted {
                self.select(row);
            }
            self.highlight_somebody();
        }
    }

    pub fn scroll_by(&mut self, lines: isize) {
        match self.on_top.page_mut() {
            // These texts scroll on their own (kept in bounds when drawn).
            Some(
                SettingSubview::UpgradeConfirm { scroll, .. }
                | SettingSubview::ListConfirm { scroll, .. },
            ) => {
                *scroll = scroll.saturating_add_signed(lines);
                return;
            }
            // The list follows its selection.
            Some(SettingSubview::JoinSpaces { rows, selected, .. }) => {
                *selected = selected
                    .saturating_add_signed(lines)
                    .min(rows.len().saturating_sub(1));
                return;
            }
            _ => {}
        }
        self.scroll = (self.scroll as isize + lines).max(0) as usize;
        self.reveal = false;
        self.drawn = None;
    }

    /// How leaving is called for this kind of room.
    pub fn leave_label(&self) -> &'static str {
        if self.invited() {
            "Decline invitation"
        } else if self.knocked() {
            "Withdraw request"
        } else if self.direct() {
            "Leave this chat"
        } else if self.space {
            "Leave space"
        } else {
            "Leave room"
        }
    }

    /// The ways to ask before leaving, each of which needs less room than the one before. What is
    /// lost with the room (`lost`, and the same in few words) has to be read whole, as the keys do:
    /// it is what Enter means. That older versions are left, too, does as long as there is room.
    pub fn ways_to_ask_to_leave(&self, lost: [Option<&str>; 2], touch: bool) -> Vec<Ask> {
        let older = self.details.as_ref().is_some_and(|it| it.older_rooms);
        let [full, in_short] = lost;
        let mut ways = Vec::new();
        for with_older in [older, false] {
            for lost in [full, in_short.or(full)] {
                let words = self.leave_confirm(lost, touch);
                let parts = 1 + usize::from(lost.is_some()) + usize::from(with_older);
                let whole: Vec<&str> = words.split(" · ").take(parts).collect();
                let whole = whole.join(" · ");
                ways.push(Ask { words, whole });
            }
        }
        ways
    }

    /// The question before leaving: the keys first, then what is lost with the room (`lost`). A
    /// narrow window cuts what comes after that.
    pub fn leave_confirm(&self, lost: Option<&str>, touch: bool) -> String {
        let again = enter_or_tap(touch);
        if self.invited() {
            return format!("{again} again to decline, Esc to keep it");
        }
        if self.knocked() {
            return format!("{again} again to withdraw, Esc to keep waiting");
        }
        let lost = lost.map_or_else(String::new, |lost| format!(" · {lost}"));
        // What else is left stands before what is good to know.
        let older = match &self.details {
            Some(details) if details.older_rooms => " · its older versions are left, too",
            Some(_) | None => "",
        };
        let more = if self.space {
            "the rooms in it are not left"
        } else {
            "this device forgets the room"
        };
        format!("{again} again to leave, Esc to stay{lost}{older} · {more}")
    }

    /// The user opens or closes "Room settings". What stands below has other numbers then.
    pub fn show_settings(&mut self, open: bool) {
        let mut rows = self.rows().into_iter();
        let toggle = rows.position(|row| row == InfoRow::SettingsToggle);
        self.settings_open = open;
        self.guard.renumbered(toggle.map_or(0, |row| row + 1));
        self.reveal = true;
    }

    /// The room list's view of the room changed (an invitation was accepted, say).
    pub fn set_kind(&mut self, kind: RoomKind) {
        let was_pending = self.pending();
        let before = self.rows();
        self.kind = kind;
        if was_pending != self.pending() {
            self.on_top = OnTop::Nothing;
            self.settings_open = false;
            self.listed = Asked::default();
            self.guests = Asked::default();
            self.notice = None;
            self.rows_changed(&before);
            self.reveal = true;
        }
    }
}

#[cfg(test)]
mod tests;
