//! The windows against what somebody does not want to see: the people who are ignored, the report
//! of a message to the homeserver, and the question for a reason before a message is deleted or a
//! person is removed, banned or let back in.
//!
//! What the first two do is in `app/safety.rs`, the third in `app/moderation.rs`.

use crate::lineedit::LineEdit;
use crate::lists::Place;
use crate::rowguard::RowGuard;

/// Pop-up showing the account's `m.ignored_user_list` with search and unignore.
#[derive(Clone)]
pub struct IgnoredUsersPopup {
    pub filter: LineEdit,
    pub all: Vec<String>,
    pub filtered: Vec<usize>,
    /// In `filtered`. Whether its highlighted row counts, `guard` says: see
    /// `Self::selected_user`.
    pub place: Place,
    pub guard: RowGuard,
}

impl std::fmt::Debug for IgnoredUsersPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IgnoredUsersPopup")
            .field("count", &self.all.len())
            .field("shown", &self.filtered.len())
            .field("selected", &self.place.selected)
            .finish()
    }
}

impl IgnoredUsersPopup {
    pub fn new<'a>(users: impl IntoIterator<Item = &'a String>) -> Self {
        let mut all: Vec<String> = users.into_iter().cloned().collect();
        all.sort();
        all.dedup();
        let filtered: Vec<usize> = (0..all.len()).collect();
        Self {
            filter: LineEdit::new().with_max_bytes(256),
            all,
            filtered,
            place: Place::default(),
            guard: RowGuard::default(),
        }
    }

    /// The list as it is now: the highlight stays with its user, or goes with them.
    pub fn sync_users<'a>(&mut self, users: impl IntoIterator<Item = &'a String>) {
        let before = self.shown_users();
        let mut all: Vec<String> = users.into_iter().cloned().collect();
        all.sort();
        all.dedup();
        self.all = all;
        self.filtered = self.matching();
        let now = self.shown_users();
        let selected = self.guard.changed(&before, &now, self.place.selected);
        self.place.select(selected);
    }

    /// The filter was typed: the highlight stays with its user while they match.
    pub fn refilter(&mut self) {
        let keep = self.selected_user().map(str::to_owned);
        self.filtered = self.matching();
        let kept = keep.and_then(|user| self.shown_users().iter().position(|u| *u == user));
        let last = self.filtered.len().saturating_sub(1);
        self.place
            .select(kept.unwrap_or(self.place.selected.min(last)));
        self.guard.narrowed();
    }

    /// Who is listed, from the top.
    fn shown_users(&self) -> Vec<String> {
        let users = self
            .filtered
            .iter()
            .filter_map(|&index| self.all.get(index));
        users.cloned().collect()
    }

    /// The places in `all` of those the filter matches.
    fn matching(&self) -> Vec<usize> {
        let query = self.filter.as_str().trim().to_lowercase();
        if query.is_empty() {
            (0..self.all.len()).collect()
        } else {
            self.all
                .iter()
                .enumerate()
                .filter(|(_, user)| user.to_lowercase().contains(&query))
                .map(|(index, _)| index)
                .collect()
        }
    }

    pub fn selected_user(&self) -> Option<&str> {
        self.user_at(self.guard.highlighted(self.place.selected)?)
    }

    pub fn user_at(&self, row: usize) -> Option<&str> {
        let index = *self.filtered.get(row)?;
        self.all.get(index).map(String::as_str)
    }

    /// The user in this row is highlighted.
    pub fn point_at(&mut self, row: usize) {
        if row < self.filtered.len() {
            self.place.selected = row;
            self.guard.chosen(row);
        }
    }
}

/// Pop-up for reporting an offending message to the homeserver.
#[derive(Clone)]
pub struct ReportForm {
    pub room_id: String,
    pub event_id: String,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub reason: LineEdit,
    pub can_ignore: bool,
    pub also_ignore: bool,
    pub focus: usize,
    pub error: Option<String>,
}

/// Hand-written: room, event and user ids, names, and reasons stay out of logs.
impl std::fmt::Debug for ReportForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReportForm")
            .field("can_ignore", &self.can_ignore)
            .field("also_ignore", &self.also_ignore)
            .field("focus", &self.focus)
            .field("reason_bytes", &self.reason.as_str().len())
            .finish()
    }
}

impl ReportForm {
    pub const REASON: usize = 0;
    pub const REASON_MAX_BYTES: usize = 512;

    pub fn new(
        room_id: String,
        event_id: String,
        sender_id: Option<String>,
        sender_name: String,
        already_ignored: bool,
    ) -> Self {
        let can_ignore = sender_id.is_some() && !already_ignored;
        Self {
            room_id,
            event_id,
            sender_id,
            sender_name,
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            can_ignore,
            also_ignore: false,
            focus: 0,
            error: None,
        }
    }

