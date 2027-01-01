//! The window for finding and making (`NewPopup`), with one page for each `Stage`: a direct chat, a
//! new room or space, the public rooms of a server, what a room looks like before joining it, and
//! inviting somebody. It is one window, so what was typed is still there after a step back.
//!
//! What is special about inviting is in `invite.rs`. Its keys are in `app/rooms/new_room.rs`; it is
//! drawn in `ui/roominfo/new_room.rs`.

use super::FIELD_MAX;
use super::address::{Address, clean_input, parse_address};
use super::invite::PersonCheck;
use crate::lineedit::LineEdit;
use crate::lists::{Move, Place};
use crate::time::Instant;

/// The longest message that can be begun while its chat is being made: no server takes an
/// event of more bytes.
pub const MESSAGE_MAX: usize = 64 * 1024;
/// What servers accept for a room name: its input stops there.
pub const NAME_MAX: usize = 255;

/// The server whose public rooms Browse shows when the own server lists none for the
/// search: the biggest list there is.
pub const DIR_FALLBACK: &str = "matrix.org";

/// What an address in Browse's search field names.
#[derive(Clone, PartialEq, Eq)]
pub enum BrowseTarget {
    /// A room: its address or id, and the servers to ask about it.
    Room { target: String, via: Vec<String> },
    /// A person: their profile, where a chat with them starts.
    Person(String),
}

/// Hand-written, as for [`Address`]: the room or person stays out of logs.
impl std::fmt::Debug for BrowseTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Room { via, .. } => write!(f, "BrowseTarget::Room(via {} servers)", via.len()),
            Self::Person(_) => f.write_str("BrowseTarget::Person"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Pick one of the ways below.
    Choose,
    Direct,
    Create,
    /// A space: a room that gathers other rooms.
    CreateSpace,
    /// Join a room: search the public room directory, or name a room (or a person) by
    /// its address or a link.
    Browse,
    /// Inspect an unjoined room's summary before joining or asking to join.
    Preview,
    /// Invite someone to the room the popup was opened for.
    Invite,
}

impl Stage {
    pub const CHOICES: [Stage; 4] = [
        Stage::Browse,
        Stage::Direct,
        Stage::Create,
        Stage::CreateSpace,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Stage::Choose => "New chat or room",
            Stage::Direct => "Start a direct chat",
            Stage::Create => "Create a room",
            Stage::CreateSpace => "Create a space",
            Stage::Browse => "Join a room",
            Stage::Preview => "Room preview",
            Stage::Invite => "Invite to this room",
        }
    }

    /// What the chooser says under the title.
    pub fn summary(self) -> &'static str {
        match self {
            Stage::Direct => "With one person, by user ID",
            Stage::Create => "Private or public, with a name of your choice",
            Stage::CreateSpace => "A place that gathers rooms, to share or to tidy up",
            Stage::Browse => "Search by name, or paste an address or a link",
            Stage::Choose | Stage::Preview | Stage::Invite => "",
        }
    }
}

/// Action button inside the Room Preview screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewButton {
    Open,
    Accept,
    Withdraw,
    Join,
    Knock,
    Cancel,
}

impl PreviewButton {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open room",
            Self::Accept => "Accept invite",
            Self::Withdraw => "Withdraw request",
            Self::Join => "Join room",
            Self::Knock => "Ask to join",
            Self::Cancel => "Cancel",
        }
    }
}

