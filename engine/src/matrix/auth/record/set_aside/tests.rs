use super::{
    NotSetAside, PREVIOUS, PREVIOUS_MOST, previous_keys, previous_of, remove_previous, set_aside,
    unset_aside,
};
use crate::matrix::auth::kv::{Kv, MemoryKv, Refused, Unreadable};
use crate::matrix::auth::record::databases::{stores_kept, unused_databases};
use crate::matrix::auth::record::tests::{OTHER, STORE, oauth_record, read_back};
use crate::matrix::auth::record::{PASSPHRASE, RECORD, Saved, parse, remove, write_new};

/// A store's databases, as the browser lists them.
fn databases_of(store: &str) -> Vec<String> {
    vec![
        store.to_owned(),
        format!("{store}::matrix-sdk-crypto"),
        format!("{store}::event-cache"),
    ]
}

/// A new login over a saved session that could not be opened (another version's, a
/// damaged one, or one whose stores would not open) sets it aside with its
/// passphrase: the next start deletes none of its stores, and logging out does.
#[test]
fn a_new_login_over_a_saved_session_keeps_it_and_its_stores_until_a_logout() {
    let mut names = databases_of(STORE);
    names.extend(databases_of(OTHER));
    for (saved, ours) in [
        (
            r#"{"version":99,"store":"mr-00112233445566778899aabb"}"#.to_owned(),
            false,
        ),
        ("not json".to_owned(), false),
        (serde_json::to_string(&oauth_record()).unwrap(), true),
    ] {
        let local = MemoryKv::default();
        local.set(RECORD, &saved).unwrap();
        local.set(PASSPHRASE, "old-passphrase").unwrap();
        // The new login: the old one set aside, then its own record written.
        let now = Some(1_800_000_000);
        assert_eq!(set_aside(&local, now), Ok(Some(1)));
        let mut new = oauth_record();
        new.store = OTHER.to_owned();
        new.device = "DEVICEB".to_owned();
        write_new(&local, &new, "new-passphrase").unwrap();
        assert_eq!(read_back(&local).store, OTHER);
        let (record, passphrase) = previous_keys(1);
        // A record of ours goes without its tokens, dated; anything else as it was.
        let aside = if ours {
            let mut stripped = oauth_record();
            stripped.tokens = None;
            stripped.set_aside_at = now;
            serde_json::to_string(&stripped).unwrap()
        } else {
            saved.clone()
        };
        assert_eq!(local.get(&record).as_deref(), Some(aside.as_str()));
        assert_eq!(local.get(&passphrase).as_deref(), Some("old-passphrase"));
        // The next start deletes nothing of the old stores.
        let unused = match stores_kept(&local) {
            Some(keep) => unused_databases(&names, &keep),
            None => Vec::new(),
        };
        assert!(unused.is_empty(), "{unused:?}");
        // A second new login takes the next place.
        assert_eq!(set_aside(&local, None), Ok(Some(2)));
        assert_eq!(
            previous_of(&local, "@alice:example.org").len(),
            if ours { 2 } else { 1 }
        );
        // Logging out as alice discards hers: the next start deletes their stores.
        // One whose account is not known stays, and with it every store.
        remove(&local);
        remove_previous(&local, Some("@alice:example.org"));
        let (first, _) = previous_keys(1);
        let (second, _) = previous_keys(2);
        assert_eq!(local.get(&second), None);
        if ours {
            assert_eq!(local.get(&first), None);
            assert_eq!(stores_kept(&local), Some(Vec::new()));
            assert_eq!(unused_databases(&names, &[]), names);
        } else {
            assert_eq!(local.get(&first).as_deref(), Some(saved.as_str()));
            assert_eq!(stores_kept(&local), None);
        }
    }
}