    pub fn slots(&self) -> usize {
        if self.can_ignore { 3 } else { 2 }
    }

    pub fn toggle_slot(&self) -> Option<usize> {
        self.can_ignore.then_some(1)
    }

    pub fn submit_slot(&self) -> usize {
        if self.can_ignore { 2 } else { 1 }
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.slots() as isize;
        self.focus = (self.focus as isize + delta).rem_euclid(count) as usize;
    }

    pub fn flip_ignore(&mut self) {
        if self.can_ignore {
            self.also_ignore = !self.also_ignore;
        }
    }
}

/// Moderation confirmation prompt with an optional reason field.
#[derive(Clone, PartialEq, Eq)]
pub enum ReasonConfirmKind {
    Redact {
        room_id: String,
        item: crate::model::ItemRef,
        sender_name: String,
        preview: String,
        /// It is our own message, which needs no permission.
        own: bool,
    },
    Ban {
        room_id: String,
        user_id: String,
        user_name: String,
    },
    /// Remove a member from the room (the `/kick` command).
    Kick {
        room_id: String,
        user_id: String,
        user_name: String,
    },
    /// Let a banned user back in (the `/unban` command).
    Unban {
        room_id: String,
        user_id: String,
        user_name: String,
    },
}

/// Hand-written: which room, which message and whom stay out of logs.
impl std::fmt::Debug for ReasonConfirmKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Redact { .. } => "ReasonConfirmKind::Redact",
            Self::Ban { .. } => "ReasonConfirmKind::Ban",
            Self::Kick { .. } => "ReasonConfirmKind::Kick",
            Self::Unban { .. } => "ReasonConfirmKind::Unban",
        })
    }
}

#[derive(Clone)]
pub struct ReasonConfirmPopup {
    pub kind: ReasonConfirmKind,
    pub reason: LineEdit,
    /// Focus slot: `0` = reason input, `1` = confirm button, `2` = cancel button.
    pub focus: usize,
    /// Why it could not be done just now.
    pub error: Option<String>,
}

impl std::fmt::Debug for ReasonConfirmPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReasonConfirmPopup")
            .field("kind", &self.kind)
            .field("reason_bytes", &self.reason.as_str().len())
            .field("focus", &self.focus)
            .finish()
    }
}

impl ReasonConfirmPopup {
    pub const REASON: usize = 0;
    pub const CONFIRM: usize = 1;
    pub const CANCEL: usize = 2;
    pub const SLOTS: usize = 3;
    pub const REASON_MAX_BYTES: usize = 256;

    fn new(kind: ReasonConfirmKind) -> Self {
        Self {
            kind,
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            focus: Self::REASON,
            error: None,
        }
    }

    pub fn redact(
        room_id: String,
        item: crate::model::ItemRef,
        sender_name: String,
        preview: String,
        own: bool,
    ) -> Self {
        Self::new(ReasonConfirmKind::Redact {
            room_id,
            item,
            sender_name,
            preview,
            own,
        })
    }

    pub fn ban(room_id: String, user_id: String, user_name: String) -> Self {
        Self::new(ReasonConfirmKind::Ban {
            room_id,
            user_id,
            user_name,
        })
    }

    pub fn kick(room_id: String, user_id: String, user_name: String) -> Self {
        Self::new(ReasonConfirmKind::Kick {
            room_id,
            user_id,
            user_name,
        })
    }

    pub fn unban(room_id: String, user_id: String, user_name: String) -> Self {
        Self::new(ReasonConfirmKind::Unban {
            room_id,
            user_id,
            user_name,
        })
    }

    /// The same question with `reason` already filled in (typed after a command).
    pub fn with_reason(mut self, reason: &str) -> Self {
        self.reason.set(reason);
        self
    }

    pub fn step(&mut self, delta: isize) {
        self.focus = (self.focus as isize + delta).rem_euclid(Self::SLOTS as isize) as usize;
    }

    pub fn on_reason(&self) -> bool {
        self.focus == Self::REASON
    }

    pub fn on_submit(&self) -> bool {
        self.focus == Self::CONFIRM
    }

    pub fn on_cancel(&self) -> bool {
        self.focus == Self::CANCEL
    }

    pub fn focus_reason(&mut self) {
        self.focus = Self::REASON;
    }

    pub fn flip_button(&mut self) {
        self.focus = if self.focus == Self::CONFIRM {
            Self::CANCEL
        } else {
            Self::CONFIRM
        };
    }
}
