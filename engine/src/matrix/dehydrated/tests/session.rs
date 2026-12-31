//! The feature beside the rest of a session: what is said before a logout, the lists of devices
//! that the stored one is not in, the looks that come by themselves, the end of the session, and
//! `serve`, which has nothing to do with it.

use super::*;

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
