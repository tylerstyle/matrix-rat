mod house;
mod own_keys;
mod server;
mod start;

use matrix_sdk_base::crypto::olm::InboundGroupSession;
use matrix_sdk_base::crypto::store::CryptoStore;
use serde_json::json;

use self::house::{House, Phone, SECRET, Sender, Trouble};
use super::drain::merged;
use super::*;
use crate::engine::SecretStoreMode;
use crate::matrix::recovery::{self, RecoveryOutcome, reset_key};

fn on(stored: bool, key: bool, current: bool, unfinished: bool) -> Catching {
    Catching::On {
        stored,
        key,
        current,
        unfinished,
    }
}

/// All is well.
const FINE: Catching = Catching::On {
    stored: true,
    key: true,
    current: true,
    unfinished: false,
};

/// The feature's secret as the account data has it now.
fn secret(house: &House) -> serde_json::Value {
    house.state().account[SECRET].clone()
}

/// Turns it off as another app does that knows nothing of this device: the secret and the
/// stored device go.
fn turned_off_elsewhere(house: &House) {
    let mut state = house.state();
    state
        .account
        .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
    state.stored = None;
    state.waiting.clear();
}

/// Lets the renewal come due at the next look.
fn a_week_goes_by(phone: &mut Phone) {
    phone.catcher.times.renew = Duration::ZERO;
}

// ----- on and off ---------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn turning_it_on_puts_the_key_under_the_recovery_key_before_the_stored_device_is_made() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    assert_eq!(phone.catcher.state().await, Catching::Off);
    assert!(house.log().is_empty());
    phone.turns_on(&recovery_key).await;
    assert_eq!(house.log(), ["secret", "create"]);
    assert_eq!(phone.catcher.state().await, FINE);
    // What the recovery key opens is what opens the stored device.
    let key = house.secret_with(&recovery_key).expect("the secret opens");
    let stored = phone.catcher.stored().await.ok().flatten().unwrap();
    assert!(phone.catcher.open(&stored, &key).await.is_ok());
    // Its name says nothing about this app or its user.
    let state = house.state();
    let put = state.stored.as_ref().unwrap();
    assert_eq!(put["initial_device_display_name"], "Dehydrated device");
    assert_eq!(put["device_keys"]["dehydrated"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_recovery_key_or_a_server_without_it_changes_nothing() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    let wrong = RecoveryKey::new(SecretStorageKey::new().to_base58());
    for key in [wrong, RecoveryKey::new("not a key".to_owned())] {
        let outcome = phone
            .catcher
            .handle(CatchCmd::On {
                key,
                may_lose: false,
            })
            .await;
        assert!(matches!(outcome, CatchOutcome::WrongKey), "{outcome:?}");
    }
    assert!(house.log().is_empty());

    house.trouble(Trouble {
        unsupported: true,
        ..Trouble::default()
    });
    assert_eq!(phone.catcher.state().await, Catching::Unsupported);
    let outcome = phone
        .catcher
        .handle(CatchCmd::On {
            key: recovery_key,
            may_lose: false,
        })
        .await;
    assert!(
        matches!(&outcome, CatchOutcome::Failed(why) if why.contains("does not support it")),
        "{outcome:?}"
    );
    assert!(house.log().is_empty(), "nothing was written");
    assert!(phone.catcher.own_key().await.ok().flatten().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_it_off_empties_the_secret_first_and_leaves_nothing() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    house.log();
    let outcome = phone.catcher.handle(CatchCmd::Off).await;
    assert!(matches!(outcome, CatchOutcome::Off), "{outcome:?}");
    // The secret, a last look at what waited, the device.
    assert_eq!(house.log(), ["secret off", "read", "read", "delete"]);
    assert!(phone.reads(&message).await);
    assert_eq!(house.copies(), 0);
    assert_eq!(house.stored_id(), None);
    assert!(phone.catcher.own_key().await.ok().flatten().is_none());
    assert_eq!(phone.catcher.state().await, Catching::Off);
    // And nothing comes back by itself.
    assert!(phone.catcher.look().await.is_ok());
    assert!(house.log().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_that_cannot_be_emptied_leaves_it_on_whole() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    house.trouble(Trouble {
        no_secrets: true,
        ..Trouble::default()
    });
    let outcome = phone.catcher.handle(CatchCmd::Off).await;
    assert!(matches!(outcome, CatchOutcome::Failed(_)), "{outcome:?}");
    house.trouble(Trouble::default());
    assert_eq!(phone.catcher.state().await, FINE);
}

/// The server does not delete it just then: tried again, also by a device that has no key
/// for it, and then nothing is asked any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_device_that_could_not_be_deleted_is_deleted_at_a_later_look() {
    for has_the_key in [true, false] {
        let house = House::open().await;
        let (phone, recovery_key) = house.first().await;
        phone.turns_on(&recovery_key).await;
        let phone = if has_the_key {
            phone
        } else {
            house.another("SECOND", &recovery_key).await
        };
        assert_eq!(
            phone.catcher.own_key().await.ok().flatten().is_some(),
            has_the_key
        );
        house.trouble(Trouble {
            no_delete: true,
            ..Trouble::default()
        });
        let outcome = phone.catcher.handle(CatchCmd::Off).await;
        assert!(
            matches!(&outcome, CatchOutcome::Failed(why) if why.contains("tried again")),
            "{outcome:?}"
        );
        assert_eq!(phone.catcher.state().await, Catching::Off);
        assert!(phone.catcher.look().await.is_err());
        assert!(house.stored_id().is_some());
        house.trouble(Trouble::default());
        house.log();
        assert!(phone.catcher.look().await.is_ok());
        assert_eq!(house.log().last(), Some(&"delete"), "key: {has_the_key}");
        assert_eq!(house.stored_id(), None);
        assert!(phone.catcher.own_key().await.ok().flatten().is_none());
        let asked = house.asked();
        assert!(phone.catcher.look().await.is_ok());
        assert_eq!(house.asked(), asked, "it is done");
    }
}

/// Another device turned it on again before the deleting was tried again: what is there
/// now is that one's, and is never deleted for the turning off of before.
#[tokio::test(flavor = "multi_thread")]
async fn turned_on_again_elsewhere_nothing_is_left_to_delete() {
    // (The second: recovery was turned off after that. Clearing up is for a device that
    // has the key.)
    for recovery_is_off in [false, true] {
        let house = House::open().await;
        let (phone, recovery_key) = house.first().await;
        phone.turns_on(&recovery_key).await;
        let other = house.another("SECOND", &recovery_key).await;
        house.trouble(Trouble {
            no_delete: true,
            ..Trouble::default()
        });
        let outcome = other.catcher.handle(CatchCmd::Off).await;
        assert!(matches!(outcome, CatchOutcome::Failed(_)), "{outcome:?}");
        house.trouble(Trouble::default());
        phone.turns_on(&recovery_key).await;
        assert_eq!(phone.catcher.state().await, FINE);
        if recovery_is_off {
            house
                .state()
                .account
                .insert("m.secret_storage.default_key".to_owned(), json!({}));
        }
        let stored = house.stored_id();
        house.log();
        assert!(other.catcher.look().await.is_ok());
        assert!(house.log().is_empty(), "recovery off: {recovery_is_off}");
        assert_eq!(house.stored_id(), stored);
        // Dropped for good, not put off until the next time it is off.
        house
            .state()
            .account
            .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
        let asked = house.asked();
        assert!(other.catcher.look().await.is_ok());
        assert_eq!(house.asked(), asked);
        assert_eq!(house.stored_id(), stored);
    }
}

/// The same where the device that turned it off turns it on again.
#[tokio::test(flavor = "multi_thread")]
async fn turned_on_again_here_nothing_is_left_to_delete() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    house.trouble(Trouble {
        no_delete: true,
        ..Trouble::default()
    });
    let outcome = phone.catcher.handle(CatchCmd::Off).await;
    assert!(matches!(outcome, CatchOutcome::Failed(_)), "{outcome:?}");
    assert!(phone.catcher.book().await.undeleted);
    house.trouble(Trouble::default());
    phone.turns_on(&recovery_key).await;
    assert!(!phone.catcher.book().await.undeleted);
    let stored = house.stored_id();
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.stored_id(), stored);
    assert_eq!(phone.catcher.state().await, FINE);
}

/// Turning off waits for something long in the lane, and another device turns it on again
/// meanwhile: its new stored device is not taken for the old one.
#[tokio::test(flavor = "multi_thread")]
async fn turned_on_again_elsewhere_while_turning_off_waits_it_stays_on() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let other = house.another("SECOND", &recovery_key).await;
    let busy = other.catcher.lane().await;
    let turning_off = {
        let catcher = other.catcher.clone();
        tokio::spawn(async move { catcher.handle(CatchCmd::Off).await })
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while house.copies() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the secret is emptied at once");
    phone.turns_on(&recovery_key).await;
    let stored = house.stored_id();
    house.log();
    drop(busy);
    let outcome = turning_off.await.unwrap();
    assert!(
        matches!(&outcome, CatchOutcome::Failed(why) if why.contains("turned it on again")),
        "{outcome:?}"
    );
    assert!(other.catcher.look().await.is_ok());
    assert!(!house.log().contains(&"delete"));
    assert_eq!(house.stored_id(), stored);
    assert_eq!(phone.catcher.state().await, FINE);
}

