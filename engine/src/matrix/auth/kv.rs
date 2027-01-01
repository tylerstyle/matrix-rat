//! Where the browser's session keeps what it keeps: the page's `localStorage` (the
//! record, the passphrase, the client ids, and copies of a login by the browser under
//! way, by its state) and its `sessionStorage` (a login by the browser under way, this
//! tab only). Behind a small trait, so that what is read and
//! written there is tested natively over a map.

use crate::storage::DRAFTS_LEFT_KEY;

/// The browser refused to keep a value (storage full or turned off).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refused;

/// The browser would not let a value be read (its storage turned off or failing just
/// now): something may well be there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unreadable;

/// A store of text values by name.
pub(crate) trait Kv {
    /// The value, if there is one. What keeps the session (its record, the passphrase,
    /// the sessions set aside, the mark of their form) is read so, and an error taken
    /// as "something there that cannot be read", never as nothing: nothing would let
    /// the start delete its stores.
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable>;
    /// The value, if there is one the browser lets us read: an error reads as nothing.
    /// Only for what is safe to miss (a cached client id, a note, the last server).
    fn get(&self, name: &str) -> Option<String> {
        self.read(name).ok().flatten()
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused>;
    /// Best effort: a value that cannot be removed cannot be read either.
    fn remove(&self, name: &str);
}

/// Keeps something by `put`. Where there is no room for it, the drafts that a page left
/// ([`DRAFTS_LEFT_KEY`]) give way: what is kept here is the login, and without that nobody could have
/// them.
fn before_drafts(kv: &impl Kv, put: impl Fn() -> Result<(), Refused>) -> Result<(), Refused> {
    put().or_else(|Refused| {
        kv.remove(DRAFTS_LEFT_KEY);
        put()
    })
}

/// A [`Kv`] in memory, for the tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryKv {
    kept: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
    /// Names whose reading fails, as a failing browser's would.
    unreadable: std::cell::RefCell<std::collections::BTreeSet<String>>,
    /// How many bytes of values there is room for, if that is not all there are.
    room: std::cell::Cell<Option<usize>>,
}

#[cfg(test)]
impl MemoryKv {
    /// Reading `name` fails from now on.
    pub(crate) fn fail_reading(&self, name: &str) {
        self.unreadable.borrow_mut().insert(name.to_owned());
    }

    /// There is room for so many bytes of values.
    pub(crate) fn hold_at_most(&self, bytes: usize) {
        self.room.set(Some(bytes));
    }

    /// What is kept under `name`, even where reading it fails.
    pub(crate) fn peek(&self, name: &str) -> Option<String> {
        self.kept.borrow().get(name).cloned()
    }
}

#[cfg(test)]
impl Kv for MemoryKv {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        if self.unreadable.borrow().contains(name) {
            return Err(Unreadable);
        }
        Ok(self.kept.borrow().get(name).cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        before_drafts(self, || {
            let mut kept = self.kept.borrow_mut();
            let others = kept.iter().filter(|(other, _)| *other != name);
            let others: usize = others.map(|(_, value)| value.len()).sum();
            if self
                .room
                .get()
                .is_some_and(|room| others + value.len() > room)
            {
                return Err(Refused);
            }
            kept.insert(name.to_owned(), value.to_owned());
            Ok(())
        })
    }

    fn remove(&self, name: &str) {
        self.kept.borrow_mut().remove(name);
    }
}

/// The page's `localStorage` or `sessionStorage`.
#[cfg(target_family = "wasm")]
pub(crate) struct PageStorage(web_sys::Storage);

#[cfg(target_family = "wasm")]
impl PageStorage {
    /// `localStorage`, unless the browser refuses it. An empty one that cannot be
    /// written is none (an old private window's has no room at all, as the shell's
    /// `LocalStore::of_page` finds): no login is made that could not be kept.
    pub(crate) fn local() -> Option<Self> {
        let storage = web_sys::window()?.local_storage().ok()??;
        if storage.length().ok()? == 0 {
            let probe = "mr.probe";
            storage.set_item(probe, "").ok()?;
            storage.remove_item(probe).ok()?;
        }
        Some(Self(storage))
    }

    /// `sessionStorage`, unless the browser refuses it.
    pub(crate) fn session() -> Option<Self> {
        web_sys::window()?.session_storage().ok()?.map(Self)
    }
}

#[cfg(target_family = "wasm")]
impl Kv for PageStorage {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        self.0.get_item(name).map_err(|_| Unreadable)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        before_drafts(self, || self.0.set_item(name, value).map_err(|_| Refused))
    }

    fn remove(&self, name: &str) {
        let _ = self.0.remove_item(name);
    }
}
