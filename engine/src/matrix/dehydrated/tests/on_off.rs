//! Turning it on and off: what is written on the server and in which order, what is left when a
//! step fails, and what is there when another device turned it on again meanwhile.

use super::*;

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

/// A server that answers with an error is there, and what it says of this is not known.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_gone_is_told_from_one_that_does_not_say() {
    let house = House::open().await;
    let (phone, recovery_key) = house.first().await;
    house.trouble(Trouble {
        expired: true,
        ..Trouble::default()
    });
    assert_eq!(phone.catcher.state().await, Catching::Unknown);
    let fetched = |budget| Secret::fetch(&phone.client, budget);
    house.trouble(Trouble {
        silent_secret: true,
        ..Trouble::default()
    });
    let late = fetched(Duration::from_millis(50)).await.err();
    assert!(matches!(late, Some(Stopped::TooSlow)), "{late:?}");
    assert_eq!(Catching::not_known(Stopped::TooSlow), Catching::Unknown);

    // Gone while it is being turned on: each of the questions before anything is written says so.
    drop(house);
    assert_eq!(phone.catcher.state().await, Catching::Unreached);
    let gone = fetched(Duration::from_secs(30)).await.err();
    assert!(matches!(gone, Some(Stopped::Unreached)), "{gone:?}");
    let opened = phone.catcher.secret_store(&recovery_key).await.err();
    let command = CatchCmd::On {
        key: recovery_key,
        may_lose: false,
    };
    for outcome in [opened, Some(phone.catcher.handle(command).await)] {
        assert!(
            matches!(&outcome, Some(CatchOutcome::Failed(why)) if why.contains(crate::logsafe::NOT_REACHED)),
            "{outcome:?}"
        );
    }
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
