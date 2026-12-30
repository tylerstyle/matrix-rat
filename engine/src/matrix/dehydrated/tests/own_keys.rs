//! What a session does once at its start about this device's own keys on the server
//! (`matrix::own_keys`), in a whole app on the made-up server.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::Notify;

use super::house::{APP, House, Phone, Trouble};
use super::start::{App, ends, goes_on};
use crate::matrix::direct::Door;
use crate::matrix::own_keys::{Found, Waits, after_start, look};
use crate::matrix::spaces::fake;
use crate::matrix::{
    MatrixEvent, MatrixEventRx, MatrixHandle, OwnKeys, SecretStoreMode, WorkerOptions,
};
use crate::rt;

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
/// once, and new one-time keys. After that nothing is sent, nor said. (Each answer to the sync
/// says that there are 50 one-time keys here, as an old one would. The new ones go out all the
/// same: they were made as the app said that none are left.)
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

/// A device whose keys the server has lost, with the signature of the account's identity on them.
async fn forgotten(house: &House) -> (Phone, serde_json::Value) {
    let (phone, _) = house.first().await;
    let mut state = house.state();
    let had = state.devices.remove("FIRST").unwrap();
    let signatures = had["signatures"][fake::ME].as_object();
    assert_eq!(signatures.unwrap().len(), 2, "its own and the identity's");
    state.sent_keys.clear();
    drop(state);
    (phone, had)
}

/// What came of one look.
#[derive(Debug, PartialEq)]
struct Looked {
    found: OwnKeys,
    /// So many times the keys were sent.
    sent: usize,
    /// So many one-time keys the server has, by the store.
    one_time_keys: u64,
    /// The SDK was told to send what it has queued.
    hurried: bool,
}

/// One look of `phone`, whose page may write as long as `may_write` was not asked more often
/// than that.
async fn looks(house: &House, phone: &Phone, may_write: usize, waits: Waits<'_>) -> Looked {
    let before = house.state().sent_keys.len();
    let hurry = Arc::new(Notify::new());
    let found = Found::new(Arc::default(), Arc::clone(&hurry));
    let asked = AtomicUsize::new(0);
    let fenced = || asked.fetch_add(1, Ordering::SeqCst) >= may_write;
    look(&phone.client, &phone.crypto, &fenced, &found, waits).await;
    let account = phone.store.load_account().await.unwrap().unwrap();
    let sent = house.state().sent_keys.len() - before;
    Looked {
        found: found.get(),
        sent,
        one_time_keys: account.uploaded_key_count(),
        hurried: rt::timeout(Duration::ZERO, hurry.notified()).await.is_ok(),
    }
}

/// Each question at once, and as long for an answer as it may take on a busy machine.
const AT_ONCE: Waits = Waits {
    pauses: &[Duration::ZERO; 3],
    answer: Duration::from_secs(10),
};

/// Another page can take the device and its store at any moment: this one writes nothing more
/// then, neither to the store nor to the server, and says nothing of what it found. Without that
/// the keys go out as they were, with the signature of the account's identity.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_has_lost_the_device_sends_and_stores_nothing() {
    let house = House::open().await;
    let (phone, had) = forgotten(&house).await;
    let looked = |found, sent, one_time_keys| Looked {
        found,
        sent,
        one_time_keys,
        hurried: sent > 0,
    };
    // By the time the server's answer is there.
    let now = looks(&house, &phone, 0, AT_ONCE).await;
    assert_eq!(now, looked(OwnKeys::There, 0, 50));
    // Between the store and the server.
    let now = looks(&house, &phone, 1, AT_ONCE).await;
    assert_eq!(now, looked(OwnKeys::Gone, 0, 0));
    let now = looks(&house, &phone, usize::MAX, AT_ONCE).await;
    assert_eq!(now, looked(OwnKeys::SentAgain, 1, 0));
    assert_eq!(house.state().devices["FIRST"], had);
}

/// The new one-time keys are hurried on their way once the device's own keys are there, and
/// not where these were refused. The end of the session is no word about the keys.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_hurried_after_keys_that_did_not_arrive() {
    for (status, found) in [
        (401, OwnKeys::There),
        (403, OwnKeys::Lost),
        (503, OwnKeys::Gone),
    ] {
        let house = House::open().await;
        let (phone, _) = forgotten(&house).await;
        house.trouble(Trouble {
            refuses_device_keys: Some(status),
            ..Trouble::default()
        });
        let now = looks(&house, &phone, usize::MAX, AT_ONCE).await;
        assert_eq!((now.found, now.sent), (found, 1), "{status}");
        assert!(!now.hurried, "{status}");
    }
}

