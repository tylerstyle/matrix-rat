//! The rows of Room info: which kinds there are (`InfoRow`), which of them a room has right now,
//! and how one is found again when the list has changed (`RowId`). The list is made anew only when
//! something changed that it depends on (`RowsKey`).

use super::info::InfoPopup;
use super::subviews::RoomSetting;
use crate::matrix::RoomDetails;

/// A selectable row of the room info view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InfoRow {
    Favourite,
    LowPriority,
    Pinned,
    /// The room's pictures, videos and files (the gallery).
    Gallery,
    Notify,
    Name,
    Topic,
    Invite,
    OwnName,
    /// Pick a space to put this room into.
    AddToSpace,
    /// Take this room out of the space the room list is narrowed to.
    RemoveFromSpace,
    Leave,
    /// Index into the details' incoming knock request list.
    KnockRequest(usize),
    /// In a space: pick a room to put into it.
    AddChild,
    /// In a space: index into the details' list of its rooms.
    Child(usize),
    /// Index into the details' stable `m.room.image_pack` packs.
    ImagePack(usize),
    /// Collapsible `▸ Room settings` / `▾ Room settings` row right above `Members`.
    SettingsToggle,
    /// One setting row inside the expanded Room settings section.
    Setting(RoomSetting),
    /// Index into the details' member list.
    Member(usize),
}

impl InfoRow {
    /// Whether Enter on it only opens something, or closes it: nothing is changed by that alone,
    /// and no question is asked that a second Enter says yes to.
    pub(super) fn changes_nothing(self) -> bool {
        match self {
            InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Name
            | InfoRow::Topic
            | InfoRow::Invite
            | InfoRow::OwnName
            | InfoRow::AddToSpace
            | InfoRow::AddChild
            | InfoRow::Child(_)
            | InfoRow::SettingsToggle
            | InfoRow::Member(_) => true,
            InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Notify
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::KnockRequest(_)
            | InfoRow::ImagePack(_)
            // (Some of them open a page.)
            | InfoRow::Setting(_) => false,
        }
    }

    /// The label of the row's value while it is being typed (only the name, the own
    /// name and the topic are).
    pub fn edit_label(self) -> &'static str {
        match self {
            InfoRow::Name => "Name",
            InfoRow::OwnName => "Your name",
            InfoRow::Topic
            | InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Notify
            | InfoRow::Invite
            | InfoRow::AddToSpace
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::KnockRequest(_)
            | InfoRow::AddChild
            | InfoRow::Child(_)
            | InfoRow::ImagePack(_)
            | InfoRow::SettingsToggle
            | InfoRow::Setting(_)
            | InfoRow::Member(_) => "Topic",
        }
    }
}

