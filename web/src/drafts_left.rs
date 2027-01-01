//! The drafts that the store had not confirmed as a page went, for the next page
//! (docs/developers/WEB-PHASE-2.md §2, "Storage"). What is in them, and what becomes of them, is the
//! engine's (`app/drafts/reload.rs`); here they are kept in `localStorage`, in which a page writes at
//! once, also as it goes. IndexedDB, where the store is, is done only later, and the page may be gone
//! by then.
//!
//! There is one place for them, as there is one login: only the page that has the login reads it,
//! writes it or takes something away. Whoever calls says whether this one has it. A page writes as it
//! goes. While it lives it writes only where there is something already that it has found: what waits
//! for the store then, until that is nothing.

use std::cell::{Cell, RefCell};

use matrix_rat_engine::engine::DRAFTS_LEFT_KEY;

use crate::storage::KeyValue;

/// What a page finds of them and leaves, over `localStorage`.
pub struct DraftsLeft<S> {
    store: S,
    /// Something is there that this page has found.
    there: Cell<bool>,
    /// The page has gone. Should it be shown again it only loads anew: what is there by then may be
    /// what a later page left.
    gone: Cell<bool>,
}

impl<S: KeyValue> DraftsLeft<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            there: Cell::new(false),
            gone: Cell::new(false),
        }
    }

    /// What the page before this one left.
    pub fn found(&self) -> Option<String> {
        let found = self.store.get(DRAFTS_LEFT_KEY).ok().flatten();
        self.there.set(found.is_some());
        found
    }

    /// The store has taken a part of what was found: `left` is what waits for it now
    /// (`App::take_what_still_waits`). `has_the_login`: no other page may have it by now.
    pub fn still_waits(&self, has_the_login: bool, left: &[String]) {
        if has_the_login && self.there.get() && !self.gone.get() {
            self.write(left);
        }
    }

    /// The page goes, and leaves what `app` says (`App::drafts_of_a_page_that_goes`): `None` if it
    /// has not come as far as to know of what is there. That stays also where the app is in the
    /// middle of something else, and cannot be asked.
    pub fn page_goes<A>(
        &self,
        has_the_login: bool,
        app: &RefCell<A>,
        left: impl FnOnce(&mut A) -> Option<Vec<String>>,
    ) {
        if self.gone.replace(true) || !has_the_login {
            return;
        }
        let left = app.try_borrow_mut().ok().and_then(|mut app| left(&mut app));
        if let Some(left) = left {
            self.write(&left);
        }
    }

    /// Nobody is logged in any more.
    pub fn forget(&self, has_the_login: bool) {
        if has_the_login && !self.gone.get() {
            self.write(&[]);
        }
    }

    /// Keeps the first of `left` for which there is room, and nothing if there is none. (The
    /// older ones go in any case: they would come back in the place of what the store has.)
    fn write(&self, left: &[String]) {
        let mut each = left.iter();
        let is_kept = each.any(|text| self.store.set(DRAFTS_LEFT_KEY, text).is_ok());
        if !is_kept {
            let _ = self.store.remove(DRAFTS_LEFT_KEY);
        }
        if !is_kept && !left.is_empty() {
            log_refused();
        }
        self.there.set(is_kept);
    }
}

#[cfg(target_family = "wasm")]
fn log_refused() {
    crate::dom::log_kind("no room for the drafts that are not stored yet");
}

