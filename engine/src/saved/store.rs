//! The list of the saved messages and the file it is kept in ([`SavedStore`]).
//!
//! The file may be damaged, another account's, or of a newer version: the app starts in each case,
//! with an empty list. What may still be of use is put aside or left as it is, and is not written
//! over ([`LoadProblem`]). An entry that makes no sense costs only itself.
//!
//! A reminder that is due is announced once, and stays due until the user goes to the message or
//! changes it.

use std::collections::HashSet;

use serde::Serialize;

use super::{MAX_SAVED, Reminder, SavedItem};
use crate::storage::{Aside, Key, Storage};

const VERSION: u64 = 1;

/// What the file looks like.
#[derive(Serialize)]
struct FileOut<'a> {
    version: u64,
    /// The account whose list this is: another account of the same profile must
    /// not see it.
    owner: &'a str,
    items: &'a [SavedItem],
}

/// What went wrong while the file was read. The app starts in every case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadProblem {
    /// The file could not be read at all, or is not a list of ours. It was put aside
    /// (if `kept`), and the list starts empty.
    Damaged { kept: bool },
    /// The file is the list of another account (or names none). It was put aside
    /// (if `kept`), and the list starts empty.
    OtherAccount { kept: bool },
    /// A later version of the app wrote the file. It stays as it is; the list is
    /// empty and takes nothing.
    Newer,
    /// This many entries made no sense and were left out.
    Skipped(usize),
}

impl LoadProblem {
    /// For the user.
    pub fn message(self) -> String {
        match self {
            Self::Damaged { kept: true } => format!(
                "The saved messages file was damaged: the list starts empty (the old file is kept as {DAMAGED_NAME})"
            ),
            Self::Damaged { kept: false } => {
                "The saved messages file could not be read: nothing can be saved".to_owned()
            }
            Self::OtherAccount { kept: true } => format!(
                "The saved messages file is another account's: the list starts empty (the old file is kept as {OTHER_NAME})"
            ),
            Self::OtherAccount { kept: false } => {
                "The saved messages file is another account's: nothing can be saved".to_owned()
            }
            Self::Newer => {
                "The saved messages were written by a newer matrix-rat: they are not shown, and nothing can be saved"
                    .to_owned()
            }
            Self::Skipped(1) => "One saved message could not be read and was left out".to_owned(),
            Self::Skipped(count) => {
                format!("{count} saved messages could not be read and were left out")
            }
        }
    }
}
const DAMAGED_NAME: &str = "saved.json.damaged";
/// The list of another account, put aside.
const OTHER_NAME: &str = "saved.json.other-account";
/// What the list is set aside as (see [`Storage::set_aside`]): on this system the
/// file next to it named `saved.json.<label>`, as the names above have it.
const DAMAGED_LABEL: &str = "damaged";
const OTHER_LABEL: &str = "other-account";
/// The file as it was before a write that drops entries which could not be read.
const BEFORE_LABEL: &str = "before-repair";

/// Why a message was not saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The list is full.
    Full,
    /// The file is not ours to change (see [`LoadProblem`]).
    Locked,
}

impl Refused {
    pub fn message(self) -> String {
        match self {
            Self::Full => {
                format!("The saved list is full ({MAX_SAVED} messages): remove some first")
            }
            Self::Locked => {
                "Nothing can be saved: the saved messages file is not this matrix-rat's to change"
                    .to_owned()
            }
        }
    }
}

/// The saved messages, newest saved first.
#[derive(Default)]
pub struct SavedStore {
    items: Vec<SavedItem>,
    /// The list was read from the storage, and is written back there; not for the
    /// demo and in tests, which keep it in memory.
    stored: bool,
    /// The account the list belongs to, written into the file.
    owner: String,
    /// The file is there and not ours to replace: nothing is taken, nothing written.
    locked: bool,
    /// Entries of the file were left out: before the first write, which drops them
    /// for good, the file is copied.
    copy_first: bool,
    /// Due reminders the user was told about in this run (or that were due already
    /// when it started): `(room, event)`.
    announced: HashSet<(String, String)>,
    /// The earliest reminder that is neither due nor announced, so that the check a
    /// few times a second is one comparison.
    next_due: Option<i64>,
    /// Bumped with every change, for what is drawn from the list.
    pub rev: u64,
}

/// Hand-written: the entries name rooms and messages, the path the user's home.
impl std::fmt::Debug for SavedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedStore")
            .field("items", &self.items.len())
            .field("stored", &self.stored)
            .field("locked", &self.locked)
            .field("announced", &self.announced.len())
            .finish_non_exhaustive()
    }
}