/// The form behind Ctrl-N. One popup for all stages, so going back keeps what was typed.
#[derive(Clone)]
pub struct NewPopup {
    pub stage: Stage,
    /// Cursor in the chooser.
    pub choice: usize,
    /// Opened at a form directly: Esc closes instead of going back to the chooser.
    pub single: bool,
    pub user: LineEdit,
    /// The first message to that person, typed while the chat is being made
    /// ([`Self::takes_message`]): it goes along into the chat's message box, unsent.
    pub message: LineEdit,
    pub name: LineEdit,
    pub topic: LineEdit,
    pub public: bool,
    pub alias: LineEdit,
    pub encrypted: bool,
    /// The slot with the cursor (see `Self::slots`).
    pub focus: usize,
    /// What is being waited for; input is locked meanwhile.
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    /// Id and name of the room to invite to.
    pub room: Option<(String, String)>,
    /// Who asked to join it, where the user accepted that and something has to be decided
    /// first: inviting this person accepts them ([`Self::accepts`]).
    pub join_request: Option<String>,
    /// That room is a space.
    pub into_space: bool,
    /// What someone invited to that room can read of its past, once the worker has said;
    /// never asked of a space, which has no messages.
    pub past: Option<crate::matrix::PastMessages>,
    /// Number of the first request for [`Self::past`]. The popup's room never changes, so
    /// the answer to any request from this one on is good; those of a popup closed before
    /// have lower numbers.
    pub past_request: Option<u64>,
    /// When it was asked for last.
    pub past_asked: Option<Instant>,
    /// Send the keys to past messages along. On, as the room's own setting says, until the
    /// user turns it off, or there is something to say about the person first
    /// ([`Self::doubt`]): then it takes the user to turn it on again.
    pub share_past: bool,
    /// What is known of the person in the field, once the worker was asked.
    pub check: Option<PersonCheck>,
    /// Number of the request whose answer is awaited; answers to others are not ours.
    pub request: Option<u64>,
    /// The chat is there (its room id, and since when), and the room list does not have it
    /// yet: what is typed still goes here ([`Self::busy`] stays), until this very chat opens,
    /// whatever other room opens meanwhile.
    pub made: Option<(String, Instant)>,
    /// Type-ahead user search matches shown under the user ID field.
    pub user_results: Vec<crate::matrix::UserMatch>,
    /// The server has more people who match than it gave: said below them.
    pub user_more: bool,
    /// Highlighted row inside `user_results`, if the user stepped into the dropdown.
    pub user_selected: Option<usize>,
    /// The first of `user_results` that is shown.
    pub user_scroll: usize,
    /// How many of them the last draw had room for: none where it did not show them.
    pub user_page: usize,
    /// The highlighted row that a draw has brought into view already: the wheel may take it
    /// out of view since.
    pub user_in_view: Option<usize>,
    /// True while a debounced/worker user directory lookup is pending for this input.
    pub user_searching: bool,
    /// Generation of the search for what is in the field, until its answer is there. Also where
    /// nobody could be asked for it: whatever `user_results` holds then is of other words.
    pub user_search_gen: Option<u64>,
    /// Public room directory search filter.
    pub dir_query: LineEdit,
    /// Optional server name for public room directory (`None` / blank = own homeserver).
    pub dir_server: LineEdit,
    /// Placeholder label for the own homeserver in the directory server field.
    pub dir_default_server: Option<String>,
    /// Public rooms returned so far for the active directory search.
    pub dir_results: Vec<crate::matrix::PublicRoom>,
    /// Where the user is in `dir_results`.
    pub dir_place: Place,
    /// Whether another page of directory results exists on the server.
    pub dir_has_more: bool,
    /// True while an initial directory search is pending.
    pub dir_searching: bool,
    /// True while a pagination batch is pending.
    pub dir_loading_more: bool,
    /// Generation of the active directory search.
    pub dir_search_gen: Option<u64>,
    /// Directory lookup error shown cleanly instead of hanging.
    pub dir_error: Option<String>,
    /// The list, or the rest of it, is to be asked for once there is a connection: nobody could
    /// be asked for it, or the one who was is gone.
    pub dir_wanted: bool,
    /// The server whose list is shown because the own server's had nothing for the
    /// search ([`DIR_FALLBACK`]); `None` while the list is the one asked for.
    pub dir_fallback: Option<String>,
    /// Room ID or alias for the room preview screen.
    pub preview_target: String,
    /// Homeservers passed via `via=` for previewing/joining/knocking.
    pub preview_via: Vec<String>,
    /// True while `ManageCmd::Preview` is in flight.
    pub preview_loading: bool,
    /// Request number of the `ManageEvent::Preview` that is not there yet. Also where nobody
    /// could be asked for one: then nothing is loading.
    pub preview_request: Option<u64>,
    /// Fetched (or directory-seeded) preview summary.
    pub preview: Option<crate::matrix::RoomPreview>,
    /// There is none because nobody could be reached, who would also be asked to join the room.
    pub preview_unreached: bool,
    /// Optional knock reason entered on the preview screen.
    pub preview_reason: LineEdit,
    /// True when the preview was opened from `Browse` so Cancel/Esc returns there.
    pub preview_from_browse: bool,
}

