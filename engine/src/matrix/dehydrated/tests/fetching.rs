//! After a login the recovery key opens the stored device, and the keys of the messages that came
//! meanwhile are fetched: to the end of the list, before the device is replaced, and by a device
//! that the account has signed.

use super::*;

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
