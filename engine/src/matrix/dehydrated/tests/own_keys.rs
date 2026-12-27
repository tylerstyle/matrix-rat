//! What a session does once at its start about this device's own keys on the server
//! (`matrix::own_keys`), in a whole app on the made-up server.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::house::{APP, House, Trouble};
use super::start::{App, ends, goes_on};
use crate::matrix::own_keys::{Found, after_start};
use crate::matrix::verify::tests::wait_for;
use crate::matrix::{
    MatrixEvent, MatrixEventRx, MatrixHandle, OwnKeys, SecretStoreMode, WorkerOptions,
};

/// Everything the app is told of its own keys while the server answers `syncs` more syncs, each
/// thing once.
async fn told(house: &House, events: &mut MatrixEventRx, syncs: usize) -> Vec<OwnKeys> {
    goes_on(house, syncs).await;
    let mut all = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let MatrixEvent::Security(now) = event {
            all.push(now.own_keys);
        }
    }
    all.dedup();
    all
}

/// The app, which does not wait between its questions whether the keys have arrived.
fn quick(app: &App) -> (MatrixHandle, MatrixEventRx) {
    app.starts_with(WorkerOptions {
        sign_pauses: &[Duration::ZERO; 3],
        ..WorkerOptions::agent(SecretStoreMode::File)
    })
}

/// An app that has logged in at `house` and was closed again, and the keys it sent.
async fn closed(house: &House, name: &str) -> (App, serde_json::Value) {
    let app = App::new(name);
    let (handle, mut events) = app.logs_in(house).await;
    assert_eq!(told(house, &mut events, 6).await, [OwnKeys::There]);
    ends(handle, events).await;
    let mut state = house.state();
    let sent = std::mem::take(&mut state.sent_keys);
    assert_eq!(sent.len(), 1, "a login sends them once");
    drop(state);
    (app, sent.into_iter().next().unwrap())
}

/// The server forgot the device, and its login is taken: the next start sends the same keys
/// once, and new one-time keys. After that nothing is sent, nor said.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_the_server_lost_are_sent_again_once_at_the_next_start() {
    let house = House::open().await;
    let (app, own) = closed(&house, "keys-lost").await;
    house.state().devices.remove(APP);
    let one_time_keys = house.state().one_time_keys;
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::SentAgain), "{all:?}");
    ends(handle, events).await;
    {
        let state = house.state();
        assert_eq!(state.one_time_keys, one_time_keys + 1);
        assert_eq!(state.sent_keys.len(), 1);
        assert_eq!(state.sent_keys[0]["keys"], own["keys"], "the same device");
        assert_eq!(state.devices[APP]["keys"], own["keys"]);
    }
    for _ in 0..2 {
        let (handle, mut events) = app.starts();
        assert_eq!(told(&house, &mut events, 8).await, [OwnKeys::There]);
        ends(handle, events).await;
    }
    let state = house.state();
    assert_eq!(state.sent_keys.len(), 1, "not again");
    assert_eq!(state.one_time_keys, one_time_keys + 1, "nor these");
}

/// The server has taken the keys, and its answer is lost: they are found there all the same.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_arrived_without_an_answer_are_there_again() {
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-unsure").await;
    house.state().devices.remove(APP);
    let one_time_keys = house.state().one_time_keys;
    house.trouble(Trouble {
        unsure_of_device_keys: true,
        ..Trouble::default()
    });
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::SentAgain), "{all:?}");
    ends(handle, events).await;
    let state = house.state();
    assert_eq!(state.one_time_keys, one_time_keys + 1);
}

/// Of a first login the server can say for a moment that it has no keys, as they are on their
/// way: it is not asked for them.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_login_is_not_taken_for_a_device_without_keys() {
    let house = House::open().await;
    house.trouble(Trouble {
        drops_device_keys: true,
        ..Trouble::default()
    });
    let app = App::new("keys-first");
    let (handle, mut events) = app.starts();
    App::asks_to_log_in(&house, &handle);
    assert_eq!(told(&house, &mut events, 12).await, [OwnKeys::There]);
    assert_eq!(house.state().sent_keys.len(), 1);
    ends(handle, events).await;
}

/// The server says no: nothing more is sent, and the user is to be told that only a new login
/// helps. That is said for a clear no alone: a server in trouble, or one that wants to be asked
/// later, gets them at the next start.
#[tokio::test(flavor = "multi_thread")]
async fn keys_are_called_lost_only_where_the_server_clearly_does_not_take_them() {
    for (status, last) in [
        (400, OwnKeys::Lost),
        (403, OwnKeys::Lost),
        (404, OwnKeys::Gone),
        (429, OwnKeys::Gone),
        (500, OwnKeys::Gone),
    ] {
        let house = House::open().await;
        let (app, _) = closed(&house, &format!("keys-refused-{status}")).await;
        house.state().devices.remove(APP);
        house.trouble(Trouble {
            refuses_device_keys: Some(status),
            ..Trouble::default()
        });
        let (handle, mut events) = quick(&app);
        let all = told(&house, &mut events, 12).await;
        assert_eq!(all.last(), Some(&last), "{status}: {all:?}");
        assert!(last == OwnKeys::Lost || !all.contains(&OwnKeys::Lost));
        assert_eq!(house.state().sent_keys.len(), 1, "{status}: once");
        ends(handle, events).await;
    }
}

