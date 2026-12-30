use super::{
    LOGGED_OUT, LOGGED_OUT_MOST, drop_for_logout, forget_logged_out, logged_out_stores,
    note_logged_out, stores_of_user,
};
use crate::matrix::auth::kv::{Kv, MemoryKv};
use crate::matrix::auth::record::databases::stores_kept;
use crate::matrix::auth::record::tests::{OTHER, STORE, oauth_record};
use crate::matrix::auth::record::{
    PASSPHRASE, PREVIOUS_MOST, RECORD, previous_keys, remove, set_aside,
};

/// A logout under way sets nothing aside (the session's tokens would stay, live,
/// were the page closed before the server answered): the record and the passphrase
/// go, and the stores are noted for the next start.
#[test]
fn a_logout_under_way_sets_nothing_aside() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();
    drop_for_logout(&kv, "@alice:example.org");
    assert_eq!(kv.peek(RECORD), None);
    assert_eq!(kv.peek(PASSPHRASE), None);
    for n in 1..=PREVIOUS_MOST {
        let (record, passphrase) = previous_keys(n);
        assert!(kv.peek(&record).is_none() && kv.peek(&passphrase).is_none());
    }
    assert_eq!(logged_out_stores(&kv), [STORE.to_owned()]);
}

/// A logout under way takes the account's sessions set aside with it at once, as
/// the logout that finishes does: a page closed before the server answers leaves
/// none of them. Those of another account stay, with their passphrases.
#[test]
fn a_logout_under_way_takes_the_account_s_earlier_sessions_too() {
    let kv = MemoryKv::default();
    let mut earlier = oauth_record();
    earlier.store = OTHER.to_owned();
    earlier.write(&kv).unwrap();
    kv.set(PASSPHRASE, "earlier-passphrase").unwrap();
    assert_eq!(set_aside(&kv, None), Ok(Some(1)));
    let mut bob = oauth_record();
    bob.user = "@bob:example.org".to_owned();
    bob.store = "mr-0123456789abcdef01234567".to_owned();
    bob.write(&kv).unwrap();
    kv.set(PASSPHRASE, "bob-passphrase").unwrap();
    assert_eq!(set_aside(&kv, None), Ok(Some(2)));
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();

    drop_for_logout(&kv, "@alice:example.org");
    let (alice_record, alice_passphrase) = previous_keys(1);
    assert!(kv.peek(&alice_record).is_none() && kv.peek(&alice_passphrase).is_none());
    let (bob_record, bob_passphrase) = previous_keys(2);
    assert!(kv.peek(&bob_record).is_some());
    assert_eq!(kv.peek(&bob_passphrase).as_deref(), Some("bob-passphrase"));
    let mut gone = logged_out_stores(&kv);
    gone.sort();
    let mut both = vec![STORE.to_owned(), OTHER.to_owned()];
    both.sort();
    assert_eq!(gone, both);
}

/// The stores of a logout are noted, and the start may delete them even where a
/// damaged place keeps it from telling every store it keeps; a store a record names
/// is never among them.
#[test]
fn the_stores_of_a_logout_go_even_beside_a_damaged_place() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    let mine = stores_of_user(&kv, Some("@alice:example.org"));
    assert_eq!(mine, [STORE.to_owned()]);
    note_logged_out(&kv, &mine);
    remove(&kv);
    let (damaged, _) = previous_keys(4);
    kv.set(&damaged, "{ cut short").unwrap();
    assert_eq!(stores_kept(&kv), None);
    assert_eq!(logged_out_stores(&kv), [STORE.to_owned()]);
    let names = [
        format!("{STORE}::matrix-sdk-crypto"),
        format!("{STORE}::matrix-sdk-state"),
        "mr-ffffffffffffffffffffffff::matrix-sdk-crypto".to_owned(),
        "other".to_owned(),
    ];
    assert_eq!(
        crate::matrix::auth::record::databases::databases_of(&names, &logged_out_stores(&kv)),
        names[..2].to_vec()
    );
    // A record that names it again keeps it, and one that cannot be read may.
    oauth_record().write(&kv).unwrap();
    assert!(logged_out_stores(&kv).is_empty());
    kv.set(RECORD, "{ cut short").unwrap();
    assert!(logged_out_stores(&kv).is_empty());
    remove(&kv);
    forget_logged_out(&kv, &[STORE.to_owned()]);
    assert!(logged_out_stores(&kv).is_empty());
    assert_eq!(kv.peek(LOGGED_OUT), None);
}

