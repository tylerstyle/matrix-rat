//! The recovery key is set up, entered again, or replaced by a new one: the feature's secret comes
//! under it, nothing that only the old one opens is lost without a question, and turning the feature
//! off meanwhile holds. In the second half: the user has the key before the rest is done.

use super::*;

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