/// The session ends in the middle of it: the app says that, and nothing of its keys.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_the_session_is_no_word_about_the_keys() {
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-ended").await;
    house.state().devices.remove(APP);
    house.trouble(Trouble {
        refuses_device_keys: Some(401),
        ..Trouble::default()
    });
    let (handle, mut events) = quick(&app);
    let mut all = Vec::new();
    wait_for(&mut events, "the end of the session", |event| {
        if let MatrixEvent::Security(now) = event {
            all.push(now.own_keys);
        }
        matches!(
            event,
            MatrixEvent::NeedLogin { .. } | MatrixEvent::NeedReauth { .. }
        )
    })
    .await;
    let told = [OwnKeys::Lost, OwnKeys::SentAgain];
    assert!(!all.iter().any(|own| told.contains(own)), "{all:?}");
    assert_eq!(house.state().sent_keys.len(), 1);
    ends(handle, events).await;
}

/// Another device's keys stand under the id of this one: they are left alone.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_sent_over_other_keys_under_the_same_id() {
    let house = House::open().await;
    let (app, own) = closed(&house, "keys-others").await;
    let elsewhere = House::open().await;
    let (_, other) = closed(&elsewhere, "keys-elsewhere").await;
    assert_ne!(own["keys"], other["keys"]);
    house.state().devices.insert(APP.to_owned(), other.clone());
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::Lost), "{all:?}");
    ends(handle, events).await;
    let state = house.state();
    assert!(state.sent_keys.is_empty());
    assert_eq!(state.devices[APP], other);
}

/// Another page has the device and its store by the time the server's answer is there: this one
/// writes nothing more, neither to the server nor to the store. Without that the keys go out as
/// they were, with the signature of the account's identity.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_has_lost_the_device_sends_and_stores_nothing() {
    let house = House::open().await;
    let (phone, _) = house.first().await;
    let had = house.state().devices.remove("FIRST").unwrap();
    let signatures = had["signatures"][phone.client.user_id().unwrap().as_str()].as_object();
    assert_eq!(signatures.unwrap().len(), 2, "its own and the identity's");
    let sent = house.state().sent_keys.len();
    // What it found, how many keys were sent, and how many one-time keys the server has by the
    // store.
    let looks = async |fenced: bool| {
        let found = Found::new(Arc::default(), Arc::default());
        let (client, crypto) = (phone.client.clone(), phone.crypto.clone());
        let fenced = Arc::new(AtomicBool::new(fenced));
        let pauses = [Duration::ZERO];
        after_start(client, crypto, true, fenced, found.clone(), &pauses).await;
        let account = phone.store.load_account().await.unwrap().unwrap();
        let more = house.state().sent_keys.len() - sent;
        (found.get(), more, account.uploaded_key_count())
    };
    assert_eq!(looks(true).await, (OwnKeys::Gone, 0, 50));
    assert_eq!(looks(false).await, (OwnKeys::SentAgain, 1, 0));
    assert_eq!(house.state().devices["FIRST"], had);
}

/// It says no, or that it could not ask, or nothing at all, when it is asked: that is no sign
/// of anything, also where the keys are gone. The next start asks again.
#[tokio::test(flavor = "multi_thread")]
async fn without_an_answer_nothing_is_said_and_nothing_is_sent() {
    let refuses = Trouble {
        no_keys: true,
        ..Trouble::default()
    };
    let unreached = Trouble {
        unreached_keys: true,
        ..Trouble::default()
    };
    let silent = Trouble {
        silent_keys: true,
        ..Trouble::default()
    };
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-unanswered").await;
    house.state().devices.remove(APP);
    for trouble in [refuses, unreached, silent] {
        house.trouble(trouble);
        let asked = house.asked_about_keys().1;
        let (handle, mut events) = app.starts();
        let all = told(&house, &mut events, 12).await;
        assert!(house.asked_about_keys().1 > asked);
        // (While the server is silent about keys there is no status at all.)
        assert!(all.iter().all(|own| *own == OwnKeys::There), "{all:?}");
        assert!(trouble.silent_keys || !all.is_empty());
        assert!(house.state().sent_keys.is_empty());
        ends(handle, events).await;
    }
    house.trouble(Trouble::default());
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::SentAgain), "{all:?}");
    ends(handle, events).await;
}

/// The server says that it has taken the keys, and clearly does not have them. They are not
/// sent twice.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_the_server_took_and_does_not_have_are_lost() {
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-dropped").await;
    house.state().devices.remove(APP);
    house.trouble(Trouble {
        drops_device_keys: true,
        ..Trouble::default()
    });
    let (handle, mut events) = quick(&app);
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::Lost), "{all:?}");
    assert_eq!(house.state().sent_keys.len(), 1);
    ends(handle, events).await;
}

/// It was in trouble as they were sent, and does not have them: that is no clear word. The next
/// start sends them again.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_a_server_in_trouble_did_not_take_go_with_the_next_start() {
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-trouble").await;
    house.state().devices.remove(APP);
    house.trouble(Trouble {
        drops_device_keys: true,
        unsure_of_device_keys: true,
        ..Trouble::default()
    });
    let (handle, mut events) = quick(&app);
    let mut all = told(&house, &mut events, 12).await;
    all.retain(|own| *own != OwnKeys::There);
    assert_eq!(all, [OwnKeys::Gone]);
    assert_eq!(house.state().sent_keys.len(), 1);
    ends(handle, events).await;
    house.trouble(Trouble::default());
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::SentAgain), "{all:?}");
    ends(handle, events).await;
}