/// Without this no other device could be told from one that never had it: a device on
/// which it is off asks the server for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_asked_or_changed_for_an_account_that_has_it_off() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    let before = house.asked();
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.asked(), before, "a look on a device without a key");
    let mut other = house.another("SECOND", &recovery_key).await;
    other.catcher.after_recovery(&recovery_key).await;
    assert!(house.log().is_empty());
    assert_eq!(house.stored_id(), None);
    assert!(other.news().is_empty());
    assert!(other.catcher.own_key().await.ok().flatten().is_none());
}

// ----- fetching after a login ---------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn messages_sent_while_logged_out_are_read_after_the_recovery_key_was_entered() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let first = house.stored_id();
    drop(phone);
    let bob = Sender::new().await;
    let messages = bob.writes_into(&house, 3).await;
    let mut phone = house.another("SECOND", &recovery_key).await;
    for message in &messages {
        assert!(!phone.reads(message).await, "readable before");
    }
    house.log();
    phone.catcher.after_recovery(&recovery_key).await;
    for message in &messages {
        assert!(phone.reads(message).await);
    }
    // One by one to the end, another look right before it goes, then a new one.
    assert_eq!(
        house.log(),
        ["read", "read", "read", "read", "read", "create"]
    );
    assert!(house.stored_id().is_some() && house.stored_id() != first);
    let news = phone.news();
    assert_eq!(
        news.first(),
        Some(&Fetching::Running { events: 0, keys: 0 })
    );
    assert_eq!(news.last(), Some(&Fetching::Done { keys: 3 }));
    // Open rooms are told to try again.
    assert!(phone.imported.try_recv().is_ok());
    // From here this device keeps it fresh without the recovery key.
    assert_eq!(phone.catcher.state().await, FINE);
}

/// The recovery key can be faster than this device's own keys, which go up with the first
/// sync: the server has nothing yet to put the signature on, and drops it. It is made
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_key_that_is_faster_than_this_devices_keys_leaves_it_signed_all_the_same() {
    // Its keys are there after so many signatures.
    for late_keys in [1, 2] {
        let house = House::open().await;
        let (phone, recovery_key) = house.first().await;
        phone.turns_on(&recovery_key).await;
        let first = house.stored_id();
        drop(phone);
        let bob = Sender::new().await;
        let message = bob.writes(&house, "!room:localhost").await;
        house.trouble(Trouble {
            late_keys,
            ..Trouble::default()
        });
        let mut phone = house.another("SECOND", &recovery_key).await;
        assert!(!phone.is_signed().await, "the signature was dropped");
        let brought = recovery::recovered(&phone.client, &Door::default()).await;
        assert_eq!(brought, recovery::Recovered::All);
        assert!(phone.is_signed().await && house.has_signed("SECOND"));
        phone.catcher.after_recovery(&recovery_key).await;
        assert!(phone.reads(&message).await);
        assert_eq!(phone.news().last(), Some(&Fetching::Done { keys: 1 }));
        assert_ne!(house.stored_id(), first, "it was replaced");
        assert_eq!(phone.catcher.state().await, FINE);
    }
}

/// What the server says about the account's keys can be older than the signature and come
/// in after it. It is asked again before this device is taken for unverified.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_answer_about_the_accounts_keys_does_not_stop_the_fetch() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    drop(phone);
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let mut phone = Phone::log_in(&house, "SECOND").await;
    house.trouble(Trouble {
        old_keys: 1,
        ..Trouble::default()
    });
    let (signatures, _) = house.asked_about_keys();
    phone.recovers(&recovery_key).await;
    assert!(!phone.is_signed().await, "it knows only the old answer");
    phone.catcher.after_recovery(&recovery_key).await;
    assert!(phone.reads(&message).await);
    assert_eq!(phone.news().last(), Some(&Fetching::Done { keys: 1 }));
    let (now, _) = house.asked_about_keys();
    assert_eq!(now - signatures, 1, "it was signed already");
}

/// A server that takes no signature: said after a few tries, and the stored device stays
/// for a later look, which signs this device then.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_cannot_be_signed_is_refused_after_a_few_tries_and_signed_at_a_later_look() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let stored = house.stored_id();
    drop(phone);
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    house.trouble(Trouble {
        no_signatures: true,
        ..Trouble::default()
    });
    let mut phone = house.another("SECOND", &recovery_key).await;
    let (signatures, queries) = house.asked_about_keys();
    let limit = Duration::from_secs(20);
    let tries = [Duration::ZERO; 3];
    assert!(!recovery::signed_here(&phone.client, &Door::default(), &tries, limit).await);
    // (Once more, for whether the account's identity is there at all.)
    assert_eq!(house.asked_about_keys(), (signatures + 3, queries + 7));
    // Not longer than it may take.
    let long = [Duration::from_secs(600)];
    let limit = Duration::from_millis(50);
    assert!(!recovery::signed_here(&phone.client, &Door::default(), &long, limit).await);
    house.log();
    phone.catcher.after_recovery(&recovery_key).await;
    assert_eq!(house.log(), ["read", "read"], "nothing was replaced");
    assert_eq!(house.stored_id(), stored);
    assert!(phone.reads(&message).await, "what was fetched is kept");
    assert_eq!(
        phone.news().last(),
        Some(&Fetching::Failed(Some("this device is not verified")))
    );
    assert_eq!(phone.catcher.state().await, on(true, true, true, true));
    house.trouble(Trouble::default());
    assert!(phone.catcher.look().await.is_ok());
    assert!(house.has_signed("SECOND"));
    assert_eq!(house.log().last(), Some(&"create"));
    assert_eq!(phone.catcher.state().await, FINE);
    // From here on nothing is asked for it any more.
    let before = house.asked_about_keys();
    assert!(phone.catcher.may_create().await.is_ok());
    assert_eq!(house.asked_about_keys(), before);
}

/// Whether this device is signed cannot be asked there. That is said as it is, whoever wants to change
/// the stored device next does not wait for the end of the fence, and right after it the look is had
/// that could not be had.
#[tokio::test(flavor = "multi_thread")]
async fn behind_the_write_fence_nobody_holds_the_stored_device_and_the_next_look_comes_right_after()
{
    const SOON: Duration = Duration::from_secs(20);
    let house = House::open().await;
    let (first, recovery_key) = house.first().await;
    first.turns_on(&recovery_key).await;
    house.trouble(Trouble {
        no_signatures: true,
        ..Trouble::default()
    });
    let mut phone = house.another("SECOND", &recovery_key).await;
    phone.catcher.after_recovery(&recovery_key).await;
    house.trouble(Trouble::default());
    assert!(!house.has_signed("SECOND"));

    let fence = tokio::sync::watch::Sender::new(true);
    phone.catcher.door = Door::behind(&fence);
    phone.catcher.limits.request = Duration::from_secs(600);
    let turning = phone.catcher.handle(CatchCmd::On {
        key: recovery_key.clone(),
        may_lose: false,
    });
    let outcome = tokio::time::timeout(SOON, turning).await;
    let CatchOutcome::Failed(why) = outcome.expect("it waits for the fence") else {
        panic!("it is on");
    };
    assert_eq!(why, "Could not turn it on: another tab is in use.");

    let looks = tokio::spawn(phone.catcher.clone().look_after());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let lane = tokio::time::timeout(SOON, phone.catcher.lane()).await;
    drop(lane.expect("the look holds the stored device"));
    assert!(!house.has_signed("SECOND"));
    fence.send_replace(false);
    let is_signed = async {
        while !house.has_signed("SECOND") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let is_signed = tokio::time::timeout(SOON, is_signed).await;
    assert!(is_signed.is_ok(), "the next look comes hours later");
    looks.abort();
}

/// Without the self-signing key there is nothing to be done here: no request is made.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_cannot_sign_is_refused_without_a_request() {
    let house = House::open().await;
    let (_first, _) = house.first().await;
    let phone = Phone::log_in(&house, "SECOND").await;
    phone.look_around().await;
    let before = house.asked_about_keys();
    assert_eq!(
        phone.catcher.may_create().await.err(),
        Some(Stopped::NotVerified)
    );
    assert_eq!(house.asked_about_keys(), before);
}