/// Hand-written: what is typed here (names, topics, who is being written to) is private.
impl std::fmt::Debug for NewPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewPopup")
            .field("stage", &self.stage)
            .field("busy", &self.busy)
            .field("made", &self.made.is_some())
            .finish_non_exhaustive()
    }
}

impl NewPopup {
    pub const NAME: usize = 0;
    pub const TOPIC: usize = 1;
    pub const ACCESS: usize = 2;
    /// The address of a public room, or the encryption switch of a private one.
    pub const EXTRA: usize = 3;
    pub const BUTTON: usize = 4;
    /// The message to somebody the chat is being made with. No slot to step to: it is there
    /// while nothing else is.
    pub const MESSAGE: usize = 5;

    /// The switch for past messages of an invitation, under the field for the person.
    pub const SHARE: usize = 1;

    pub const DIR_SEARCH: usize = 0;
    pub const DIR_SERVER: usize = 1;

    pub fn new(stage: Stage) -> Self {
        Self {
            stage,
            choice: 0,
            single: stage != Stage::Choose,
            user: LineEdit::new().with_max_bytes(FIELD_MAX),
            message: LineEdit::message().with_max_bytes(MESSAGE_MAX),
            name: LineEdit::new().with_max_bytes(NAME_MAX),
            topic: LineEdit::new().with_max_bytes(FIELD_MAX),
            public: false,
            alias: LineEdit::new().with_max_bytes(FIELD_MAX),
            encrypted: true,
            focus: 0,
            busy: None,
            error: None,
            room: None,
            join_request: None,
            into_space: false,
            past: None,
            past_request: None,
            past_asked: None,
            share_past: true,
            check: None,
            request: None,
            made: None,
            user_results: Vec::new(),
            user_more: false,
            user_selected: None,
            user_scroll: 0,
            user_page: 0,
            user_in_view: None,
            user_searching: false,
            user_search_gen: None,
            dir_query: LineEdit::new().with_max_bytes(FIELD_MAX),
            dir_server: LineEdit::new().with_max_bytes(FIELD_MAX),
            dir_default_server: None,
            dir_results: Vec::new(),
            dir_place: Place::default(),
            dir_has_more: false,
            dir_searching: false,
            dir_loading_more: false,
            dir_search_gen: None,
            dir_error: None,
            dir_wanted: false,
            dir_fallback: None,
            preview_target: String::new(),
            preview_via: Vec::new(),
            preview_loading: false,
            preview_request: None,
            preview: None,
            preview_unreached: false,
            preview_reason: LineEdit::new().with_max_bytes(FIELD_MAX),
            preview_from_browse: false,
        }
    }

    pub fn slots(&self) -> usize {
        match self.stage {
            Stage::Choose => Stage::CHOICES.len(),
            Stage::Create | Stage::CreateSpace => Self::BUTTON + 1,
            Stage::Browse => 2,
            Stage::Preview => usize::from(self.preview_has_reason()) + self.preview_buttons().len(),
            Stage::Direct => 1,
            Stage::Invite => 1 + usize::from(self.share_offered()),
        }
    }

    /// The chat with the person in the field is being made: meanwhile the first message to
    /// them can be typed.
    pub fn takes_message(&self) -> bool {
        self.stage == Stage::Direct && self.busy.is_some()
    }

    /// There is a message in it that would be lost with the window, whether it is being typed
    /// or waits for the next try.
    pub fn message_written(&self) -> bool {
        !crate::text::is_blank(&self.message)
    }

    /// Nothing is waited for any more, and nothing came of it: the form is as it was before,
    /// and what was typed meanwhile stays for the next try (blanks are nothing to keep).
    pub fn stop_waiting(&mut self) {
        self.busy = None;
        self.request = None;
        self.made = None;
        if !self.message_written() {
            self.message.clear();
        }
    }

