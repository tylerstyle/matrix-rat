//! What a login again does with the session it was for: a store is only ever used for the device it
//! was made for.

use super::Saved;

/// What a login again does with the session it was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relogin {
    /// The same account and device, with their record, stores and passphrase: they stay.
    Keep,
    /// Another device of the account: a new login, with new stores.
    Fresh,
    /// Another account: not used, and nothing here changes; its tokens go back
    /// ([`Relogin::ends`]).
    OtherAccount,
    /// The same device without its stores, their passphrase or its record: not used
    /// (new stores would give an old device new keys); its tokens go back.
    StoresGone,
    /// The saved session is another version's, damaged, or another session's: nothing
    /// is written over it; the tokens go back ([`Relogin::ends`]).
    NotKept,
}

impl Relogin {
    /// Whether the login again, for `target` and come back as `new` (account and device),
    /// is ended on the server when it is not used: its tokens go back, and its device goes
    /// with them. Never the device it was for, whose keys may well be here.
    pub(crate) fn ends(self, target: (&str, &str), new: (&str, &str)) -> bool {
        match self {
            // The one exception, on purpose: the keys of that device are gone, and it would
            // stay in the account's list with nobody to use it.
            Self::StoresGone => true,
            Self::Keep | Self::Fresh | Self::OtherAccount | Self::NotKept => {
                !crate::matrix::auth::renews(target, new)
            }
        }
    }
}

/// The one rule of every login again (by password or by the browser): `saved` is what
/// the storage holds now, `target` the account and device the login again was for,
/// `new` the ones the server confirmed, and `stores` whether the saved session's
/// stores and their passphrase are there. A store is only ever used for the device it
/// was made for.
pub(crate) fn relogin(
    saved: &Saved,
    target: (&str, &str),
    new: (&str, &str),
    stores: bool,
) -> Relogin {
    let same_device = new == target;
    match saved {
        Saved::OtherVersion | Saved::Damaged => Relogin::NotKept,
        Saved::Record(record) if (record.user.as_str(), record.device.as_str()) != target => {
            Relogin::NotKept
        }
        Saved::Record(_) | Saved::None if !crate::matrix::auth::same_account(target.0, new.0) => {
            Relogin::OtherAccount
        }
        Saved::Record(_) if same_device && stores => Relogin::Keep,
        Saved::Record(_) | Saved::None if same_device => Relogin::StoresGone,
        Saved::Record(_) | Saved::None => Relogin::Fresh,
    }
}

#[cfg(test)]
mod tests;
