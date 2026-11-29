//! Where the browser's session keeps what it keeps: the page's `localStorage` (the
//! record, the passphrase, the client ids, and copies of a login by the browser under
//! way, by its state) and its `sessionStorage` (a login by the browser under way, this
//! tab only). Behind a small trait, so that what is read and
//! written there is tested natively over a map.

/// The browser refused to keep a value (storage full or turned off).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refused;

/// A store of text values by name.
pub(crate) trait Kv {
    /// The value, if there is one the browser lets us read.
    fn get(&self, name: &str) -> Option<String>;
    fn set(&self, name: &str, value: &str) -> Result<(), Refused>;
    /// Best effort: a value that cannot be removed cannot be read either.
    fn remove(&self, name: &str);
}

/// A [`Kv`] in memory, for the tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryKv {
    kept: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
}

#[cfg(test)]
impl Kv for MemoryKv {
    fn get(&self, name: &str) -> Option<String> {
        self.kept.borrow().get(name).cloned()
    }

    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        self.kept
            .borrow_mut()
            .insert(name.to_owned(), value.to_owned());
        Ok(())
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
    fn get(&self, name: &str) -> Option<String> {
        self.0.get_item(name).ok().flatten()
    }

    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        self.0.set_item(name, value).map_err(|_| Refused)
    }

    fn remove(&self, name: &str) {
        let _ = self.0.remove_item(name);
    }
}