    /// The worker has stopped, and nothing comes that it was looking for: people, a server's
    /// rooms, a preview. What is still missing stays noted, to be asked for once there is a
    /// connection. `why` is shown where a list would be.
    pub fn stop_looking(&mut self, why: &str) {
        self.user_searching = false;
        if std::mem::take(&mut self.preview_loading) {
            // There are other buttons now than the one that stops the waiting.
            self.focus = self.default_preview_focus();
        }
        // (Only the worker that brought the first page can bring the next one.)
        self.dir_wanted |= self.dir_searching || self.dir_loading_more || self.dir_has_more;
        if self.dir_searching {
            self.dir_not_asked(why);
        }
        self.dir_loading_more = false;
    }

    /// Nobody can be asked for a server's rooms now, and `why`.
    pub fn dir_not_asked(&mut self, why: &str) {
        self.dir_wanted = true;
        self.dir_searching = false;
        self.dir_error = Some(why.to_owned());
    }

    /// The text being typed into, if the cursor is in a text field.
    pub fn field_mut(&mut self) -> Option<&mut LineEdit> {
        self.field_at_mut(self.focus)
    }

    pub fn field_at_mut(&mut self, slot: usize) -> Option<&mut LineEdit> {
        match (self.stage, slot) {
            (Stage::Direct | Stage::Invite, 0) => Some(&mut self.user),
            (Stage::Direct, Self::MESSAGE) if self.takes_message() => Some(&mut self.message),
            (Stage::Browse, Self::DIR_SEARCH) => Some(&mut self.dir_query),
            (Stage::Browse, Self::DIR_SERVER) => Some(&mut self.dir_server),
            (Stage::Preview, 0) if self.preview_has_reason() => Some(&mut self.preview_reason),
            (Stage::Create | Stage::CreateSpace, Self::NAME) => Some(&mut self.name),
            (Stage::Create | Stage::CreateSpace, Self::TOPIC) => Some(&mut self.topic),
            (Stage::Create | Stage::CreateSpace, Self::EXTRA) if self.public => {
                Some(&mut self.alias)
            }
            _ => None,
        }
    }

    /// [`Self::field_at_mut`], to read.
    pub fn field_at(&self, slot: usize) -> Option<&LineEdit> {
        match (self.stage, slot) {
            (Stage::Direct | Stage::Invite, 0) => Some(&self.user),
            (Stage::Direct, Self::MESSAGE) if self.takes_message() => Some(&self.message),
            (Stage::Browse, Self::DIR_SEARCH) => Some(&self.dir_query),
            (Stage::Browse, Self::DIR_SERVER) => Some(&self.dir_server),
            (Stage::Preview, 0) if self.preview_has_reason() => Some(&self.preview_reason),
            (Stage::Create | Stage::CreateSpace, Self::NAME) => Some(&self.name),
            (Stage::Create | Stage::CreateSpace, Self::TOPIC) => Some(&self.topic),
            (Stage::Create | Stage::CreateSpace, Self::EXTRA) if self.public => Some(&self.alias),
            _ => None,
        }
    }

    /// Flips the switch in `slot`; false if there is none.
    pub fn flip(&mut self, slot: usize) -> bool {
        match (self.stage, slot) {
            (Stage::Create | Stage::CreateSpace, Self::ACCESS) => self.public = !self.public,
            (Stage::Create, Self::EXTRA) if !self.public => self.encrypted = !self.encrypted,
            (Stage::Invite, Self::SHARE) if self.share_offered() => {
                if self.just_doubted() {
                    return true;
                }
                // Only somebody who can read why it is off has been told.
                if self.share_past || self.doubt_on_screen() {
                    self.share_past = !self.share_past;
                }
                // What failed was failing to share: not the news any more. What there is to
                // say about the person stays, whichever way the switch is.
                self.error = self.doubt().map(|doubt| doubt.reason().to_owned());
            }
            _ => return false,
        }
        true
    }

    /// Whether the slot can take the cursor: a private space has nothing to say in
    /// the slot where a room has its encryption switch (spaces are not encrypted).
    pub fn live(&self, slot: usize) -> bool {
        !(self.stage == Stage::CreateSpace && slot == Self::EXTRA && !self.public)
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.slots() as isize;
        if self.stage == Stage::Choose {
            self.choice = (self.choice as isize + delta).rem_euclid(count) as usize;
        } else {
            self.focus = (self.focus as isize + delta).rem_euclid(count) as usize;
            if !self.live(self.focus) {
                let past = if delta < 0 { -1 } else { 1 };
                self.focus = (self.focus as isize + past).rem_euclid(count) as usize;
            }
        }
    }

