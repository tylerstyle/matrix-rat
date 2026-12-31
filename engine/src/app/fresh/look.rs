//! How two apps are compared: [`fields!`] goes through the fields of a state, and [`Look`] notes
//! which of them differ.
//!
//! How a field is compared goes by its type: by its own fields ([`Fields`]), else by `==`, else by
//! its `Debug` text, else by the number of what it holds ([`Holds`]). A field of a type that has
//! none of these counts as different. A new state whose fields are to be seen one by one gets a
//! `fields!` line, here in `fields.rs` or, where its fields are private, in its own file.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use crate::modal::Modal;

/// What was found by comparing two apps.
#[derive(Default)]
pub(crate) struct Look {
    /// Where it looks now.
    at: Vec<&'static str>,
    /// The fields that differ, with their type.
    pub(super) differ: BTreeMap<String, &'static str>,
    /// The fields told apart only by the `Debug` text or the number of something that is
    /// there in the new app too: what that leaves out is not compared.
    pub(super) by_debug: BTreeMap<String, &'static str>,
    /// Every field, whatever was found.
    pub(super) all: BTreeSet<String>,
}

impl Look {
    fn path(&self) -> String {
        self.at.join(".")
    }

    pub(crate) fn field(&mut self, name: &'static str, look: impl FnOnce(&mut Self)) {
        self.at.push(name);
        look(self);
        self.at.pop();
    }

    fn differs<T>(&mut self, differs: bool) {
        self.all.insert(self.path());
        if differs {
            self.differ.insert(self.path(), std::any::type_name::<T>());
        }
    }
}

/// What holds things that have neither `==` nor `Debug`: how many there are.
pub(crate) trait Holds {
    fn count(&self) -> usize;
}

impl<T> Holds for Option<T> {
    fn count(&self) -> usize {
        usize::from(self.is_some())
    }
}

impl<T> Holds for Vec<T> {
    fn count(&self) -> usize {
        self.len()
    }
}

impl<K, V, S> Holds for std::collections::HashMap<K, V, S> {
    fn count(&self) -> usize {
        self.len()
    }
}

/// A state whose fields are looked at one by one ([`fields!`]).
pub(crate) trait Fields {
    fn look(&self, new: &Self, look: &mut Look);
}

/// How many there are, and then each.
impl<T: Fields> Fields for Vec<T> {
    fn look(&self, new: &Self, look: &mut Look) {
        look.differs::<Self>(self.len() != new.len());
        for (old, new) in self.iter().zip(new) {
            look.field("each", |look| old.look(new, look));
        }
    }
}

impl<T: Fields> Fields for Option<T> {
    fn look(&self, new: &Self, look: &mut Look) {
        look.differs::<Self>(self.is_some() != new.is_some());
        if let (Some(old), Some(new)) = (self, new) {
            old.look(new, look);
        }
    }
}

/// Mostly the number of something that is under way: whether there is one is told apart from
/// which it is.
impl Fields for Option<u64> {
    fn look(&self, new: &Self, look: &mut Look) {
        look.differs::<Self>(self.is_some() != new.is_some());
        if let (Some(old), Some(new)) = (self, new) {
            look.field("number", |look| look.differs::<u64>(old != new));
        }
    }
}

/// The login form is what a session leaves on the screen: its fields one by one.
impl Fields for Modal {
    fn look(&self, new: &Self, look: &mut Look) {
        match (self, new) {
            (Self::Login(old), Self::Login(new)) => {
                look.field("login", |look| old.look(new, look));
            }
            _ => (&&&Pair(self, new)).compare(look),
        }
    }
}

/// A field of the app and of the new one. The traits below are tried in their order, by the
/// number of `&` in front of it: the first that its type has is taken.
pub(crate) struct Pair<'a, T>(pub(crate) &'a T, pub(crate) &'a T);

pub(crate) trait ByFields {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait ByEq {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait ByDebug {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait ByCount {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait NotAtAll {
    fn compare(&self, look: &mut Look);
}

impl<T: Fields> ByFields for &&&&Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        self.0.look(self.1, look);
    }
}

impl<T: PartialEq> ByEq for &&&Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        look.differs::<T>(self.0 != self.1);
    }
}

impl<T: Debug> ByDebug for &&Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        let new = format!("{:?}", self.1);
        look.differs::<T>(format!("{:?}", self.0) != new);
        // Nothing hides in what is not there.
        if !["None", "[]", "{}"].contains(&new.as_str()) {
            look.by_debug
                .insert(look.path(), std::any::type_name::<T>());
        }
    }
}

impl<T: Holds> ByCount for &Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        let new = self.1.count();
        look.differs::<T>(self.0.count() != new);
        if new > 0 {
            look.by_debug
                .insert(look.path(), std::any::type_name::<T>());
        }
    }
}

impl<T> NotAtAll for Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        look.differs::<T>(true);
    }
}

/// Every field of a state, for [`Look`]. It stands where the fields can be seen: here, or in
/// the tests of the file the state is in.
macro_rules! fields {
    ($state:ident { $($(#[$cfg:meta])* $field:ident),+ $(,)? }) => {
        impl $crate::app::fresh::Fields for $state {
            fn look(&self, new: &Self, look: &mut $crate::app::fresh::Look) {
                #[allow(unused_imports, reason = "not every state has a field of each kind")]
                use $crate::app::fresh::{ByCount, ByDebug, ByEq, ByFields, NotAtAll, Pair};
                let Self { $($(#[$cfg])* $field),+ } = self;
                $(
                    $(#[$cfg])*
                    look.field(stringify!($field), |look| {
                        (&&&&&Pair($field, &new.$field)).compare(look);
                    });
                )+
            }
        }
    };
}
pub(crate) use fields;