/// The server takes the keys, and gives them out a while later: they are asked for again, and
/// not sent again.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_the_server_gives_out_late_are_waited_for() {
    let house = House::open().await;
    let (phone, _) = forgotten(&house).await;
    house.trouble(Trouble {
        slow_device_keys: 3,
        ..Trouble::default()
    });
    let now = looks(&house, &phone, usize::MAX, AT_ONCE).await;
    assert_eq!((now.found, now.sent), (OwnKeys::SentAgain, 1));
}

/// It took them, and then does not say whether it has them: nobody knows, and so nobody is told
/// to log out.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_the_server_took_and_says_nothing_of_are_not_called_lost() {
    let house = House::open().await;
    let (phone, _) = forgotten(&house).await;
    house.trouble(Trouble {
        drops_device_keys: true,
        no_keys_after: true,
        ..Trouble::default()
    });
    let now = looks(&house, &phone, usize::MAX, AT_ONCE).await;
    assert_eq!((now.found, now.sent), (OwnKeys::Gone, 1));
    assert_eq!(house.state().own_looks, 4, "each time that it may");
}

/// One answer that does not come takes a moment of the look and not all of it: whether the keys
/// arrived is still asked.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_never_comes_does_not_hold_up_the_look() {
    let soon = |trouble: Trouble| async move {
        let house = House::open().await;
        let (phone, _) = forgotten(&house).await;
        house.trouble(trouble);
        let waits = Waits {
            answer: Duration::from_secs(1),
            ..AT_ONCE
        };
        // (The SDK's own limit is 30 seconds.)
        let looking = looks(&house, &phone, usize::MAX, waits);
        let now = rt::timeout(Duration::from_secs(15), looking).await;
        let now = now.expect("it goes on without the answer");
        (now.found, now.sent)
    };
    let to_the_keys = Trouble {
        silent_device_keys: true,
        ..Trouble::default()
    };
    assert_eq!(soon(to_the_keys).await, (OwnKeys::SentAgain, 1));
    let to_the_question = Trouble {
        silent_keys: true,
        ..Trouble::default()
    };
    assert_eq!(soon(to_the_question).await, (OwnKeys::There, 0));
}

/// The account's identity has not signed this device. That is made good at the start, but not by
/// a page that has lost the device, nor for keys that the server does not have.
#[tokio::test(flavor = "multi_thread")]
async fn only_keys_that_the_server_has_are_signed_and_by_the_page_that_has_the_device() {
    let elsewhere = House::open().await;
    let _ = elsewhere.first().await;
    let others = elsewhere.state().devices["FIRST"].clone();
    let house = House::open().await;
    let (phone, _) = house.first().await;
    house.unsign("FIRST");
    phone.look_around().await;
    assert!(!phone.is_signed().await);
    let ours = house.state().devices["FIRST"].clone();
    let starts = async |keys: &serde_json::Value, fenced: bool| {
        house
            .state()
            .devices
            .insert("FIRST".to_owned(), keys.clone());
        let (signatures, _) = house.asked_about_keys();
        let (client, crypto) = (phone.client.clone(), phone.crypto.clone());
        let fenced = Arc::new(AtomicBool::new(fenced));
        let found = Found::new(Arc::default(), Arc::default());
        after_start(
            client,
            Door::default(),
            crypto,
            true,
            fenced,
            found.clone(),
            AT_ONCE,
        )
        .await;
        (found.get(), house.asked_about_keys().0 - signatures)
    };
    assert_eq!(starts(&others, false).await, (OwnKeys::Lost, 0));
    assert_eq!(starts(&ours, true).await, (OwnKeys::There, 0));
    assert_eq!(starts(&ours, false).await, (OwnKeys::There, 1));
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
        let looks = house.state().own_looks;
        let (handle, mut events) = app.starts();
        let asks = async {
            while house.state().own_looks == looks {
                goes_on(&house, 1).await;
            }
        };
        rt::timeout(Duration::from_secs(60), asks).await.unwrap();
        // It has asked by now, and has the answer if there is one.
        let all = told(&house, &mut events, 6).await;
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