    pub fn go(&mut self, stage: Stage) {
        self.stage = stage;
        self.focus = 0;
        self.error = None;
        // Its reason went with the error.
        self.forget_person();
        self.clear_user_search();
        if stage != Stage::Preview {
            self.preview_loading = false;
            self.preview_request = None;
            self.preview_from_browse = false;
        }
    }

    pub fn clear_user_search(&mut self) {
        self.user_results.clear();
        self.user_more = false;
        self.user_selected = None;
        self.user_in_view = None;
        self.user_scroll = 0;
        self.user_searching = false;
        self.user_search_gen = None;
    }

    /// The window is drawn without the people found. Once it shows them again, the highlighted
    /// one is among those.
    pub fn no_people_shown(&mut self) {
        self.user_page = 0;
        self.user_in_view = None;
    }

    /// A key moves through the people found. Above the first of them nobody is highlighted: Enter
    /// is for what is in the field then.
    pub fn go_user_search(&mut self, to: Move) {
        let Some(last) = self.user_results.len().checked_sub(1) else {
            self.user_selected = None;
            return;
        };
        self.user_selected = match (self.user_selected, to) {
            (None, Move::Up) => Some(last),
            (None | Some(0), Move::Up | Move::PageUp) => None,
            // From above the first one.
            (at, _) => {
                let at = at.map_or(-1, |at| at as isize);
                let to = at.saturating_add(to.rows(self.user_page));
                Some(to.clamp(0, last as isize) as usize)
            }
        };
        self.user_in_view = None;
    }

    /// Takes the people who are `gone` out of those found. The highlight stays with its
    /// person, not with their row, and goes with them: Enter never means somebody else than
    /// before. Who is in view stays there too.
    pub fn drop_people_found(&mut self, gone: impl Fn(&str) -> bool) {
        let people = &self.user_results;
        let left_above = |row: usize| {
            let above = people.iter().take(row);
            above.filter(|person| !gone(&person.user_id)).count()
        };
        let row_now = |row: usize| {
            let person = people.get(row)?;
            (!gone(&person.user_id)).then(|| left_above(row))
        };
        self.user_selected = self.user_selected.and_then(row_now);
        self.user_in_view = self.user_in_view.and_then(row_now);
        self.user_scroll = left_above(self.user_scroll);
        self.user_results.retain(|person| !gone(&person.user_id));
    }

    /// The wheel and a swipe go through the people found, down with `lines` above 0. What is
    /// highlighted and what is in the field stay as they are, as in Browse.
    pub fn scroll_user_search(&mut self, lines: isize) {
        if self.user_page > 0 {
            let last = self.user_results.len().saturating_sub(self.user_page);
            self.user_scroll = self.user_scroll.saturating_add_signed(lines).min(last);
        }
    }

    /// The search field holds an address or a link instead of words to search for: a
    /// room's (or a message's, for its room) or a person's. A directory search for it finds
    /// the room only if that server happens to list it, so Browse offers it itself instead.
    pub fn dir_address(&self) -> Option<BrowseTarget> {
        Some(match parse_address(self.dir_query.as_str()).ok()? {
            Address::Room { target, via }
            | Address::Event {
                room: target, via, ..
            } => BrowseTarget::Room { target, via },
            Address::User(user_id) => BrowseTarget::Person(user_id),
        })
    }

    /// The words to ask [`DIR_FALLBACK`]'s list for, when the own server's list just came
    /// back empty for them: only once per search, and not when that server is ours or
    /// another server was asked for by name.
    pub fn dir_fallback_query(&self) -> Option<String> {
        let ours = self.dir_default_server.as_deref().unwrap_or_default();
        (self.stage == Stage::Browse
            && self.busy.is_none()
            && self.dir_fallback.is_none()
            && self.dir_results.is_empty()
            && clean_input(self.dir_server.as_str()).trim().is_empty()
            && !ours.eq_ignore_ascii_case(DIR_FALLBACK))
        .then(|| clean_input(self.dir_query.as_str()).trim().to_owned())
    }