#[cfg(not(target_family = "wasm"))]
fn log_refused() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{MemoryStore, Refused};
    use anyhow::Result;
    use std::rc::Rc;

    /// The browser's storage, which all pages share, with room for texts of so many bytes.
    #[derive(Clone)]
    struct Browser(Rc<MemoryStore>, usize);

    impl KeyValue for Browser {
        fn get(&self, name: &str) -> Result<Option<String>, Refused> {
            self.0.get(name)
        }
        fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
            match value.len() <= self.1 {
                true => self.0.set(name, value),
                false => Err(Refused),
            }
        }
        fn remove(&self, name: &str) -> Result<(), Refused> {
            self.0.remove(name)
        }
        fn names(&self) -> Result<Vec<String>, Refused> {
            self.0.names()
        }
    }

    impl Browser {
        fn new() -> Self {
            Self(Rc::default(), 100)
        }
        fn page(&self) -> DraftsLeft<Self> {
            DraftsLeft::new(self.clone())
        }
        fn kept(&self) -> Option<String> {
            self.get(DRAFTS_LEFT_KEY).unwrap()
        }
    }

    fn texts<const N: usize>(texts: [&str; N]) -> Vec<String> {
        texts.map(str::to_owned).into()
    }

    /// The page goes, and its app says `left`.
    fn goes(page: &DraftsLeft<Browser>, has_the_login: bool, left: Option<Vec<String>>) {
        page.page_goes(has_the_login, &RefCell::new(left), Option::take);
    }

    #[test]
    fn what_a_page_leaves_is_there_until_the_store_has_taken_it() {
        let browser = Browser::new();
        let page = browser.page();
        assert_eq!(page.found(), None);
        // (A page that lives writes nothing down.)
        page.still_waits(true, &texts(["a and b"]));
        assert_eq!(browser.kept(), None);
        goes(&page, true, Some(texts(["a and b", "b"])));
        assert_eq!(browser.kept().as_deref(), Some("a and b"));

        let page = browser.page();
        assert_eq!(page.found().as_deref(), Some("a and b"));
        page.still_waits(true, &texts(["b", "b"]));
        assert_eq!(browser.kept().as_deref(), Some("b"));
        page.still_waits(true, &[]);
        assert_eq!(browser.kept(), None);
        goes(&page, true, Some(Vec::new()));
        assert_eq!(browser.kept(), None);
    }

    /// Two quick reloads: the second page goes before its login.
    #[test]
    fn a_page_that_has_not_logged_in_leaves_what_it_found() {
        let browser = Browser::new();
        goes(&browser.page(), true, Some(texts(["a"])));
        let second = browser.page();
        assert!(second.found().is_some());
        goes(&second, true, None);
        assert_eq!(browser.kept().as_deref(), Some("a"));
    }

    /// The browser may end a page in the middle of anything that the app does, a frame that it draws
    /// for one. Nobody can ask the app then. The page has gone all the same.
    #[test]
    fn a_page_that_goes_while_the_app_is_busy_leaves_what_it_found_and_has_gone() {
        let browser = Browser::new();
        goes(&browser.page(), true, Some(texts(["a"])));
        let page = browser.page();
        assert!(page.found().is_some());
        let app = RefCell::new(Some(texts(["b"])));
        let in_use = app.borrow_mut();
        page.page_goes(true, &app, Option::take);
        drop(in_use);
        assert_eq!(browser.kept().as_deref(), Some("a"));

        browser.set(DRAFTS_LEFT_KEY, "of a later page").unwrap();
        page.still_waits(true, &[]);
        page.forget(true);
        page.page_goes(true, &app, Option::take);
        assert_eq!(browser.kept().as_deref(), Some("of a later page"));
    }

    /// A page waits in the back-forward cache while another tab takes its drafts in and leaves some
    /// of its own. Shown again it goes a second time, to load anew.
    #[test]
    fn a_page_that_is_shown_again_writes_nothing_over_what_a_later_one_left() {
        let browser = Browser::new();
        let first = browser.page();
        goes(&first, true, Some(texts(["a"])));
        let other = browser.page();
        assert_eq!(other.found().as_deref(), Some("a"));
        other.still_waits(true, &[]);
        goes(&other, true, Some(texts(["a and more"])));

        first.still_waits(true, &[]);
        first.forget(true);
        goes(&first, true, Some(texts(["a"])));
        assert_eq!(browser.kept().as_deref(), Some("a and more"));
    }

    /// The browser froze a page, and another tab has the login since. Nor does a page write or take
    /// away anything that has stopped.
    #[test]
    fn a_page_that_has_let_go_of_the_login_leaves_alone_what_is_there() {
        let browser = Browser::new();
        goes(&browser.page(), true, Some(texts(["a"])));
        let frozen = browser.page();
        assert!(frozen.found().is_some());
        goes(&browser.page(), true, Some(texts(["of the other"])));
        let is_untouched = || assert_eq!(browser.kept().as_deref(), Some("of the other"));
        frozen.still_waits(false, &texts(["a"]));
        is_untouched();
        frozen.still_waits(false, &[]);
        is_untouched();
        frozen.forget(false);
        is_untouched();
        goes(&frozen, false, Some(texts(["a"])));
        is_untouched();
    }

    #[test]
    fn without_room_for_all_drafts_the_open_one_is_kept_alone_or_none() {
        let long = "x".repeat(101);
        let browser = Browser::new();
        let page = browser.page();
        goes(&page, true, Some(texts([&long, "the open one"])));
        assert_eq!(browser.kept().as_deref(), Some("the open one"));
        // Nothing older stays in its place.
        goes(&browser.page(), true, Some(texts([&long])));
        assert_eq!(browser.kept(), None);
    }

    #[test]
    fn a_logout_takes_what_was_left() {
        let browser = Browser::new();
        goes(&browser.page(), true, Some(texts(["a"])));
        let page = browser.page();
        page.found();
        page.forget(true);
        assert_eq!(browser.kept(), None);
    }
}