/// What comes in between the end of the list and the old device's end is fetched too:
/// whether or not something waited before, and also where the server's last page does not
/// say where to go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_comes_while_the_stored_device_is_being_replaced_is_not_lost() {
    for (before, no_place) in [(0, false), (2, false), (0, true), (2, true)] {
        let house = House::open().await;
        let (phone, recovery_key) = house.first().await;
        phone.turns_on(&recovery_key).await;
        let bob = Sender::new().await;
        let mut messages = bob.writes_into(&house, before + 1).await;
        {
            let mut state = house.state();
            state.late = state.waiting.split_off(before);
            state.trouble.no_place = no_place;
        }
        house.log();
        phone.turns_on(&recovery_key).await;
        assert_eq!(house.log().last(), Some(&"create"));
        let late = messages.pop().unwrap();
        assert!(phone.reads(&late).await, "{before} before, {no_place}");
        for message in &messages {
            assert!(phone.reads(message).await, "{before} before, {no_place}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_the_sdk_did_not_save_reach_the_key_backup() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    drop(phone);
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let phone = house.another("SECOND", &recovery_key).await;
    phone.catcher.after_recovery(&recovery_key).await;
    let id = message["content"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The upload goes on by itself.
    tokio::time::timeout(Duration::from_secs(20), async {
        while !house.state().backed_up.contains(&id) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the key is in the backup");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_that_stops_half_way_keeps_the_stored_device_and_is_tried_again() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let stored = house.stored_id();
    drop(phone);
    let bob = Sender::new().await;
    let messages = bob.writes_into(&house, 3).await;
    let mut phone = house.another("SECOND", &recovery_key).await;
    house.log();
    house.trouble(Trouble {
        events_left: Some(2),
        ..Trouble::default()
    });
    phone.catcher.after_recovery(&recovery_key).await;
    assert_eq!(
        house.log(),
        ["read", "read", "read"],
        "nothing was replaced"
    );
    assert_eq!(house.stored_id(), stored);
    // What was fetched is kept, and shown.
    assert!(phone.reads(&messages[0]).await && phone.reads(&messages[1]).await);
    assert!(!phone.reads(&messages[2]).await);
    assert!(phone.imported.try_recv().is_ok());
    assert!(
        matches!(phone.news().last(), Some(Fetching::Failed(Some(_)))),
        "the user is told"
    );
    assert_eq!(phone.catcher.state().await, on(true, true, true, true));
    // Another failure, unasked: nothing changes, and it is no news.
    house.trouble(Trouble {
        events_left: Some(0),
        ..Trouble::default()
    });
    assert!(phone.catcher.look().await.is_err());
    assert_eq!(house.log(), ["read"]);
    assert_eq!(phone.news().last(), Some(&Fetching::Failed(None)));
    // The next look, at the latest after the next start, gets to the end.
    house.trouble(Trouble::default());
    assert!(phone.catcher.look().await.is_ok());
    assert!(phone.reads(&messages[2]).await);
    assert_eq!(phone.news().last(), Some(&Fetching::Done { keys: 1 }));
    assert_ne!(house.stored_id(), stored);
    assert_eq!(phone.catcher.state().await, FINE);
}

/// Neither a server that never says where the list ends, nor one that answers nothing, nor
/// a list that is too long: the stored device stays each time.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_without_an_end_never_replaces_the_stored_device() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let stored = house.stored_id();
    let bob = Sender::new().await;
    bob.writes_into(&house, 3).await;
    let key = phone.catcher.own_key().await.ok().flatten().unwrap();
    let cases = [
        (
            Trouble {
                same_place: true,
                ..Trouble::default()
            },
            100_000,
            Stopped::Endless,
        ),
        (
            Trouble {
                round_and_round: true,
                ..Trouble::default()
            },
            20,
            Stopped::Endless,
        ),
        (Trouble::default(), 3, Stopped::Endless),
        (
            Trouble {
                silent: true,
                ..Trouble::default()
            },
            100_000,
            Stopped::TooSlow,
        ),
    ];
    for (trouble, events, stopped) in cases {
        house.trouble(trouble);
        let mut catcher = phone.catcher.clone();
        catcher.limits.events = events;
        catcher.limits.request = Duration::from_secs(2);
        house.log();
        let lane = catcher.lane().await;
        let result = catcher.refill(&lane, &key, &key, Tell::Nobody).await;
        assert_eq!(result.err(), Some(stopped));
        assert!(house.log().iter().all(|step| *step == "read"));
        assert_eq!(house.stored_id(), stored);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn turned_off_while_it_is_being_emptied_no_new_stored_device_is_made() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let key = phone.catcher.own_key().await.ok().flatten().unwrap();
    house.log();
    house.trouble(Trouble {
        turned_off_meanwhile: true,
        ..Trouble::default()
    });
    let lane = phone.catcher.lane().await;
    let result = phone.catcher.refill(&lane, &key, &key, Tell::Nobody).await;
    assert_eq!(result.err(), Some(Stopped::TurnedOff));
    drop(lane);
    assert!(phone.reads(&message).await);
    // The next look clears away what is left.
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.log().last(), Some(&"delete"));
    assert_eq!(house.stored_id(), None);
    assert!(phone.catcher.own_key().await.ok().flatten().is_none());
}

// ----- keeping it fresh ---------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_weekly_renewal_empties_the_stored_device_before_it_makes_another() {
    let house = House::open().await;
    let (mut phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    phone.news();
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    house.log();
    // Younger than a week: left alone.
    assert!(phone.catcher.look().await.is_ok());
    assert!(house.log().is_empty());
    a_week_goes_by(&mut phone);
    // Not to be emptied now: not renewed either.
    house.trouble(Trouble {
        events_left: Some(0),
        ..Trouble::default()
    });
    assert!(phone.catcher.look().await.is_err());
    assert_eq!(house.log(), ["read"]);
    house.trouble(Trouble::default());
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.log(), ["read", "read", "read", "create"]);
    assert!(phone.reads(&message).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_device_that_another_device_made_is_left_alone_until_it_is_old_here_too() {
    let house = House::open().await;
    let (mut phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let other = house.another("SECOND", &recovery_key).await;
    other.catcher.after_recovery(&recovery_key).await;
    let made = house.stored_id();
    house.log();
    a_week_goes_by(&mut phone);
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.stored_id(), made, "younger than the one it knew");
    assert!(house.log().is_empty());
    // A week later it is this device's turn.
    assert!(phone.catcher.look().await.is_ok());
    // It was empty, and is looked into once more before it is replaced.
    assert_eq!(house.log(), ["read", "read", "create"]);
}

/// The SDK puts a key that another verified device of the account sent into the same place
/// as ours: with it a device goes on that never saw the recovery key.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_passed_on_by_another_device_is_enough_to_keep_it_fresh() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let mut other = house.another("SECOND", &recovery_key).await;
    let key = phone.catcher.own_key().await.ok().flatten().unwrap();
    assert!(other.catcher.keep_key(&key).await.is_ok());
    assert_eq!(other.catcher.state().await, FINE);
    house.log();
    a_week_goes_by(&mut other);
    // Its age counts from when this device first saw it.
    assert!(other.catcher.look().await.is_ok());
    assert!(house.log().is_empty());
    assert!(other.catcher.look().await.is_ok());
    assert_eq!(house.log(), ["read", "read", "read", "create"]);
    assert!(other.reads(&message).await);
    assert_eq!(other.catcher.state().await, FINE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_stored_device_is_said_and_made_again() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    house.state().stored = None;
    assert_eq!(phone.catcher.state().await, on(false, true, true, false));
    // Another try that fails says so.
    house.trouble(Trouble {
        no_create: true,
        ..Trouble::default()
    });
    let outcome = phone.catcher.handle(CatchCmd::Again).await;
    assert!(matches!(outcome, CatchOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(phone.catcher.state().await, on(false, true, true, false));
    house.trouble(Trouble::default());
    let outcome = phone.catcher.handle(CatchCmd::Again).await;
    assert!(matches!(outcome, CatchOutcome::On), "{outcome:?}");
    assert_eq!(phone.catcher.state().await, FINE);
}

/// The server does not take the new one: the old one, emptied, goes on catching, and the
/// next look empties it again and replaces it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_stored_device_that_was_not_taken_leaves_the_old_one_catching() {
    let house = House::open().await;
    let (mut phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let old = house.stored_id();
    let bob = Sender::new().await;
    let before = bob.writes(&house, "!room:localhost").await;
    a_week_goes_by(&mut phone);
    house.trouble(Trouble {
        no_create: true,
        ..Trouble::default()
    });
    house.log();
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.log(), ["read", "read", "read"]);
    assert_eq!(house.stored_id(), old, "nothing catches any more");
    assert!(phone.reads(&before).await);
    // Nothing is wrong that the user could do something about.
    assert_eq!(phone.catcher.state().await, FINE);
    let after = bob.writes(&house, "!other:localhost").await;
    house.trouble(Trouble::default());
    // Due at once, not only when another week has gone by.
    phone.catcher.times = Times::default();
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.log().last(), Some(&"create"));
    assert!(phone.reads(&after).await);
    assert!(house.stored_id().is_some() && house.stored_id() != old);
    assert_eq!(phone.catcher.state().await, FINE);
    house.log();
    assert!(phone.catcher.look().await.is_ok());
    assert!(house.log().is_empty(), "the new one is left alone");
}

// ----- changed by another app ---------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn turned_off_on_another_device_this_one_lets_go_of_its_key() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    turned_off_elsewhere(&house);
    house.log();
    assert_eq!(phone.catcher.state().await, Catching::Off);
    assert!(phone.catcher.look().await.is_ok());
    assert!(
        house.log().is_empty(),
        "no new stored device, no new secret"
    );
    assert!(phone.catcher.own_key().await.ok().flatten().is_none());
}

/// Recovery turned off by another app leaves the stored device and its secret behind:
/// nobody can open it after a logout any more.
#[tokio::test(flavor = "multi_thread")]
async fn without_recovery_the_stored_device_and_its_secret_go() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    house
        .state()
        .account
        .insert("m.secret_storage.default_key".to_owned(), json!({}));
    house.log();
    assert_eq!(phone.catcher.state().await, Catching::Off);
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.log(), ["secret off", "read", "delete"]);
    assert_eq!(house.copies(), 0);
    assert!(phone.catcher.own_key().await.ok().flatten().is_none());
}

/// Between another app's new recovery key and its writing of the secrets under it, the
/// secret opens with no recovery key of now. A device that is the account's own, but cannot
/// put that right (it has no signing keys), leaves everything as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_verified_device_without_signing_keys_clears_nothing_away() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let key = phone.catcher.own_key().await.ok().flatten().unwrap();
    // Verified by the first one, without the recovery key.
    let mut second = Phone::log_in(&house, "SECOND").await;
    phone.look_around().await;
    let me = phone.client.user_id().unwrap();
    let seen = phone
        .client
        .encryption()
        .get_device(me, <&matrix_sdk::ruma::DeviceId>::from("SECOND"))
        .await
        .unwrap()
        .expect("the other device");
    seen.verify().await.unwrap();
    second.look_around().await;
    assert!(second.catcher.keep_key(&key).await.is_ok());
    assert!(second.catcher.may_create().await.is_err());
    a_week_goes_by(&mut second);
    house.state().account.insert(
        "m.secret_storage.default_key".to_owned(),
        json!({ "key": "anew" }),
    );
    let (before, stored) = (secret(&house), house.stored_id());
    house.log();
    assert!(second.catcher.look().await.is_err());
    assert!(house.log().is_empty());
    assert_eq!(secret(&house), before);
    assert_eq!(house.stored_id(), stored);
    assert!(second.catcher.own_key().await.ok().flatten().is_some());
    // The first one puts it right.
    let RecoveryOutcome::Done { key: new, .. } = new_recovery_key(&phone, false).await else {
        panic!("no new recovery key");
    };
    assert!(house.secret_with(&new).is_some());
    assert_eq!(phone.catcher.state().await, FINE);
}

/// The same moment, seen by a device that only lacks its signature on the server: it is
/// the account's own too, and takes nothing away.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_only_lacks_its_signature_clears_nothing_away() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let mut second = house.another("SECOND", &recovery_key).await;
    second.turns_on(&recovery_key).await;
    house.unsign("SECOND");
    house.trouble(Trouble {
        no_signatures: true,
        ..Trouble::default()
    });
    second.look_around().await;
    assert!(!second.is_signed().await);
    a_week_goes_by(&mut second);
    house.state().account.insert(
        "m.secret_storage.default_key".to_owned(),
        json!({ "key": "anew" }),
    );
    let (before, stored) = (secret(&house), house.stored_id());
    house.log();
    assert_eq!(
        second.catcher.look().await.err(),
        Some(Stopped::NotVerified)
    );
    assert!(house.log().is_empty());
    assert_eq!(secret(&house), before);
    assert_eq!(house.stored_id(), stored);
    assert!(second.catcher.own_key().await.ok().flatten().is_some());
}