impl SavedStore {
    /// Reads the list of the account `owner` from `file`. A missing file is an empty
    /// list; a damaged one, and the list of another account, is put aside and the
    /// list starts empty; one of a newer version stays untouched; entries that make
    /// no sense are left out. Reminders that are due at `now` count as told: they
    /// came due while the app was not running, and are shown as due without a
    /// notification each.
    pub fn load(storage: &dyn Storage, owner: &str, now: i64) -> (Self, Option<LoadProblem>) {
        // Moved out of the way, so that the next write does not destroy what a
        // person might still repair. True if it was moved.
        let put_aside = |label| storage.set_aside(&Key::Saved, label, Aside::Move).is_ok();
        let damaged = || LoadProblem::Damaged {
            kept: put_aside(DAMAGED_LABEL),
        };
        let (items, problem) = match crate::storage::read_text(storage, &Key::Saved) {
            Ok(None) => (Vec::new(), None),
            Ok(Some(text)) => match parse(&text, owner) {
                Parsed::Items(items, 0) => (items, None),
                Parsed::Items(items, skipped) => (items, Some(LoadProblem::Skipped(skipped))),
                Parsed::NotOurs => (Vec::new(), Some(damaged())),
                Parsed::OtherAccount => {
                    let kept = put_aside(OTHER_LABEL);
                    (Vec::new(), Some(LoadProblem::OtherAccount { kept }))
                }
                Parsed::Newer => (Vec::new(), Some(LoadProblem::Newer)),
            },
            Err(_) => (Vec::new(), Some(damaged())),
        };
        let mut store = Self {
            items,
            stored: true,
            owner: owner.to_owned(),
            // What could not be moved out of the way is not written over.
            locked: matches!(
                problem,
                Some(
                    LoadProblem::Newer
                        | LoadProblem::Damaged { kept: false }
                        | LoadProblem::OtherAccount { kept: false }
                )
            ),
            copy_first: matches!(problem, Some(LoadProblem::Skipped(_))),
            ..Self::default()
        };
        store.announced = store
            .items
            .iter()
            .filter(|item| matches!(item.reminder(now), Reminder::Due(_)))
            .map(|item| (item.room_id.clone(), item.event_id.clone()))
            .collect();
        store.plan();
        (store, problem)
    }

    /// How many messages of the account `owner` the storage has, as long as its list is not loaded.
    /// (Whatever else is there stays where it is.)
    pub fn kept_of(storage: &dyn Storage, owner: &str) -> usize {
        match crate::storage::read_text(storage, &Key::Saved) {
            Ok(Some(text)) => match parse(&text, owner) {
                Parsed::Items(items, _) => items.len(),
                Parsed::NotOurs | Parsed::OtherAccount | Parsed::Newer => 0,
            },
            Ok(None) | Err(_) => 0,
        }
    }

    pub fn items(&self) -> &[SavedItem] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn get(&self, room_id: &str, event_id: &str) -> Option<&SavedItem> {
        self.items.iter().find(|item| item.is(room_id, event_id))
    }

    pub fn contains(&self, room_id: &str, event_id: &str) -> bool {
        self.get(room_id, event_id).is_some()
    }

    /// The event ids saved in that room.
    pub fn in_room<'a>(&'a self, room_id: &'a str) -> impl Iterator<Item = &'a str> {
        self.items
            .iter()
            .filter(move |item| item.room_id == room_id)
            .map(|item| item.event_id.as_str())
    }

    /// Why nothing more can be saved, if so.
    pub fn refuses(&self) -> Option<Refused> {
        if self.locked {
            Some(Refused::Locked)
        } else if self.items.len() >= MAX_SAVED {
            Some(Refused::Full)
        } else {
            None
        }
    }

    /// Saves a message, at the top. One that is saved already stays as it is.
    pub fn add(&mut self, item: SavedItem) -> Result<(), Refused> {
        if self.contains(&item.room_id, &item.event_id) {
            return Ok(());
        }
        if let Some(why) = self.refuses() {
            return Err(why);
        }
        self.items.insert(0, item);
        self.changed();
        Ok(())
    }

