//! Keeping the stored device fresh: once a week it is emptied and replaced, by whichever device has
//! its key; and what happens where it is missing, or where the server does not take the new one.

use super::*;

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