/// An identity made anew in another app leaves this device unverified, the stored device
/// unsigned and its secret under a recovery key that is gone.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_identity_was_made_anew_elsewhere_nothing_of_it_stays() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    house.identity_made_anew().await;
    phone.look_around().await;
    assert_eq!(phone.catcher.state().await, on(true, true, false, false));
    house.log();
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.log(), ["secret off", "read", "read", "delete"]);
    assert!(phone.reads(&message).await, "what waited was fetched first");
    assert_eq!(house.copies(), 0);
    assert_eq!(house.stored_id(), None);
    assert!(phone.catcher.own_key().await.ok().flatten().is_none());
    assert_eq!(phone.catcher.state().await, Catching::Off);
}

/// Turned off and on again elsewhere while this device was away: the key it still has is
/// not the account's any more. A stored device made with it would catch messages that no
/// recovery key opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_is_not_the_accounts_any_more_never_makes_a_stored_device() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let other = house.another("SECOND", &recovery_key).await;
    turned_off_elsewhere(&house);
    other.turns_on(&recovery_key).await;
    // The new one goes missing too, so that a device that is sure would make one.
    house.state().stored = None;
    house.log();
    assert_eq!(phone.catcher.state().await, on(false, false, true, false));
    assert_eq!(phone.catcher.look().await.err(), Some(Stopped::Locked));
    assert!(house.log().is_empty());
    // The recovery key puts it right.
    phone.turns_on(&recovery_key).await;
    assert_eq!(house.log(), ["create"]);
    let key = house.secret_with(&recovery_key).unwrap();
    assert!(same(
        &key,
        &phone.catcher.own_key().await.ok().flatten().unwrap()
    ));
}

/// After a cache reset, or on a device verified by another one, the key is not here.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_without_the_key_says_on_and_asks_for_the_recovery_key() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let other = house.another("SECOND", &recovery_key).await;
    house.log();
    assert_eq!(other.catcher.state().await, on(true, false, true, false));
    let outcome = other.catcher.handle(CatchCmd::Again).await;
    assert!(
        matches!(&outcome, CatchOutcome::Failed(why) if why.contains("recovery key")),
        "{outcome:?}"
    );
    assert!(house.log().is_empty());
    // Entered in the popup: it goes on with what is there, nothing is lost, and the
    // secret stays as it is.
    let before = secret(&house);
    other.turns_on(&recovery_key).await;
    assert!(other.reads(&message).await);
    assert_eq!(secret(&house), before);
    assert_eq!(other.catcher.state().await, FINE);
}

/// A login by a QR code brings the signing keys and the key of the backup, and no
/// recovery key: the same state as after a verification by emoji, and nothing is lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_logged_in_by_a_qr_code_says_on_and_asks_for_the_recovery_key() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let keys = phone.keys_for_another(&recovery_key).await;
    let other = Phone::log_in_with(&house, "SECOND", Some(keys)).await;
    other.look_around().await;
    let backups = other.client.encryption().backups();
    assert!(backups.are_enabled().await, "no key backup");
    house.log();
    assert_eq!(other.catcher.state().await, on(true, false, true, false));
    assert!(house.log().is_empty(), "the stored device was touched");
    other.turns_on(&recovery_key).await;
    assert!(other.reads(&message).await);
    assert_eq!(other.catcher.state().await, FINE);
}

// ----- a new recovery key -------------------------------------------------------------