/// A logout keeps the sessions set aside of other accounts, with their passphrases
/// and stores; without an account it keeps them all.
#[test]
fn a_logout_keeps_the_sessions_set_aside_of_other_accounts() {
    let local = MemoryKv::default();
    let mut bobs = oauth_record();
    bobs.user = "@bob:example.org".to_owned();
    bobs.store = OTHER.to_owned();
    bobs.write(&local).unwrap();
    local.set(PASSPHRASE, "bobs-passphrase").unwrap();
    assert_eq!(set_aside(&local, None), Ok(Some(1)));
    // Alice logs in over it, then again (her first session set aside too).
    write_new(&local, &oauth_record(), "alices-passphrase").unwrap();
    assert_eq!(set_aside(&local, None), Ok(Some(2)));
    write_new(&local, &oauth_record(), "alices-second").unwrap();
    assert_eq!(previous_of(&local, "@alice:example.org"), [2]);
    assert_eq!(previous_of(&local, "@bob:example.org"), [1]);
    remove_previous(&local, None);
    assert_eq!(previous_of(&local, "@alice:example.org"), [2]);
    remove(&local);
    remove_previous(&local, Some("@alice:example.org"));
    let (record, passphrase) = previous_keys(1);
    assert!(local.get(&record).is_some());
    assert_eq!(local.get(&passphrase).as_deref(), Some("bobs-passphrase"));
    assert_eq!(
        previous_of(&local, "@alice:example.org"),
        Vec::<usize>::new()
    );
    // Bob's stores are not unused.
    assert_eq!(stores_kept(&local), Some(vec![OTHER.to_owned()]));
}

#[test]
fn a_set_aside_that_cannot_be_made_changes_nothing() {
    // As many as the terminal keeps.
    assert_eq!(PREVIOUS_MOST, crate::storage::ASIDE_MOST);
    // Nothing saved: nothing to set aside.
    let local = MemoryKv::default();
    assert_eq!(set_aside(&local, None), Ok(None));
    local.set(PASSPHRASE, "lone").unwrap();
    assert_eq!(set_aside(&local, None), Ok(None));
    // Every place taken: the login is not kept, and no place is written over.
    let local = MemoryKv::default();
    oauth_record().write(&local).unwrap();
    local.set(PASSPHRASE, "old-passphrase").unwrap();
    for n in 1..=PREVIOUS_MOST {
        assert_eq!(set_aside(&local, None), Ok(Some(n)));
    }
    let everything = |kv: &MemoryKv| {
        let mut names = vec![RECORD.to_owned(), PASSPHRASE.to_owned()];
        for n in 1..=PREVIOUS_MOST + 1 {
            let (record, passphrase) = previous_keys(n);
            names.extend([record, passphrase]);
        }
        names
            .into_iter()
            .map(|name| kv.get(&name))
            .collect::<Vec<_>>()
    };
    let before = everything(&local);
    assert_eq!(set_aside(&local, None), Err(NotSetAside::Full));
    assert_eq!(everything(&local), before);
    // A copy whose login was not kept goes again.
    unset_aside(&local, 3);
    assert_eq!(set_aside(&local, None), Ok(Some(3)));
    // The browser refuses to keep it: nothing half-written is left.
    let refusing = NoPrevious::default();
    oauth_record().write(&refusing.0).unwrap();
    refusing.0.set(PASSPHRASE, "old-passphrase").unwrap();
    assert_eq!(set_aside(&refusing, None), Err(NotSetAside::Refused));
    let (record, passphrase) = previous_keys(1);
    assert_eq!(refusing.get(&record), None);
    assert_eq!(refusing.get(&passphrase), None);
}

/// Refuses the set-aside passphrase, as a full storage might.
#[derive(Default)]
struct NoPrevious(MemoryKv);

impl Kv for NoPrevious {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        self.0.read(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        if name.starts_with(PREVIOUS) && name.ends_with(".passphrase") {
            return Err(Refused);
        }
        self.0.set(name, value)
    }
    fn remove(&self, name: &str) {
        self.0.remove(name);
    }
}

/// A session set aside keeps no tokens (they would be live ones, kept for nothing),
/// and places that cannot be read are not "every place taken".
#[test]
fn a_session_set_aside_keeps_no_tokens_and_unread_places_are_not_full() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();
    assert_eq!(set_aside(&kv, None), Ok(Some(1)));
    let (record, passphrase) = previous_keys(1);
    match parse(&kv.peek(&record).unwrap()) {
        Saved::Record(previous) => {
            assert!(previous.tokens.is_none());
            assert_eq!(previous.store, STORE);
        }
        _ => panic!("the session set aside is not a record"),
    }
    assert_eq!(kv.peek(&passphrase).as_deref(), Some("passphrase"));
    // The live session keeps its own.
    assert!(read_back(&kv).tokens.is_some());

    let unread = MemoryKv::default();
    oauth_record().write(&unread).unwrap();
    for n in 1..=PREVIOUS_MOST {
        unread.fail_reading(&previous_keys(n).0);
    }
    assert_eq!(set_aside(&unread, None), Err(NotSetAside::Refused));
}
