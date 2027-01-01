//! What the app keeps from one visit to the next, in the browser: the engine's
//! [`Storage`] over the page's `localStorage` (docs/developers/WEB-PHASE-2.md §2, "Storage").
//!
//! [`BrowserStorage`] is written over a small key-value trait, [`KeyValue`], so the same
//! code runs over `localStorage` in the page and over a map ([`MemoryStore`]) in the
//! native tests, with the cases `storage.rs` of the engine tests the files with. The map
//! also stands in for `localStorage` where the browser refuses it (storage turned off):
//! then nothing outlasts the page.
//!
//! The keys: `mr.config`, `mr.theme.<name>`, `mr.notes`, `mr.saved`; what is set aside
//! goes to `mr.aside.<key>.<label>`. (The drafts that a page leaves, `mr.pending_drafts`, are in
//! `drafts_left.rs`; the login's are the engine's.) The `mr.` prefix is not the test build's `mrw.`, so
//! the two never read each other's keys on the same origin. One profile per browser
//! profile: there is no `--profile` in the browser.

use std::cell::RefCell;
use std::collections::BTreeMap;

use anyhow::{Result, anyhow, bail};
use matrix_rat_engine::engine::{Aside, Config, Key, Listing, Removal, Storage};

/// A store of text by name, as `localStorage` is: each call can fail (the browser
/// refuses, its storage is full).
pub trait KeyValue {
    /// What is kept under `name`.
    fn get(&self, name: &str) -> Result<Option<String>, Refused>;
    /// Keeps `value` under `name` in place of what was there; a failure keeps the old.
    fn set(&self, name: &str, value: &str) -> Result<(), Refused>;
    /// Takes away what is under `name`; nothing there is fine.
    fn remove(&self, name: &str) -> Result<(), Refused>;
    /// Every name something is kept under.
    fn names(&self) -> Result<Vec<String>, Refused>;
}

/// The store said no: full, turned off, or not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused;

/// What is set aside under one label; beyond that nothing is set aside (as the files'
/// `ASIDE_MOST`).
pub const ASIDE_MOST: usize = 20;

/// Ours, of all that is kept on the page's origin.
#[cfg(target_family = "wasm")]
const PREFIX: &str = "mr.";
const THEMES: &str = "mr.theme.";
const ASIDES: &str = "mr.aside.";

/// The engine's storage over a [`KeyValue`].
pub struct BrowserStorage<S> {
    store: S,
}

impl<S: KeyValue> BrowserStorage<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    /// The store, for the tests to look at.
    #[cfg(test)]
    fn store(&self) -> &S {
        &self.store
    }
}

/// Where a key is kept.
fn name(key: &Key) -> String {
    match key {
        Key::Config => "mr.config".to_owned(),
        Key::Theme(theme) => format!("{THEMES}{theme}"),
        Key::Notes => "mr.notes".to_owned(),
        Key::Saved => "mr.saved".to_owned(),
        Key::RecentEmoji => "mr.recent_emoji".to_owned(),
    }
}

/// Where what is set aside for a key starts: `mr.aside.<key>.`, the label after it. A
/// theme's name may hold dots (`mine.v2`), so in here they are written as `%2E` (and `%`
/// as `%25`): the asides of the theme `mine` never start like those of `mine.v2`.
fn aside_prefix(key: &Key) -> String {
    let part = match key {
        Key::Config => "config".to_owned(),
        Key::Theme(theme) => format!("theme.{}", theme.replace('%', "%25").replace('.', "%2E")),
        Key::Notes => "notes".to_owned(),
        Key::Saved => "saved".to_owned(),
        Key::RecentEmoji => "recent_emoji".to_owned(),
    };
    format!("{ASIDES}{part}.")
}

/// The words for a refusal: the engine shows them in its note ("could not save …").
fn refused(_: Refused) -> anyhow::Error {
    anyhow!("the browser refused (its storage is full or turned off)")
}

impl<S: KeyValue> Storage for BrowserStorage<S> {
    fn read(&self, key: &Key) -> Result<Option<Vec<u8>>> {
        let value = self
            .store
            .get(&name(key))
            .map_err(|_| anyhow!("could not read the browser's storage"))?;
        Ok(value.map(String::into_bytes))
    }

    fn exists(&self, key: &Key) -> bool {
        matches!(self.store.get(&name(key)), Ok(Some(_)))
    }

    fn write(&self, key: &Key, bytes: &[u8]) -> Result<()> {
        // What the app keeps is text (TOML, JSON); `localStorage` keeps nothing else.
        let Ok(text) = std::str::from_utf8(bytes) else {
            bail!("the browser's storage keeps only text");
        };
        self.store.set(&name(key), text).map_err(refused)
    }