/// What `DevicesCmd::ResetRecoveryKey` does.
async fn new_recovery_key(phone: &Phone, may_lose: bool) -> RecoveryOutcome {
    let made =
        crate::matrix::devices::new_recovery_key(&phone.client, Some(&phone.catcher), may_lose);
    let (outcome, rest) = made.await.told();
    if let Some(rest) = rest {
        phone.catcher.finish(rest).await;
    }
    outcome
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_new_recovery_key_it_alone_opens_the_secret_and_the_stored_device_stays() {
    let house = House::open().await;
    let (phone, old) = house.first().await;
    phone.turns_on(&old).await;
    let stored = house.stored_id();
    let key = house.secret_with(&old).unwrap();
    drop(phone);
    let phone = house.another("SECOND", &old).await;
    phone.catcher.after_recovery(&old).await;
    assert_ne!(house.stored_id(), stored);
    let stored = house.stored_id();
    let RecoveryOutcome::Done {
        key: new,
        old_key_left,
    } = new_recovery_key(&phone, false).await
    else {
        panic!("no new recovery key");
    };
    assert!(!old_key_left);
    assert_ne!(new.as_str(), old.as_str());
    let now = house.secret_with(&new).expect("the new key opens it");
    assert!(same(&now, &key), "the same key, locked anew");
    assert!(
        house.secret_with(&old).is_none(),
        "the old key opens it still"
    );
    assert_eq!(house.copies(), 1);
    assert_eq!(house.stored_id(), stored, "nothing that waits was touched");
    assert_eq!(phone.catcher.state().await, FINE);
    // And the next login reads with the new key what comes in now.
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    drop(phone);
    let phone = house.another("THIRD", &new).await;
    phone.catcher.after_recovery(&new).await;
    assert!(phone.reads(&message).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_without_the_stored_devices_key_is_asked_about_first() {
    let house = House::open().await;
    let (phone, old) = house.first().await;
    phone.turns_on(&old).await;
    let stored = house.stored_id();
    let before = secret(&house);
    // This one never took it up.
    let other = house.another("SECOND", &old).await;
    house.log();
    let outcome = new_recovery_key(&other, false).await;
    assert!(
        matches!(outcome, RecoveryOutcome::LosesCaught),
        "{outcome:?}"
    );
    assert!(house.log().is_empty());
    assert_eq!(secret(&house), before);
    assert!(house.secret_with(&old).is_some(), "nothing was changed");
    // Yes: a key of its own, under the new recovery key, and a stored device for it.
    let RecoveryOutcome::Done {
        key: new,
        old_key_left,
    } = new_recovery_key(&other, true).await
    else {
        panic!("no new recovery key");
    };
    assert!(!old_key_left);
    assert!(house.secret_with(&new).is_some());
    assert!(house.secret_with(&old).is_none());
    assert_eq!(house.copies(), 1);
    assert!(house.stored_id().is_some() && house.stored_id() != stored);
    assert_eq!(other.catcher.state().await, FINE);
    // The device that had the old key notices that it is not the account's any more.
    phone.look_around().await;
    assert_eq!(phone.catcher.state().await, on(true, false, true, false));
}

/// A device that has the feature on and is asked for a new recovery key: with the key of
/// the stored device, or (`anew`) without, so that it starts over.
async fn before_a_new_recovery_key(house: &House, anew: bool) -> Phone {
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    if anew {
        house.another("SECOND", &recovery_key).await
    } else {
        phone
    }
}

/// While the new recovery key is made nobody holds the lane, and another device may turn
/// the feature off at any moment of it.
#[tokio::test(flavor = "multi_thread")]
async fn turned_off_while_a_new_recovery_key_is_made_it_stays_off() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum When {
        BeforeTheSecretIsLocked,
        RightAfterThat,
        BeforeTheRest,
    }
    for when in [
        When::BeforeTheSecretIsLocked,
        When::RightAfterThat,
        When::BeforeTheRest,
    ] {
        for anew in [false, true] {
            let at = format!("{when:?}, anew: {anew}");
            let house = House::open().await;
            let phone = before_a_new_recovery_key(&house, anew).await;
            let turned_off = || {
                house
                    .state()
                    .account
                    .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
            };
            let before = phone.catcher.before_new_key().await.unwrap();
            let RecoveryOutcome::Done { key: new, .. } = reset_key(&phone.client).await else {
                panic!("no new recovery key");
            };
            match when {
                When::BeforeTheSecretIsLocked => turned_off(),
                When::RightAfterThat => house.trouble(Trouble {
                    turned_off_after: true,
                    ..Trouble::default()
                }),
                When::BeforeTheRest => {}
            }
            house.log();
            let (locked, rest) = phone.catcher.after_new_key(&new, before).await;
            assert!(locked, "nothing is left that the old one opens: {at}");
            if when == When::BeforeTheSecretIsLocked {
                assert!(house.log().is_empty(), "{at}");
            }
            if when == When::BeforeTheRest {
                assert!(house.secret_with(&new).is_some(), "{at}");
                turned_off();
            }
            house.log();
            phone.catcher.finish(rest.unwrap()).await;
            let log = house.log();
            assert!(!log.contains(&"secret") && !log.contains(&"create"), "{at}");
            assert_eq!(house.copies(), 0, "{at}");
            assert_eq!(phone.catcher.state().await, Catching::Off, "{at}");
            let own_key = phone.catcher.own_key().await.ok().flatten();
            assert!(own_key.is_none(), "{at}");
            // Emptied where there is a key for it; what others lock is theirs to delete.
            assert_eq!(house.stored_id().is_some(), anew, "{at}");
        }
    }
}

/// Turned off and on again elsewhere before the rest is done: the secret and the stored
/// device are another device's by now.
#[tokio::test(flavor = "multi_thread")]
async fn turned_off_and_on_again_elsewhere_a_new_recovery_key_takes_nothing_from_it() {
    for anew in [false, true] {
        let house = House::open().await;
        let phone = before_a_new_recovery_key(&house, anew).await;
        let before = phone.catcher.before_new_key().await.unwrap();
        let RecoveryOutcome::Done { key: new, .. } = reset_key(&phone.client).await else {
            panic!("no new recovery key");
        };
        let (locked, rest) = phone.catcher.after_new_key(&new, before).await;
        assert!(locked);
        let other = house.another("THIRD", &new).await;
        turned_off_elsewhere(&house);
        other.turns_on(&new).await;
        let (there, stored) = (secret(&house), house.stored_id());
        house.log();
        phone.catcher.finish(rest.unwrap()).await;
        assert!(house.log().is_empty(), "anew: {anew}");
        assert_eq!(secret(&house), there);
        assert_eq!(house.stored_id(), stored);
        // Its own copy is not that one's: it says so, and asks for the recovery key.
        assert_eq!(phone.catcher.state().await, on(true, false, true, false));
        assert_eq!(other.catcher.state().await, FINE);
    }
}

/// On this device nothing falls between the look at the secret and the writing of it: a
/// turning off that is asked for just then has the last word.
#[tokio::test(flavor = "multi_thread")]
async fn turned_off_here_while_the_secret_is_being_locked_it_stays_off() {
    for anew in [false, true] {
        let house = House::open().await;
        let phone = before_a_new_recovery_key(&house, anew).await;
        let before = phone.catcher.before_new_key().await.unwrap();
        let RecoveryOutcome::Done { key: new, .. } = reset_key(&phone.client).await else {
            panic!("no new recovery key");
        };
        house.trouble(Trouble {
            slow_secret: true,
            ..Trouble::default()
        });
        let asked = house.asked();
        let turning_off = async {
            // The secret was asked for, and the answer is on its way.
            while house.asked() == asked {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            phone.catcher.handle(CatchCmd::Off).await
        };
        let locking = async {
            let (_, rest) = phone.catcher.after_new_key(&new, before).await;
            phone.catcher.finish(rest.unwrap()).await;
        };
        let (outcome, ()) = tokio::join!(turning_off, locking);
        assert!(matches!(outcome, CatchOutcome::Off), "{outcome:?}");
        assert_eq!(house.copies(), 0, "anew: {anew}");
        assert_eq!(phone.catcher.state().await, Catching::Off);
        assert_eq!(house.stored_id(), None);
        assert!(phone.catcher.own_key().await.ok().flatten().is_none());
    }
}

/// Another app made a new recovery key and left the secret under the old one.
#[tokio::test(flavor = "multi_thread")]
async fn a_secret_left_under_an_earlier_recovery_key_is_said_and_put_right_with_the_new_one() {
    let house = House::open().await;
    let (phone, old) = house.first().await;
    phone.turns_on(&old).await;
    let bob = Sender::new().await;
    let message = bob.writes(&house, "!room:localhost").await;
    let RecoveryOutcome::Done { key: new, .. } = reset_key(&phone.client).await else {
        panic!("no new recovery key");
    };
    assert_eq!(phone.catcher.state().await, on(true, true, false, false));
    assert!(house.secret_with(&new).is_none());
    phone.turns_on(&new).await;
    assert!(house.secret_with(&new).is_some());
    assert!(house.secret_with(&old).is_none());
    assert!(phone.reads(&message).await, "what waited was fetched first");
    assert_eq!(phone.catcher.state().await, FINE);
}

/// With recovery set up anew nothing of an earlier recovery's stored device stays, and it
/// is not on by itself.
#[tokio::test(flavor = "multi_thread")]
async fn setting_recovery_up_does_not_turn_it_on() {
    let house = House::open().await;
    house.state().account.insert(
        SECRET.to_owned(),
        json!({ "encrypted": { "gone": { "iv": "AAAA", "ciphertext": "AAAA", "mac": "AAAA" } } }),
    );
    let (phone, _) = house.first().await;
    assert_eq!(phone.catcher.state().await, on(false, false, false, false));
    let rest = phone.catcher.after_set_up().await;
    phone.catcher.finish(rest).await;
    assert_eq!(house.log(), ["secret off"]);
    assert_eq!(phone.catcher.state().await, Catching::Off);
}

/// A stored device that no key here opens is not replaced before the user said so.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_device_nobody_can_open_is_only_replaced_after_a_yes() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let stored = house.stored_id();
    // Turned off by an app that left the stored device where it was.
    house
        .state()
        .account
        .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
    let other = house.another("SECOND", &recovery_key).await;
    house.log();
    let outcome = other
        .catcher
        .handle(CatchCmd::On {
            key: recovery_key.clone(),
            may_lose: false,
        })
        .await;
    let CatchOutcome::Loses(key) = outcome else {
        panic!("not asked: {outcome:?}");
    };
    assert_eq!(key.as_str(), recovery_key.as_str());
    assert!(house.log().is_empty());
    assert_eq!(house.stored_id(), stored);
    let outcome = other
        .catcher
        .handle(CatchCmd::On {
            key,
            may_lose: true,
        })
        .await;
    assert!(matches!(outcome, CatchOutcome::On), "{outcome:?}");
    assert_eq!(house.log(), ["secret", "delete", "create"]);
    assert_eq!(other.catcher.state().await, FINE);
}

/// This device's key alone opens what is there, and the account has another one by now:
/// what waits is fetched with the old key, and the new stored device opens with the
/// account's.
#[tokio::test(flavor = "multi_thread")]
async fn what_only_this_devices_key_opens_is_fetched_before_the_accounts_key_takes_over() {
    let house = House::open().await;
    let (phone, recovery_key, message) = with_a_key_of_its_own(&house).await;
    phone.turns_on(&recovery_key).await;
    assert!(phone.reads(&message).await);
    assert_eq!(house.log(), ["read", "read", "read", "create"]);
    assert_eq!(phone.catcher.state().await, FINE);
    opens_with_the_accounts_key(&house, &phone, &recovery_key).await;
}

/// The same when the recovery key was entered on the device for another reason.
#[tokio::test(flavor = "multi_thread")]
async fn the_recovery_key_entered_again_loses_nothing_that_the_old_key_opens() {
    let house = House::open().await;
    let (phone, recovery_key, message) = with_a_key_of_its_own(&house).await;
    phone.catcher.after_recovery(&recovery_key).await;
    assert!(phone.reads(&message).await);
    assert_eq!(phone.catcher.state().await, FINE);
    opens_with_the_accounts_key(&house, &phone, &recovery_key).await;
}

/// The server does not take the stored device that would open with the account's key: the
/// old one stays, and this device keeps the key for it, but never makes another one with
/// it, which no recovery key would open.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_known_not_to_be_the_accounts_only_empties() {
    let house = House::open().await;
    let (phone, recovery_key, first) = with_a_key_of_its_own(&house).await;
    let old = house.stored_id();
    house.trouble(Trouble {
        no_create: true,
        ..Trouble::default()
    });
    let turn_on = || {
        phone.catcher.handle(CatchCmd::On {
            key: recovery_key.clone(),
            may_lose: false,
        })
    };
    let outcome = turn_on().await;
    assert!(matches!(outcome, CatchOutcome::Failed(_)), "{outcome:?}");
    assert!(phone.reads(&first).await);
    house.trouble(Trouble::default());
    // The recovery key is asked for again, and a logout is not said to be covered.
    let needs_key = on(true, false, true, false);
    assert_eq!(phone.catcher.state().await, needs_key);
    assert!(!phone.catcher.catches().await);
    house.log();
    assert!(phone.catcher.look().await.is_err());
    assert!(!house.log().contains(&"create"));
    assert_eq!(house.stored_id(), old);
    assert_eq!(phone.catcher.state().await, needs_key);
    let second = Sender::new().await.writes(&house, "!other:localhost").await;
    let outcome = turn_on().await;
    assert!(matches!(outcome, CatchOutcome::On), "{outcome:?}");
    assert!(phone.reads(&second).await);
    assert_eq!(phone.catcher.state().await, FINE);
    opens_with_the_accounts_key(&house, &phone, &recovery_key).await;
}

/// Another device deletes the stored device while it is being emptied. None is made in that
/// moment (it may have been turned off), and the user hears that nothing is caught.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_device_that_is_taken_away_meanwhile_is_not_said_to_be_on() {
    for with_its_own in [false, true] {
        let house = House::open().await;
        let (phone, recovery_key, message) = if with_its_own {
            with_a_key_of_its_own(&house).await
        } else {
            let (first, recovery_key) = house.first().await;
            first.turns_on(&recovery_key).await;
            let message = Sender::new().await.writes(&house, "!room:localhost").await;
            let phone = house.another("SECOND", &recovery_key).await;
            (phone, recovery_key, message)
        };
        house.trouble(Trouble {
            taken_away: true,
            ..Trouble::default()
        });
        house.log();
        let outcome = phone
            .catcher
            .handle(CatchCmd::On {
                key: recovery_key.clone(),
                may_lose: false,
            })
            .await;
        let at = format!("a key of its own: {with_its_own}");
        assert!(
            matches!(&outcome, CatchOutcome::Failed(why) if why == GONE),
            "{at}: {outcome:?}"
        );
        assert!(phone.reads(&message).await, "{at}");
        assert!(!house.log().contains(&"create"), "{at}");
        // Only a key that is known to be the account's makes another one by itself.
        let sure = !with_its_own;
        assert_eq!(phone.catcher.state().await, on(false, sure, true, false));
        assert_eq!(phone.catcher.look().await.is_ok(), sure, "{at}");
        assert_eq!(house.stored_id().is_some(), sure, "{at}");
        house.trouble(Trouble::default());
        phone.turns_on(&recovery_key).await;
        assert_eq!(phone.catcher.state().await, FINE, "{at}");
        opens_with_the_accounts_key(&house, &phone, &recovery_key).await;
        // Trying again by hand says the same.
        house.trouble(Trouble {
            taken_away: true,
            ..Trouble::default()
        });
        let outcome = phone.catcher.handle(CatchCmd::Again).await;
        assert!(
            matches!(&outcome, CatchOutcome::Failed(why) if why == GONE),
            "{at}: {outcome:?}"
        );
    }
}