/// What a row of the room info stands for, whatever its number is: the same one as before
/// where the list has changed.
#[derive(PartialEq, Eq, Hash)]
pub(super) enum RowId<'a> {
    Request(&'a str),
    Child(&'a str),
    ImagePack(&'a str),
    Member(&'a str),
    /// One of those there is only one of.
    Row(InfoRow),
}

impl<'a> RowId<'a> {
    pub(super) fn all(rows: &InfoRows, details: Option<&'a RoomDetails>) -> Vec<Self> {
        rows.iter().map(|row| Self::of(*row, details)).collect()
    }

    fn of(row: InfoRow, details: Option<&'a RoomDetails>) -> Self {
        let named = match row {
            InfoRow::KnockRequest(index) => details
                .and_then(|details| details.knock_requests.get(index))
                .map(|req| Self::Request(&req.user_id)),
            InfoRow::Child(index) => details
                .and_then(|details| details.space.as_ref()?.children.get(index))
                .map(|child| Self::Child(&child.room_id)),
            InfoRow::ImagePack(index) => details
                .and_then(|details| details.image_packs.get(index))
                .map(|pack| Self::ImagePack(&pack.state_key)),
            InfoRow::Member(index) => details
                .and_then(|details| details.members.get(index))
                .map(|member| Self::Member(&member.user_id)),
            InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Notify
            | InfoRow::Name
            | InfoRow::Topic
            | InfoRow::Invite
            | InfoRow::OwnName
            | InfoRow::AddToSpace
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::AddChild
            | InfoRow::SettingsToggle
            | InfoRow::Setting(_) => None,
        };
        named.unwrap_or(Self::Row(row))
    }
}

/// The rows the room-info popup can move through, shared so drawing does not copy them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoRows(std::sync::Arc<[InfoRow]>);

impl std::ops::Deref for InfoRows {
    type Target = [InfoRow];

    fn deref(&self) -> &[InfoRow] {
        &self.0
    }
}

impl<const N: usize> PartialEq<[InfoRow; N]> for InfoRows {
    fn eq(&self, other: &[InfoRow; N]) -> bool {
        &*self.0 == other.as_slice()
    }
}

impl<const N: usize> PartialEq<&[InfoRow; N]> for InfoRows {
    fn eq(&self, other: &&[InfoRow; N]) -> bool {
        &*self.0 == other.as_slice()
    }
}

impl PartialEq<[InfoRow]> for InfoRows {
    fn eq(&self, other: &[InfoRow]) -> bool {
        &*self.0 == other
    }
}

impl PartialEq<&[InfoRow]> for InfoRows {
    fn eq(&self, other: &&[InfoRow]) -> bool {
        &*self.0 == *other
    }
}

impl PartialEq<Vec<InfoRow>> for InfoRows {
    fn eq(&self, other: &Vec<InfoRow>) -> bool {
        &*self.0 == other.as_slice()
    }
}

pub struct InfoRowsIter {
    rows: std::sync::Arc<[InfoRow]>,
    index: usize,
}

impl Iterator for InfoRowsIter {
    type Item = InfoRow;

    fn next(&mut self) -> Option<InfoRow> {
        let item = self.rows.get(self.index).copied()?;
        self.index += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.rows.len().saturating_sub(self.index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for InfoRowsIter {}

impl IntoIterator for InfoRows {
    type Item = InfoRow;
    type IntoIter = InfoRowsIter;

    fn into_iter(self) -> Self::IntoIter {
        InfoRowsIter {
            rows: self.0,
            index: 0,
        }
    }
}

#[derive(Clone)]
struct RowsKey {
    pending: bool,
    space: bool,
    can_add_to_space: bool,
    in_space: bool,
    settings_open: bool,
    filter: String,
    details_rev: u64,
    details_present: bool,
    notify: bool,
    can_rename: bool,
    can_set_topic: bool,
    can_invite: bool,
    knocks: usize,
    children: Option<usize>,
    image_packs: usize,
    members_ptr: usize,
    members_len: usize,
}

impl RowsKey {
    fn from_popup(popup: &InfoPopup) -> Self {
        let (
            details_present,
            notify,
            can_rename,
            can_set_topic,
            can_invite,
            knocks,
            children,
            image_packs,
            members_ptr,
            members_len,
        ) = match &popup.details {
            Some(d) => (
                true,
                d.notify.is_some(),
                d.can_rename,
                d.can_set_topic,
                d.can_invite,
                d.knock_requests.len(),
                d.space.as_ref().map(|s| s.children.len()),
                d.image_packs.len(),
                d.members.as_ptr() as usize,
                d.members.len(),
            ),
            None => (false, false, false, false, false, 0, None, 0, 0, 0),
        };
        Self {
            pending: popup.pending(),
            space: popup.space,
            can_add_to_space: popup.can_add_to_space,
            in_space: popup.in_space.is_some(),
            settings_open: popup.settings_open,
            filter: popup.filter.as_str().to_owned(),
            details_rev: popup.details_rev,
            details_present,
            notify,
            can_rename,
            can_set_topic,
            can_invite,
            knocks,
            children,
            image_packs,
            members_ptr,
            members_len,
        }
    }

    fn matches(&self, popup: &InfoPopup) -> bool {
        if self.pending != popup.pending()
            || self.space != popup.space
            || self.can_add_to_space != popup.can_add_to_space
            || self.in_space != popup.in_space.is_some()
            || self.settings_open != popup.settings_open
            || self.details_rev != popup.details_rev
            || self.filter != popup.filter.as_str()
        {
            return false;
        }
        match &popup.details {
            Some(d) => {
                self.details_present
                    && self.notify == d.notify.is_some()
                    && self.can_rename == d.can_rename
                    && self.can_set_topic == d.can_set_topic
                    && self.can_invite == d.can_invite
                    && self.knocks == d.knock_requests.len()
                    && self.children == d.space.as_ref().map(|s| s.children.len())
                    && self.image_packs == d.image_packs.len()
                    && self.members_ptr == d.members.as_ptr() as usize
                    && self.members_len == d.members.len()
            }
            None => !self.details_present,
        }
    }
}

#[derive(Clone)]
pub(super) struct CachedRows {
    key: RowsKey,
    rows: InfoRows,
    builds: u64,
}

impl InfoPopup {
    /// The selectable rows, top to bottom: what can be done, then the members that
    /// pass the filter. Rebuilt only when one of those inputs changes.
    pub fn rows(&self) -> InfoRows {
        let mut slot = self.rows_cache.borrow_mut();
        if let Some(cached) = slot.as_ref()
            && cached.key.matches(self)
        {
            return cached.rows.clone();
        }
        let builds = slot.as_ref().map_or(0, |cached| cached.builds) + 1;
        let rows = InfoRows(self.compute_rows().into());
        *slot = Some(CachedRows {
            key: RowsKey::from_popup(self),
            rows: rows.clone(),
            builds,
        });
        rows
    }

    #[cfg(test)]
    pub(crate) fn rows_build_count(&self) -> u64 {
        self.rows_cache
            .borrow()
            .as_ref()
            .map_or(0, |cached| cached.builds)
    }

    fn compute_rows(&self) -> Vec<InfoRow> {
        let mut rows = Vec::new();
        if !self.pending() {
            // A space is not in the room list and has no messages of its own.
            if !self.space {
                rows.push(InfoRow::Favourite);
                rows.push(InfoRow::LowPriority);
                rows.push(InfoRow::Pinned);
                rows.push(InfoRow::Gallery);
            }
            if let Some(details) = &self.details {
                if details.notify.is_some() && !self.space {
                    rows.push(InfoRow::Notify);
                }
                if details.can_rename {
                    rows.push(InfoRow::Name);
                }
                if details.can_set_topic {
                    rows.push(InfoRow::Topic);
                }
                if details.can_invite {
                    rows.push(InfoRow::Invite);
                }
                if !self.space {
                    rows.push(InfoRow::OwnName);
                }
            }
            if self.can_add_to_space {
                rows.push(InfoRow::AddToSpace);
            }
            if self.in_space.is_some() {
                rows.push(InfoRow::RemoveFromSpace);
            }
        }
        rows.push(InfoRow::Leave);
        if !self.pending()
            && let Some(details) = &self.details
        {
            rows.extend((0..details.knock_requests.len()).map(InfoRow::KnockRequest));
            if let Some(space) = &details.space {
                rows.push(InfoRow::AddChild);
                rows.extend((0..space.children.len()).map(InfoRow::Child));
            }
            rows.extend((0..details.image_packs.len()).map(InfoRow::ImagePack));
            rows.push(InfoRow::SettingsToggle);
            if self.settings_open {
                rows.extend(self.settings().into_iter().map(InfoRow::Setting));
            }
        }
        if let Some(details) = &self.details {
            let wanted = self.looks_for();
            if wanted.is_empty() {
                rows.extend((0..details.members.len()).map(InfoRow::Member));
            } else {
                let needle = wanted.to_lowercase();
                let mut lower_buf = String::new();
                let mut matches_needle = |s: &str| {
                    lower_buf.clear();
                    if s.is_ascii() {
                        lower_buf.push_str(s);
                        lower_buf.make_ascii_lowercase();
                    } else {
                        lower_buf.push_str(&s.to_lowercase());
                    }
                    lower_buf.contains(&needle)
                };
                for (index, member) in details.members.iter().enumerate() {
                    if matches_needle(&member.name) || matches_needle(&member.user_id) {
                        rows.push(InfoRow::Member(index));
                    }
                }
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests;