    fn remove(&self, key: &Key, what: Removal) -> Result<()> {
        self.store.remove(&name(key)).map_err(refused)?;
        match what {
            Removal::Value => Ok(()),
            Removal::All => {
                let prefix = aside_prefix(key);
                let names = self.store.names().map_err(refused)?;
                for aside in names.iter().filter(|found| found.starts_with(&prefix)) {
                    self.store.remove(aside).map_err(refused)?;
                }
                Ok(())
            }
        }
    }

    fn list(&self, of: Listing) -> Result<Vec<String>> {
        match of {
            Listing::Themes => Ok(self
                .store
                .names()
                .map_err(|_| anyhow!("could not read the browser's storage"))?
                .iter()
                .filter_map(|found| found.strip_prefix(THEMES))
                .map(str::to_owned)
                .collect()),
        }
    }

    fn set_aside(&self, key: &Key, label: &str, how: Aside) -> Result<()> {
        let from = name(key);
        let Some(value) = self.store.get(&from).map_err(refused)? else {
            bail!("nothing to set aside");
        };
        let prefix = aside_prefix(key);
        let names = self.store.names().map_err(refused)?;
        let Some(aside) = (0..ASIDE_MOST)
            .map(|n| match n {
                0 => format!("{prefix}{label}"),
                n => format!("{prefix}{label}.{n}"),
            })
            .find(|candidate| !names.contains(candidate))
        else {
            bail!("no name left to set it aside under");
        };
        self.store.set(&aside, &value).map_err(refused)?;
        match how {
            Aside::Move => self.store.remove(&from).map_err(refused),
            Aside::Copy => Ok(()),
        }
    }

    fn describe(&self, _key: &Key) -> String {
        "the browser's storage".to_owned()
    }
}

/// Said at start when the stored settings could not be read and were set aside.
pub const CONFIG_SET_ASIDE: &str =
    "Settings could not be read: they were set aside, and the defaults are used";
/// Said at start when they could not be read, nor set aside.
pub const CONFIG_UNREAD: &str = "Settings could not be read: the defaults are used";

/// The settings at start, and what the page says if they could not be read. Settings
/// that are not TOML are set aside (`mr.aside.config.damaged`), to be mended by hand,
/// and the defaults used: the next change saves anew, where it would fail on them each
/// time. (The terminal stops on such a file; a page that does not start could not be
/// mended here.) The demo (`demo`) changes nothing kept: it leaves them as they are.
pub fn load_config(storage: &dyn Storage, demo: bool) -> (Config, Option<&'static str>) {
    match Config::load_from(storage) {
        Ok(config) => (config, None),
        Err(_) => {
            let note = if !demo
                && storage
                    .set_aside(&Key::Config, "damaged", Aside::Move)
                    .is_ok()
            {
                CONFIG_SET_ASIDE
            } else {
                CONFIG_UNREAD
            };
            (Config::default(), Some(note))
        }
    }
}

/// A [`KeyValue`] in memory: the native tests' store, and the page's where the browser
/// refuses `localStorage`.
#[derive(Default)]
pub struct MemoryStore {
    kept: RefCell<BTreeMap<String, String>>,
}

