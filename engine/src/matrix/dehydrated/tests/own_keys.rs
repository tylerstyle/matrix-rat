//! What a session does once at its start about this device's own keys on the server
//! (`matrix::own_keys`), in a whole app on the made-up server.

use std::time::Duration;

use super::house::{APP, House, Trouble};
use super::start::{App, ends, goes_on};
use crate::matrix::{MatrixEvent, MatrixEventRx, OwnKeys, SecretStoreMode, WorkerOptions};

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
/// once. After that nothing is sent, nor said.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_the_server_lost_are_sent_again_once_at_the_next_start() {
    let house = House::open().await;
    let (app, own) = closed(&house, "keys-lost").await;
    house.state().devices.remove(APP);
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::SentAgain), "{all:?}");
    ends(handle, events).await;
    {
        let state = house.state();
        assert_eq!(state.sent_keys.len(), 1);
        assert_eq!(state.sent_keys[0]["keys"], own["keys"], "the same device");
        assert_eq!(state.devices[APP]["keys"], own["keys"]);
    }
    for _ in 0..2 {
        let (handle, mut events) = app.starts();
        assert_eq!(told(&house, &mut events, 8).await, [OwnKeys::There]);
        ends(handle, events).await;
    }
    assert_eq!(house.state().sent_keys.len(), 1, "not again");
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

/// The server says no: nothing more is sent, and the user is to be told.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_the_server_does_not_take_again_are_lost() {
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-refused").await;
    house.state().devices.remove(APP);
    house.trouble(Trouble {
        no_device_keys: true,
        ..Trouble::default()
    });
    let (handle, mut events) = app.starts();
    let all = told(&house, &mut events, 12).await;
    assert_eq!(all.last(), Some(&OwnKeys::Lost), "{all:?}");
    assert_eq!(house.state().sent_keys.len(), 1, "once");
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

/// It says no, or nothing at all, when it is asked: that is no sign of anything, also where the
/// keys are gone. The next start asks again.
#[tokio::test(flavor = "multi_thread")]
async fn without_an_answer_nothing_is_said_and_nothing_is_sent() {
    let refuses = Trouble {
        no_keys: true,
        ..Trouble::default()
    };
    let silent = Trouble {
        silent_keys: true,
        ..Trouble::default()
    };
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-unanswered").await;
    house.state().devices.remove(APP);
    for trouble in [refuses, silent] {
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

/// The server takes the keys and does not show them (it may only be slow): that is not called
/// mended, nor lost, and they are not sent twice.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_do_not_show_up_are_neither_mended_nor_lost() {
    let house = House::open().await;
    let (app, _) = closed(&house, "keys-dropped").await;
    house.state().devices.remove(APP);
    house.trouble(Trouble {
        drops_device_keys: true,
        ..Trouble::default()
    });
    let (handle, mut events) = app.starts_with(WorkerOptions {
        // (Over long before the last sync.)
        sign_pauses: &[Duration::ZERO; 3],
        ..WorkerOptions::agent(SecretStoreMode::File)
    });
    let mut all = told(&house, &mut events, 12).await;
    all.retain(|own| *own != OwnKeys::There);
    assert_eq!(all, [OwnKeys::Gone]);
    assert_eq!(house.state().sent_keys.len(), 1);
    ends(handle, events).await;
}