/// Turned off by another device while it is being turned on here.
#[tokio::test(flavor = "multi_thread")]
async fn turned_off_elsewhere_while_it_is_turned_on_it_is_said_to_be_off() {
    for trouble in [
        Trouble {
            turned_off_after: true,
            ..Trouble::default()
        },
        Trouble {
            turned_off_meanwhile: true,
            ..Trouble::default()
        },
    ] {
        let house = House::open().await;
        let (phone, recovery_key) = house.first().await;
        if trouble.turned_off_meanwhile {
            // (While what a stored device holds is read, so one has to be there.)
            phone.turns_on(&recovery_key).await;
        }
        house.trouble(trouble);
        let outcome = phone
            .catcher
            .handle(CatchCmd::On {
                key: recovery_key.clone(),
                may_lose: false,
            })
            .await;
        assert!(
            matches!(&outcome, CatchOutcome::Failed(why) if why == OFF_MEANWHILE),
            "{outcome:?}"
        );
        assert_eq!(phone.catcher.state().await, Catching::Off);
    }
}

async fn opens_with_the_accounts_key(house: &House, phone: &Phone, recovery_key: &RecoveryKey) {
    let key = house.secret_with(recovery_key).unwrap();
    let stored = phone.catcher.stored().await.ok().flatten().unwrap();
    assert!(phone.catcher.open(&stored, &key).await.is_ok());
}

/// A device whose key alone opens the stored device that is there, with a message in it,
/// while the account's secret holds another key.
async fn with_a_key_of_its_own(house: &House) -> (Phone, RecoveryKey, serde_json::Value) {
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let bob = Sender::new().await;
    let message = bob.writes(house, "!room:localhost").await;
    // Another secret of the account, made by an app that left the stored device alone.
    let kept = {
        let mut state = house.state();
        let kept = (state.stored.clone(), state.waiting.clone());
        state
            .account
            .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
        state.stored = None;
        kept
    };
    let other = house.another("SECOND", &recovery_key).await;
    other.turns_on(&recovery_key).await;
    {
        let mut state = house.state();
        (state.stored, state.waiting) = kept;
    }
    assert!(!house.log().is_empty());
    (phone, recovery_key, message)
}

// ----- the key comes first ------------------------------------------------------------

/// The answer to a request about recovery, which has to come at once although the server
/// says nothing more about the feature.
async fn comes_at_once(seen: &mut crate::matrix::MatrixEventRx) -> RecoveryOutcome {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let MatrixEvent::Devices(DevicesEvent::Recovery { outcome, .. }) =
                seen.recv().await.expect("the worker")
            {
                return outcome;
            }
        }
    })
    .await
    .expect("the recovery key waits for the server")
}

/// What an earlier recovery left is cleared away after the user has the key, but before
/// anything the user asks for next.
#[tokio::test(flavor = "multi_thread")]
async fn the_recovery_key_does_not_wait_for_what_an_earlier_one_left_to_be_cleared_away() {
    use crate::matrix::devices::{Devices, DevicesCmd};
    use crate::matrix::{WorkerOptions, matrix_event_channel};
    let house = House::open().await;
    house.state().account.insert(
        SECRET.to_owned(),
        json!({ "encrypted": { "gone": { "iv": "AAAA", "ciphertext": "AAAA", "mac": "AAAA" } } }),
    );
    let phone = Phone::log_in(&house, "FIRST").await;
    let (events, mut seen) = matrix_event_channel();
    let mut devices = Devices::new(phone.client.clone(), events);
    devices.catch_messages(
        &phone.catcher.crypto,
        &WorkerOptions::app(SecretStoreMode::File, true),
    );
    house.trouble(Trouble {
        silent_secret: true,
        ..Trouble::default()
    });
    devices.handle(DevicesCmd::SetUpRecovery {
        request: 1,
        password: None,
    });
    let outcome = comes_at_once(&mut seen).await;
    assert!(
        matches!(outcome, RecoveryOutcome::Done { .. }),
        "{outcome:?}"
    );
}