/// Only what was deleted leaves the list: not what came to it since, nor what this
/// build does not take from it. One that cannot be read, or is none, stays.
#[test]
fn the_list_of_a_logout_loses_only_the_stores_that_are_gone() {
    let kv = MemoryKv::default();
    let list = |stores: &[&str]| serde_json::to_string(stores).unwrap();
    // Another page noted one while these were deleted, and a later build something else.
    kv.set(LOGGED_OUT, &list(&[STORE, OTHER, "later"])).unwrap();
    forget_logged_out(&kv, &[STORE.to_owned()]);
    assert_eq!(kv.peek(LOGGED_OUT), Some(list(&[OTHER, "later"])));
    // As many as a start takes from it, and the rest of a longer one.
    let many: Vec<String> = (0..LOGGED_OUT_MOST + 3)
        .map(|n| format!("mr-{n:024x}"))
        .collect();
    kv.set(LOGGED_OUT, &serde_json::to_string(&many).unwrap())
        .unwrap();
    let taken = logged_out_stores(&kv);
    assert_eq!(taken, many[..LOGGED_OUT_MOST]);
    forget_logged_out(&kv, &taken);
    assert_eq!(logged_out_stores(&kv), many[LOGGED_OUT_MOST..]);
    // Nothing was deleted, or the list is none.
    for text in ["[]", "[\"mr-0000", r#"{"later":[]}"#] {
        kv.set(LOGGED_OUT, text).unwrap();
        forget_logged_out(&kv, &[]);
        forget_logged_out(&kv, &[STORE.to_owned()]);
        assert_eq!(kv.peek(LOGGED_OUT).as_deref(), Some(text));
    }
    let kept = list(&[STORE]);
    kv.set(LOGGED_OUT, &kept).unwrap();
    kv.fail_reading(LOGGED_OUT);
    assert!(logged_out_stores(&kv).is_empty());
    forget_logged_out(&kv, &[]);
    forget_logged_out(&kv, &[STORE.to_owned()]);
    assert_eq!(kv.peek(LOGGED_OUT), Some(kept));
}

/// A logout notes its stores whatever the list was: it is what the user wants gone now.
#[test]
fn a_logout_notes_its_stores_also_over_a_list_that_is_none() {
    for (before, unreadable) in [
        ("[\"mr-0000", false),
        (r#"{"later":[]}"#, false),
        (r#"["mr-000000000000000000000001"]"#, true),
    ] {
        let kv = MemoryKv::default();
        oauth_record().write(&kv).unwrap();
        // Beside a damaged place no start would find these stores unused.
        kv.set(&previous_keys(4).0, "{ cut short").unwrap();
        kv.set(LOGGED_OUT, before).unwrap();
        if unreadable {
            kv.fail_reading(LOGGED_OUT);
        }
        drop_for_logout(&kv, "@alice:example.org");
        let list = serde_json::to_string(&[STORE]).unwrap();
        assert_eq!(kv.peek(LOGGED_OUT), Some(list), "{before}");
    }
    // To a longer one they are added as well, among those that a start takes.
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    let many: Vec<String> = (0..LOGGED_OUT_MOST + 3)
        .map(|n| format!("mr-{n:024x}"))
        .collect();
    kv.set(LOGGED_OUT, &serde_json::to_string(&many).unwrap())
        .unwrap();
    drop_for_logout(&kv, "@alice:example.org");
    assert!(logged_out_stores(&kv).contains(&STORE.to_owned()));
}