    /// True if it was there.
    pub fn remove(&mut self, room_id: &str, event_id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| !item.is(room_id, event_id));
        self.announced
            .remove(&(room_id.to_owned(), event_id.to_owned()));
        let removed = self.items.len() != before;
        if removed {
            self.changed();
        }
        removed
    }

    /// Sets the reminder of a saved message, or takes it away. A new time starts
    /// afresh: it will be announced, and is not done.
    pub fn set_reminder(&mut self, room_id: &str, event_id: &str, at: Option<i64>) -> bool {
        let Some(item) = self
            .items
            .iter_mut()
            .find(|item| item.is(room_id, event_id))
        else {
            return false;
        };
        item.remind_at = at;
        item.done = false;
        self.announced
            .remove(&(room_id.to_owned(), event_id.to_owned()));
        self.changed();
        true
    }

    /// The user went to the message: a reminder that was due is done.
    pub fn visited(&mut self, room_id: &str, event_id: &str, now: i64) -> bool {
        let Some(item) = self
            .items
            .iter_mut()
            .find(|item| item.is(room_id, event_id))
        else {
            return false;
        };
        if !matches!(item.reminder(now), Reminder::Due(_)) {
            return false;
        }
        item.done = true;
        self.changed();
        true
    }

    /// The reminders that came due since the last look, each given once.
    pub fn take_newly_due(&mut self, now: i64) -> Vec<SavedItem> {
        if self.next_due.is_none_or(|at| at > now) {
            return Vec::new();
        }
        let due: Vec<SavedItem> = self
            .items
            .iter()
            .filter(|item| matches!(item.reminder(now), Reminder::Due(_)))
            .filter(|item| !self.is_announced(item))
            .cloned()
            .collect();
        for item in &due {
            self.announced
                .insert((item.room_id.clone(), item.event_id.clone()));
        }
        self.plan();
        // What is shown as waiting shows as due now.
        self.rev += 1;
        due
    }

    /// The due reminders, in the list's order.
    pub fn due(&self, now: i64) -> impl Iterator<Item = &SavedItem> {
        self.items
            .iter()
            .filter(move |item| matches!(item.reminder(now), Reminder::Due(_)))
    }

    fn is_announced(&self, item: &SavedItem) -> bool {
        // Two short strings cloned for the few reminders that are due.
        self.announced
            .contains(&(item.room_id.clone(), item.event_id.clone()))
    }

    fn changed(&mut self) {
        self.rev += 1;
        self.plan();
    }

    fn plan(&mut self) {
        self.next_due = self
            .items
            .iter()
            .filter(|item| !item.done && !self.is_announced(item))
            .filter_map(|item| item.remind_at)
            .min();
    }

    /// Writes the list to `storage`, where it is replaced in one step and readable by
    /// the user only. A list not read from there (the demo's) is not written, and a
    /// file that is not ours to change is left alone.
    pub fn write(&mut self, storage: &dyn Storage) -> anyhow::Result<()> {
        if !self.stored || self.locked {
            return Ok(());
        }
        if self.copy_first {
            // Once: what a person might still repair by hand is kept. Without the
            // copy the entries are not dropped either.
            storage.set_aside(&Key::Saved, BEFORE_LABEL, Aside::Copy)?;
            self.copy_first = false;
        }
        let out = FileOut {
            version: VERSION,
            owner: &self.owner,
            items: &self.items,
        };
        let text = serde_json::to_string_pretty(&out).map_err(std::io::Error::other)?;
        storage.write(&Key::Saved, text.as_bytes())
    }
}

/// What the file's text is.
enum Parsed {
    /// The entries, and how many were left out.
    Items(Vec<SavedItem>, usize),
    /// Not a list of ours at all.
    NotOurs,
    /// A list, of another account or of none.
    OtherAccount,
    /// A list in a form this version does not know.
    Newer,
}

/// Reads the file's text as the list of `owner`. Each entry is read on its own, so
/// that one bad entry costs only itself.
fn parse(text: &str, owner: &str) -> Parsed {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Parsed::NotOurs;
    };
    let Some(version) = value.get("version").and_then(serde_json::Value::as_u64) else {
        return Parsed::NotOurs;
    };
    if version == 0 {
        return Parsed::NotOurs;
    }
    // Before anything else of it is believed: its fields may mean something else.
    if version > VERSION {
        return Parsed::Newer;
    }
    let Some(entries) = value.get("items").and_then(serde_json::Value::as_array) else {
        return Parsed::NotOurs;
    };
    if value.get("owner").and_then(serde_json::Value::as_str) != Some(owner) {
        return Parsed::OtherAccount;
    }
    let mut items: Vec<SavedItem> = Vec::new();
    let mut skipped = 0;
    for entry in entries {
        match serde_json::from_value::<SavedItem>(entry.clone()) {
            Ok(item)
                if item.plausible()
                    && items.len() < MAX_SAVED
                    && !items
                        .iter()
                        .any(|known| known.is(&item.room_id, &item.event_id)) =>
            {
                items.push(item);
            }
            _ => skipped += 1,
        }
    }
    Parsed::Items(items, skipped)
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(SavedStore {
    items,
    stored,
    owner,
    locked,
    copy_first,
    announced,
    next_due,
    rev,
});

#[cfg(test)]
mod tests;