/// Clearing away stands in line before the user has the key: turning the feature on right
/// after is not undone by it.
#[tokio::test(flavor = "multi_thread")]
async fn turned_on_right_after_recovery_was_set_up_it_stays_on() {
    let house = House::open().await;
    house.state().account.insert(
        SECRET.to_owned(),
        json!({ "encrypted": { "gone": { "iv": "AAAA", "ciphertext": "AAAA", "mac": "AAAA" } } }),
    );
    let (phone, recovery_key) = house.first().await;
    for busy in [false, true] {
        // Also where the lane is held by something else at that moment.
        let held = if busy {
            Some(phone.catcher.lane().await)
        } else {
            None
        };
        let rest = phone.catcher.after_set_up().await;
        let turning_on = {
            let (catcher, key) = (phone.catcher.clone(), recovery_key.clone());
            tokio::spawn(async move {
                catcher
                    .handle(CatchCmd::On {
                        key,
                        may_lose: true,
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(held);
        phone.catcher.finish(rest).await;
        let outcome = turning_on.await.unwrap();
        assert!(matches!(outcome, CatchOutcome::On), "{outcome:?}");
        assert_eq!(phone.catcher.state().await, FINE, "busy: {busy}");
    }
}

/// A new recovery key on a device that starts over: the stored device that is given up,
/// and the one in its place, come after the user has the key.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_does_not_wait_for_the_stored_device() {
    use crate::matrix::devices::{Devices, DevicesCmd};
    use crate::matrix::{WorkerOptions, matrix_event_channel};
    let house = House::open().await;
    let (phone, old) = house.first().await;
    phone.turns_on(&old).await;
    let other = house.another("SECOND", &old).await;
    let (events, mut seen) = matrix_event_channel();
    let mut devices = Devices::new(other.client.clone(), events);
    devices.catch_messages(
        &other.catcher.crypto,
        &WorkerOptions::app(SecretStoreMode::File, true),
    );
    house.trouble(Trouble {
        silent_delete: true,
        ..Trouble::default()
    });
    devices.handle(DevicesCmd::ResetRecoveryKey {
        request: 1,
        may_lose: true,
    });
    let outcome = comes_at_once(&mut seen).await;
    let RecoveryOutcome::Done { key, old_key_left } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(!old_key_left);
    assert!(
        house.secret_with(&key).is_some(),
        "locked with the new key already"
    );
    assert!(house.secret_with(&old).is_none());
}

/// Where the feature's secret cannot be put under the new recovery key in time, the user
/// has the key all the same, and is told that the old one still opens something.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_comes_also_when_the_features_secret_stays_behind() {
    let house = House::open().await;
    let (mut phone, old) = house.first().await;
    phone.turns_on(&old).await;
    let stored = house.stored_id();
    phone.catcher.limits.request = Duration::from_secs(1);
    house.trouble(Trouble {
        silent_secret_writes: true,
        ..Trouble::default()
    });
    let made = tokio::time::timeout(Duration::from_secs(20), new_recovery_key(&phone, false));
    let RecoveryOutcome::Done {
        key: new,
        old_key_left,
    } = made.await.expect("the recovery key waits for the server")
    else {
        panic!("no new recovery key");
    };
    assert!(old_key_left);
    assert!(house.secret_with(&old).is_some());
    house.trouble(Trouble::default());
    phone.catcher.limits.request = Duration::from_secs(5);
    assert_eq!(phone.catcher.state().await, on(true, true, false, false));
    // It goes on catching, and the new recovery key puts it right.
    assert!(phone.catcher.look().await.is_ok());
    assert_eq!(house.stored_id(), stored);
    phone.turns_on(&new).await;
    assert!(house.secret_with(&new).is_some());
    assert!(house.secret_with(&old).is_none());
    assert_eq!(phone.catcher.state().await, FINE);
}

// ----- the question before a logout ---------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_logout_is_only_said_to_be_covered_where_the_recovery_key_fetches_what_comes() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    assert!(!phone.catcher.catches().await, "off");
    phone.turns_on(&recovery_key).await;
    phone.look_around().await;
    assert!(phone.catcher.catches().await);
    // A device that never took it up is covered as well.
    let other = house.another("SECOND", &recovery_key).await;
    assert!(other.catcher.catches().await);
    // The stored device is missing.
    let stored = house.state().stored.take();
    assert!(!phone.catcher.catches().await);
    house.state().stored = stored;
    assert!(phone.catcher.catches().await);
    // The server says nothing of use.
    house.trouble(Trouble {
        unsupported: true,
        ..Trouble::default()
    });
    assert!(!phone.catcher.catches().await);
    house.trouble(Trouble::default());
    // The secret was left under an earlier recovery key.
    let RecoveryOutcome::Done { .. } = reset_key(&phone.client).await else {
        panic!("no new recovery key");
    };
    assert!(!phone.catcher.catches().await);
}

// ----- not a login --------------------------------------------------------------------

/// It is no session, cannot verify anyone, answers no question for a message key and
/// writes to nobody.
#[tokio::test(flavor = "multi_thread")]
async fn the_stored_device_never_counts_as_another_device_of_the_account() {
    use crate::matrix::{devices, unwedge, verify};
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    phone.look_around().await;
    let me = phone.client.user_id().unwrap();
    let encryption = phone.client.encryption();
    let all = encryption.get_user_devices(me).await.unwrap();
    let stored = all
        .devices()
        .find(|device| device.is_dehydrated())
        .expect("the SDK knows of it");
    assert!(stored.is_verified(), "signed by the account");
    assert_eq!(verify::own_devices(&phone.client).await, (1, false));
    assert!(!verify::can_ask_for_keys(&phone.client).await);
    let sender = unwedge::Candidate {
        sender: me.to_owned(),
        sender_key: stored.curve25519_key().unwrap().to_base64(),
    };
    assert!(
        unwedge::resolve_local_device(&phone.client, &sender)
            .await
            .is_none()
    );
    // The server lists it with the logins; the list of sessions does not.
    let budget = Duration::from_secs(30);
    let list = devices::list(
        &phone.client,
        &Door::default(),
        &mut Default::default(),
        budget,
    )
    .await
    .unwrap();
    assert_eq!(list.sessions.len(), 1);
    assert!(list.sessions[0].current);
    // A second login counts everywhere.
    let _second = house.another("SECOND", &recovery_key).await;
    phone.look_around().await;
    assert_eq!(verify::own_devices(&phone.client).await, (2, true));
    assert!(verify::can_ask_for_keys(&phone.client).await);
}

// ----- by itself, and its end ---------------------------------------------------------

/// Looks right after the start, and when the account's data changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_made_elsewhere_is_noticed_as_it_comes_with_the_sync() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let _listening = phone.catcher.listen();
    let asked = house.asked();
    let looking = tokio::spawn(phone.catcher.clone().look_after());
    // The look at the start is over before the change is made, or it could find the change
    // without the sync. It has the lane from before its first request until its end.
    tokio::time::timeout(Duration::from_secs(20), async {
        while house.asked() == asked {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it looks at the start");
    drop(phone.catcher.lane().await);
    assert!(phone.catcher.own_key().await.ok().flatten().is_some());
    turned_off_elsewhere(&house);
    phone.look_around().await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while phone.catcher.own_key().await.ok().flatten().is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the key is let go of");
    assert_eq!(house.stored_id(), None);
    looking.abort();
}

/// While the stored device is being emptied (a server that never answers), the session
/// ends: nothing keeps the profile's stores open.
#[tokio::test(flavor = "multi_thread")]
async fn the_stores_close_at_the_end_of_a_session_also_in_the_middle_of_a_fetch() {
    use crate::matrix::{WorkerOptions, devices::Devices, matrix_event_channel, session};
    let house = House::open().await;
    let (first, recovery_key) = house.first().await;
    first.turns_on(&recovery_key).await;
    let (paths, client, crypto) = session::test_profile(house.url(), "dehydrated-closed").await;
    client
        .encryption()
        .recovery()
        .recover(recovery_key.as_str())
        .await
        .unwrap();
    let (events, mut seen) = matrix_event_channel();
    let mut devices = Devices::new(client.clone(), events);
    devices.catch_messages(&crypto, &WorkerOptions::app(SecretStoreMode::File, true));
    house.log();
    house.trouble(Trouble {
        silent: true,
        ..Trouble::default()
    });
    let fetching = tokio::spawn(devices.after_recovery(recovery_key.clone()));
    tokio::time::timeout(Duration::from_secs(20), async {
        while house.log().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("it is being emptied");
    assert!(seen.try_recv().is_ok());
    // As the session's loop does it: its tasks go, then the client.
    fetching.abort();
    devices.stop();
    drop(devices);
    assert!(
        session::test_profile_closes(client, &paths).await,
        "a store stayed open"
    );
    // The SDK's own tasks may hold the client a moment longer, its files closed.
    tokio::time::timeout(Duration::from_secs(10), async {
        while crypto.is_open() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the store goes with the client");
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_has_nothing_to_do_with_it() {
    use crate::matrix::{WorkerOptions, devices::Devices, matrix_event_channel};
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    phone.turns_on(&recovery_key).await;
    let before = house.asked();
    let (events, _seen) = matrix_event_channel();
    let mut devices = Devices::new(phone.client.clone(), events);
    devices.catch_messages(
        &phone.catcher.crypto,
        &WorkerOptions::agent(SecretStoreMode::File),
    );
    devices.after_recovery(recovery_key.clone()).await;
    assert_eq!(house.asked(), before);
}

// ----- two copies of one message key --------------------------------------------------

mod copies {
    //! Whose copy of a message key stays, and which part of it.
    use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
    use matrix_sdk::ruma::{RoomId, UserId, device_id};
    use matrix_sdk_base::crypto::olm::{
        KnownSenderData, PickledInboundGroupSession, SenderData, SenderDataType,
    };
    use matrix_sdk_base::crypto::store::MemoryStore;
    use matrix_sdk_base::crypto::{EncryptionSettings, OlmMachine};

    use super::*;

    const ROOM: &str = "!room:localhost";

    /// A message key as its sender has it, from its first message and from its fifth on.
    async fn early_and_late() -> (InboundGroupSession, InboundGroupSession) {
        let room = <&RoomId>::try_from(ROOM).unwrap();
        let sender =
            OlmMachine::new(<&UserId>::try_from(house::BOB).unwrap(), device_id!("BOBS")).await;
        sender
            .share_room_key(room, std::iter::empty(), EncryptionSettings::default())
            .await
            .unwrap();
        let plain = Raw::<AnyMessageLikeEventContent>::from_json_string("{}".to_owned()).unwrap();
        let sent = sender
            .encrypt_room_event_raw(room, "m.room.message", &plain)
            .await
            .unwrap();
        let session_id = sent
            .content
            .get_field::<String>("session_id")
            .unwrap()
            .unwrap();
        let early = sender
            .store()
            .get_inbound_group_session(room, &session_id)
            .await
            .unwrap()
            .unwrap();
        let late = InboundGroupSession::from_export(&early.export_at_index(5).await).unwrap();
        (
            as_direct(&early, SenderDataType::UnknownDevice).await,
            as_direct(&late, SenderDataType::UnknownDevice).await,
        )
    }

    fn known(trust: SenderDataType) -> SenderData {
        let known = KnownSenderData {
            user_id: <&UserId>::try_from(house::BOB).unwrap().to_owned(),
            device_id: Some(device_id!("BOBS").to_owned()),
            master_key: Box::new(
                matrix_sdk_base::crypto::vodozemac::Ed25519SecretKey::new().public_key(),
            ),
        };
        match trust {
            SenderDataType::SenderVerified => SenderData::SenderVerified(known),
            SenderDataType::SenderUnverified => SenderData::SenderUnverified(known),
            _ => SenderData::unknown(),
        }
    }

    async fn with(
        session: &InboundGroupSession,
        change: impl FnOnce(&mut PickledInboundGroupSession),
    ) -> InboundGroupSession {
        let mut pickle = session.pickle().await;
        change(&mut pickle);
        InboundGroupSession::from_pickle(pickle).unwrap()
    }

    /// Came straight from its sender, of whom this much is known.
    async fn as_direct(
        session: &InboundGroupSession,
        trust: SenderDataType,
    ) -> InboundGroupSession {
        with(session, |pickle| {
            pickle.imported = false;
            pickle.forwarder_data = None;
            pickle.sender_data = known(trust);
        })
        .await
    }

    /// Came out of a file or a backup.
    async fn as_imported(
        session: &InboundGroupSession,
        trust: SenderDataType,
    ) -> InboundGroupSession {
        with(session, |pickle| {
            pickle.imported = true;
            pickle.sender_data = known(trust);
        })
        .await
    }

    async fn kept(
        ours: &InboundGroupSession,
        new: &InboundGroupSession,
    ) -> Option<InboundGroupSession> {
        merged(ours, new)
            .await
            .unwrap_or_else(|_| panic!("could not be merged"))
    }

    #[tokio::test]
    async fn the_copy_that_starts_earlier_wins_and_an_equal_or_later_one_changes_nothing() {
        let (early, late) = early_and_late().await;
        let best = kept(&late, &early).await.expect("the earlier one is taken");
        assert_eq!(best.first_known_index(), 0);
        assert!(!best.backed_up(), "the backup has a later one, if any");
        assert!(kept(&early, &late).await.is_none());
        assert!(kept(&early, &early.clone()).await.is_none());
    }

    #[tokio::test]
    async fn a_better_known_sender_is_taken_over_without_losing_the_earlier_start() {
        let (early, late) = early_and_late().await;
        let late = as_direct(&late, SenderDataType::SenderVerified).await;
        let best = kept(&early, &late).await.expect("its sender is known now");
        assert_eq!(best.first_known_index(), 0);
        assert_eq!(best.sender_data_type(), SenderDataType::SenderVerified);
        // The other way round: the earlier start is taken, what is known of ours stays.
        let best = kept(&late, &early)
            .await
            .expect("the earlier start is taken");
        assert_eq!(best.first_known_index(), 0);
        assert_eq!(best.sender_data_type(), SenderDataType::SenderVerified);
        assert!(!best.has_been_imported());
    }

    #[tokio::test]
    async fn a_key_straight_from_its_sender_never_gets_the_record_of_one_passed_on() {
        let (early, late) = early_and_late().await;
        // Ours starts later and is direct; the copy starts earlier, came by a file, and
        // claims a verified sender.
        let ours = as_direct(&late, SenderDataType::SenderUnverified).await;
        let copy = as_imported(&early, SenderDataType::SenderVerified).await;
        let best = kept(&ours, &copy)
            .await
            .expect("the earlier start is taken");
        assert_eq!(best.first_known_index(), 0);
        assert!(!best.has_been_imported());
        assert_eq!(best.sender_data_type(), SenderDataType::SenderUnverified);
        // With nothing to gain, ours stays as it is.
        let ours = as_direct(&early, SenderDataType::UnknownDevice).await;
        for copy in [
            &copy,
            &as_imported(&late, SenderDataType::SenderVerified).await,
        ] {
            assert!(kept(&ours, copy).await.is_none());
        }
    }

    #[tokio::test]
    async fn a_copy_that_does_not_fit_ours_is_not_taken() {
        let (ours, _) = early_and_late().await;
        let (stranger, _) = early_and_late().await;
        let stranger = as_direct(&stranger, SenderDataType::SenderVerified).await;
        assert!(kept(&ours, &stranger).await.is_none());
    }

    /// The whole way: a device that has a message key from its start on keeps it when the
    /// stored device was only given a later part (the SDK's own way loses it:
    /// `dehydrated_sdk`).
    #[tokio::test(flavor = "multi_thread")]
    async fn emptying_the_stored_device_never_makes_a_key_we_have_worse() {
        let house = House::open().await;
        let (phone, recovery_key) = house.first().await;
        phone.turns_on(&recovery_key).await;
        let bob = Sender::new().await;
        let message = bob.writes(&house, ROOM).await;
        let key = phone.catcher.own_key().await.ok().flatten().unwrap();
        let stored = phone.catcher.stored().await.ok().flatten().unwrap();
        let mut drain = phone.catcher.open(&stored, &key).await.ok().unwrap();
        assert!(drain.run(|_| ()).await.is_ok());
        assert_eq!(drain.count().keys, 1);
        drop(drain);
        assert!(phone.reads(&message).await);
        let room = <&RoomId>::try_from(ROOM).unwrap();
        let id = message["content"]["session_id"].as_str().unwrap();
        let ours = phone
            .store
            .get_inbound_group_session(room, id)
            .await
            .unwrap()
            .unwrap();
        assert!(!ours.backed_up() && !ours.has_been_imported());
        // Everything once more: no key is new, none is written again.
        let mut drain = phone.catcher.open(&stored, &key).await.ok().unwrap();
        assert!(drain.run(|_| ()).await.is_ok());
        assert_eq!(drain.count().keys, 0);
        drop(drain);
        // A device that has a later copy only gets the earlier start.
        let late = InboundGroupSession::from_export(&ours.export_at_index(5).await).unwrap();
        let other = MemoryStore::new();
        other
            .save_inbound_group_sessions(vec![late], None)
            .await
            .unwrap();
        phone
            .store
            .save_inbound_group_sessions(other.get_inbound_group_sessions().await.unwrap(), None)
            .await
            .unwrap();
        assert!(!phone.reads(&message).await);
        let mut drain = phone.catcher.open(&stored, &key).await.ok().unwrap();
        assert!(drain.run(|_| ()).await.is_ok());
        assert_eq!(drain.count().keys, 1);
        drop(drain);
        assert!(phone.reads(&message).await);
    }
}