impl KeyValue for MemoryStore {
    fn get(&self, name: &str) -> Result<Option<String>, Refused> {
        Ok(self.kept.borrow().get(name).cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        self.kept
            .borrow_mut()
            .insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    fn remove(&self, name: &str) -> Result<(), Refused> {
        self.kept.borrow_mut().remove(name);
        Ok(())
    }

    fn names(&self) -> Result<Vec<String>, Refused> {
        Ok(self.kept.borrow().keys().cloned().collect())
    }
}

/// The page's `localStorage`, only our own names (`mr.`) listed.
#[cfg(target_family = "wasm")]
#[derive(Clone)]
pub struct LocalStore(web_sys::Storage);

#[cfg(target_family = "wasm")]
impl LocalStore {
    /// The page's `localStorage`, unless the browser refuses it (turned off; some
    /// browsers' private windows).
    pub fn of_page() -> Option<Self> {
        let storage = web_sys::window()?.local_storage().ok()??;
        // A store that holds something is kept, even when it is full: what is there is
        // still read and removed, and a write that does not fit is a write error.
        if storage.length().ok()? > 0 {
            return Some(Self(storage));
        }
        // An empty store that cannot be written is no store (an old private window's
        // has no room at all): the app then keeps what it keeps in memory, and says
        // nothing is lost that was not lost anyway.
        let probe = "mr.probe";
        storage.set_item(probe, "").ok()?;
        storage.remove_item(probe).ok()?;
        Some(Self(storage))
    }
}

#[cfg(target_family = "wasm")]
impl KeyValue for LocalStore {
    fn get(&self, name: &str) -> Result<Option<String>, Refused> {
        self.0.get_item(name).map_err(|_| Refused)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        self.0.set_item(name, value).map_err(|_| Refused)
    }

    fn remove(&self, name: &str) -> Result<(), Refused> {
        self.0.remove_item(name).map_err(|_| Refused)
    }

    fn names(&self) -> Result<Vec<String>, Refused> {
        let count = self.0.length().map_err(|_| Refused)?;
        Ok((0..count)
            .filter_map(|index| self.0.key(index).ok().flatten())
            .filter(|found| found.starts_with(PREFIX))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage() -> BrowserStorage<MemoryStore> {
        BrowserStorage::new(MemoryStore::default())
    }

    /// Settings that are not TOML are set aside, not left to fail every change.
    #[test]
    fn settings_that_cannot_be_read_are_set_aside_and_the_next_change_saves() {
        let storage = storage();
        let (config, note) = load_config(&storage, false);
        assert_eq!((config.mouse, note), (Config::default().mouse, None));
        storage.write(&Key::Config, b"mouse = [ broken").unwrap();
        // The demo uses the defaults and leaves them where they are.
        let (config, note) = load_config(&storage, true);
        assert_eq!(note, Some(CONFIG_UNREAD));
        assert_eq!(config.mouse, Config::default().mouse);
        assert_eq!(names(&storage), ["mr.config"]);
        let (config, note) = load_config(&storage, false);
        assert_eq!(note, Some(CONFIG_SET_ASIDE));
        assert_eq!(config.mouse, Config::default().mouse);
        assert_eq!(names(&storage), ["mr.aside.config.damaged"]);
        assert_eq!(
            storage
                .store()
                .get("mr.aside.config.damaged")
                .unwrap()
                .as_deref(),
            Some("mouse = [ broken")
        );
        // Nothing left to fail on: what is saved next is read back.
        storage.write(&Key::Config, b"mouse = false\n").unwrap();
        let (config, note) = load_config(&storage, false);
        assert_eq!((config.mouse, note), (false, None));
    }

    fn names(storage: &BrowserStorage<impl KeyValue>) -> Vec<String> {
        storage.store().names().unwrap()
    }

    fn read_text(storage: &dyn Storage, key: &Key) -> Option<String> {
        storage
            .read(key)
            .unwrap()
            .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    /// The engine's contract for every storage (`storage.rs`,
    /// `keeps_by_key_and_sets_aside`), case by case.
    #[test]
    fn keeps_by_key_and_sets_aside_as_the_files_do() {
        let browser = storage();
        let storage: &dyn Storage = &browser;
        let keys = [
            Key::Config,
            Key::Theme("mine".into()),
            Key::Notes,
            Key::Saved,
        ];
        for key in &keys {
            assert_eq!(storage.read(key).unwrap(), None, "{key:?}");
            assert!(!storage.exists(key));
            // Nothing there to remove is fine.
            storage.remove(key, Removal::Value).unwrap();
            storage.write(key, b"first").unwrap();
            assert!(storage.exists(key));
            storage.write(key, b"second").unwrap();
            assert_eq!(storage.read(key).unwrap().as_deref(), Some(&b"second"[..]));
        }
        assert_eq!(storage.list(Listing::Themes).unwrap(), ["mine"]);
        assert_eq!(
            names(&browser),
            ["mr.config", "mr.notes", "mr.saved", "mr.theme.mine"]
        );

        // A copy leaves the value; a move takes it; neither goes over an earlier one.
        storage
            .set_aside(&Key::Saved, "before-repair", Aside::Copy)
            .unwrap();
        assert_eq!(read_text(storage, &Key::Saved).as_deref(), Some("second"));
        storage
            .set_aside(&Key::Saved, "damaged", Aside::Move)
            .unwrap();
        assert!(!storage.exists(&Key::Saved));
        assert!(
            storage
                .set_aside(&Key::Saved, "damaged", Aside::Move)
                .is_err()
        );
        for _ in 1..ASIDE_MOST {
            storage.write(&Key::Saved, b"again").unwrap();
            storage
                .set_aside(&Key::Saved, "damaged", Aside::Move)
                .unwrap();
        }
        // No name left: what could not be set aside stays where it is.
        storage.write(&Key::Saved, b"last").unwrap();
        assert!(
            storage
                .set_aside(&Key::Saved, "damaged", Aside::Move)
                .is_err()
        );
        assert!(storage.exists(&Key::Saved));
        let asides = names(&browser)
            .into_iter()
            .filter(|found| found.starts_with("mr.aside.saved."))
            .count();
        assert_eq!(asides, ASIDE_MOST + 1);

        // Removing a value takes that alone; removing all, what was set aside too.
        storage
            .remove(&Key::Theme("mine".into()), Removal::Value)
            .unwrap();
        assert!(storage.list(Listing::Themes).unwrap().is_empty());
        // A theme's name may hold a dot: it is listed, and removing all of a theme
        // whose name starts the same leaves it, and what was set aside for it.
        storage.write(&Key::Theme("mine".into()), b"third").unwrap();
        storage
            .write(&Key::Theme("mine.v2".into()), b"other")
            .unwrap();
        storage
            .set_aside(&Key::Theme("mine.v2".into()), "old", Aside::Copy)
            .unwrap();
        let mut themes = storage.list(Listing::Themes).unwrap();
        themes.sort();
        assert_eq!(themes, ["mine", "mine.v2"]);
        storage
            .remove(&Key::Theme("mine".into()), Removal::All)
            .unwrap();
        assert_eq!(storage.list(Listing::Themes).unwrap(), ["mine.v2"]);
        assert!(names(&browser).contains(&"mr.aside.theme.mine%2Ev2.old".to_owned()));
        storage
            .remove(&Key::Theme("mine.v2".into()), Removal::All)
            .unwrap();
        storage.remove(&Key::Saved, Removal::All).unwrap();
        storage.remove(&Key::Notes, Removal::All).unwrap();
        assert!(!storage.exists(&Key::Saved) && !storage.exists(&Key::Notes));
        assert!(storage.exists(&Key::Config));
        assert_eq!(read_text(storage, &Key::Config).as_deref(), Some("second"));
        assert_eq!(read_text(storage, &Key::Notes), None);
        // Nothing is left but the configuration, as with the files.
        assert_eq!(names(&browser), ["mr.config"]);
    }

    /// A store that refuses every write, as a full `localStorage` does.
    #[derive(Default)]
    struct Full(MemoryStore);

    impl KeyValue for Full {
        fn get(&self, name: &str) -> Result<Option<String>, Refused> {
            self.0.get(name)
        }

        fn set(&self, _name: &str, _value: &str) -> Result<(), Refused> {
            Err(Refused)
        }

        fn remove(&self, name: &str) -> Result<(), Refused> {
            self.0.remove(name)
        }

        fn names(&self) -> Result<Vec<String>, Refused> {
            self.0.names()
        }
    }

    #[test]
    fn a_full_storage_is_a_write_error_and_keeps_what_was_there() {
        let full = Full::default();
        full.0.set("mr.config", "mouse = true\n").unwrap();
        let storage = BrowserStorage::new(full);
        let err = storage.write(&Key::Config, b"mouse = false\n").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the browser refused (its storage is full or turned off)"
        );
        assert_eq!(
            read_text(&storage, &Key::Config).as_deref(),
            Some("mouse = true\n")
        );
        // Setting aside writes too.
        assert!(
            storage
                .set_aside(&Key::Config, "damaged", Aside::Move)
                .is_err()
        );
        assert!(storage.exists(&Key::Config));
    }

    #[test]
    fn only_text_is_kept_and_its_place_is_named_without_a_name() {
        let storage = storage();
        let err = storage.write(&Key::Notes, &[0xff, 0xfe]).unwrap_err();
        assert_eq!(err.to_string(), "the browser's storage keeps only text");
        assert!(!storage.exists(&Key::Notes));
        assert_eq!(
            storage.describe(&Key::Theme("secret-name".into())),
            "the browser's storage"
        );
        assert_eq!(storage.describe(&Key::Config), "the browser's storage");
    }

    #[test]
    fn the_names_are_ours_alone() {
        assert_eq!(name(&Key::Config), "mr.config");
        assert_eq!(name(&Key::Theme("a.b".into())), "mr.theme.a.b");
        assert_eq!(name(&Key::Notes), "mr.notes");
        assert_eq!(name(&Key::Saved), "mr.saved");
        assert_eq!(name(&Key::RecentEmoji), "mr.recent_emoji");
        assert_eq!(aside_prefix(&Key::Saved), "mr.aside.saved.");
        assert_eq!(aside_prefix(&Key::RecentEmoji), "mr.aside.recent_emoji.");
        assert_eq!(
            aside_prefix(&Key::Theme("50%.x".into())),
            "mr.aside.theme.50%25%2Ex."
        );
        // The test build's keys and the local crash note do not pollute themes.
        let storage = storage();
        storage.store().set("mrw.session", "x").unwrap();
        storage
            .store()
            .set(matrix_rat_engine::engine::crash::STORAGE_KEY, "note")
            .unwrap();
        assert!(storage.list(Listing::Themes).unwrap().is_empty());
    }
}
