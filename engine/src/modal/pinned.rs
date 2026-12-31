//! The window with the pinned messages of a room: the list, and which of them is
//! highlighted.
//!
//! Pinning, unpinning and going to one of them is in `app/moderation.rs`.

use crate::lists::Place;
use crate::rowguard::RowGuard;

/// Pop-up listing a room's pinned messages (`m.room.pinned_events`).
#[derive(Clone)]
pub struct PinnedPopup {
    pub room_id: String,
    pub room_name: String,
    pub items: Vec<crate::model::PinnedMessage>,
    pub loading: bool,
    /// Why they did not come, or beside a list, that it holds only the newest ones.
    pub error: Option<String>,
    pub can_pin: bool,
    /// Whether its highlighted row counts, `guard` says: see `Self::selected_item`.
    pub place: Place,
    pub guard: RowGuard,
}

/// Hand-written: which room, its name and the pinned messages stay out of logs.
impl std::fmt::Debug for PinnedPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedPopup")
            .field("items", &self.items.len())
            .field("loading", &self.loading)
            .field("can_pin", &self.can_pin)
            .finish()
    }
}

impl PinnedPopup {
    pub fn open(room_id: String, room_name: String, can_pin: bool) -> Self {
        Self {
            room_id,
            room_name,
            items: Vec::new(),
            loading: true,
            error: None,
            can_pin,
            place: Place::default(),
            guard: RowGuard::default(),
        }
    }

    /// The list as it is now: the highlight stays with its message, or goes with it.
    pub fn set_items(&mut self, items: Vec<crate::model::PinnedMessage>, error: Option<String>) {
        let ids = |items: &[crate::model::PinnedMessage]| -> Vec<String> {
            items.iter().map(|item| item.event_id.clone()).collect()
        };
        let (before, now) = (ids(&self.items), ids(&items));
        self.items = items;
        self.error = error;
        let selected = self.guard.changed(&before, &now, self.place.selected);
        self.place.select(selected);
        if std::mem::take(&mut self.loading) {
            self.guard.loaded();
        }
    }

    pub fn selected_item(&self) -> Option<&crate::model::PinnedMessage> {
        self.items.get(self.guard.highlighted(self.place.selected)?)
    }

    pub fn remove_event(&mut self, event_id: &str) {
        let mut items = self.items.clone();
        items.retain(|item| item.event_id != event_id);
        self.set_items(items, None);
    }

    /// The message in this row is highlighted.
    pub fn point_at(&mut self, row: usize) {
        if row < self.items.len() {
            self.place.selected = row;
            self.guard.chosen(row);
        }
    }
}