    pub fn clear_dir_search(&mut self) {
        self.dir_results.clear();
        self.dir_place.restart();
        self.dir_has_more = false;
        self.dir_searching = false;
        self.dir_loading_more = false;
        self.dir_search_gen = None;
        self.dir_error = None;
        self.dir_wanted = false;
        self.dir_fallback = None;
    }

    /// The highlighted room, or with `by_view` the last one on the screen, is near the end of
    /// what is there, and the server has more.
    pub fn near_dir_end(&self, by_view: bool) -> bool {
        let len = self.dir_results.len();
        let place = &self.dir_place;
        let at = if by_view {
            place.scroll + place.page.max(1)
        } else {
            place.selected
        };
        self.dir_has_more
            && !self.dir_searching
            && !self.dir_loading_more
            && (by_view || len > 0)
            && at + 3 >= len
    }

    pub fn preview_buttons(&self) -> Vec<PreviewButton> {
        use crate::matrix::PreviewMembership;
        if let Some(preview) = &self.preview {
            match preview.membership {
                PreviewMembership::Joined => {
                    return vec![PreviewButton::Open, PreviewButton::Cancel];
                }
                PreviewMembership::Invited => {
                    return vec![PreviewButton::Accept, PreviewButton::Cancel];
                }
                PreviewMembership::Knocked => {
                    return vec![PreviewButton::Withdraw, PreviewButton::Cancel];
                }
                PreviewMembership::Banned => return vec![PreviewButton::Cancel],
                PreviewMembership::None => {}
            }
            let mut out = Vec::new();
            if preview.join_rule.can_join() {
                out.push(PreviewButton::Join);
            }
            if preview.join_rule.can_knock() {
                out.push(PreviewButton::Knock);
            }
            out.push(PreviewButton::Cancel);
            out
        } else if self.preview_loading {
            vec![PreviewButton::Cancel]
        } else {
            // Preview failed or offline: still let the user attempt a join/knock or cancel.
            vec![
                PreviewButton::Join,
                PreviewButton::Knock,
                PreviewButton::Cancel,
            ]
        }
    }

    pub fn preview_has_reason(&self) -> bool {
        self.preview_buttons().contains(&PreviewButton::Knock)
    }

    pub fn preview_button_at(&self, slot: usize) -> Option<PreviewButton> {
        let base = usize::from(self.preview_has_reason());
        slot.checked_sub(base)
            .and_then(|i| self.preview_buttons().get(i).copied())
    }

    /// The preview is there, or why there is none. Where the window did not wait for it, somebody
    /// writes the reason by now, stands on a button or has pressed one: that goes on.
    pub fn preview_came(
        &mut self,
        result: Result<crate::matrix::RoomPreview, crate::matrix::NoPreview>,
    ) {
        let has_waited = std::mem::take(&mut self.preview_loading);
        let stood_on = self.preview_button_at(self.focus);
        self.preview_request = None;
        self.preview_unreached = result.as_ref().is_err_and(|none| none.unreached);
        match result {
            Ok(preview) => self.preview = Some(preview),
            // (What came of a button says more.)
            Err(_) if self.busy.is_some() || self.error.is_some() => {}
            Err(none) => self.error = Some(none.why),
        }
        let has_reason = self.preview_has_reason();
        let same = match stood_on {
            Some(button) => {
                let mut buttons = self.preview_buttons().into_iter();
                let at = buttons.position(|other| other == button);
                at.map(|at| usize::from(has_reason) + at)
            }
            None => has_reason.then_some(0),
        };
        self.focus = same
            .filter(|_| !has_waited)
            .unwrap_or_else(|| self.default_preview_focus());
    }

    pub fn default_preview_focus(&self) -> usize {
        if let Some(pos) = self
            .preview_buttons()
            .iter()
            .position(|b| *b != PreviewButton::Cancel)
        {
            usize::from(self.preview_has_reason()) + pos
        } else {
            usize::from(self.preview_has_reason())
        }
    }
}

#[cfg(test)]
mod tests;
