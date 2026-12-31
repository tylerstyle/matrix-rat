//! Another app changed something while this device was away: turned the feature or recovery off,
//! made a new recovery key or a new identity. What nobody can open any more goes, a device that
//! cannot judge that leaves everything as it is, and one that has no key for it asks for the
//! recovery key.

use super::*;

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
