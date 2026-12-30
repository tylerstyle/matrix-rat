use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::ruma::{RoomId, owned_user_id};
use matrix_sdk_ui::eyeball_im::Vector;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use super::{BridgeFetcher, FetcherAliveGuard, PendingGuard, PendingMark, SLIDING_SYNC_CONN_ID};
use crate::matrix::MatrixEvent;
use crate::matrix::bridge::{BridgeStates, clear_known_bridge_shields};
use crate::matrix::left::LeftRooms;
use crate::model::{Message, Shield};
use crate::rt;

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetcher_serializes_coalesces_suppresses_while_pending_and_fails_closed() {
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::spaces::fake;

    let r_bridged = "!bridged:localhost";
    let r_plain = "!plain:localhost";
    let r_fail = "!fail:localhost";
    let rooms = json!({
        "join": {
            r_bridged: fake::joined(false, vec![]),
            r_plain: fake::joined(false, vec![]),
            r_fail: fake::joined(false, vec![]),
        }
    });

    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let msc4186_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let active_c = active.clone();
    let max_c = max_active.clone();
    let bodies_c = msc4186_bodies.clone();
    let gate_c = gate.clone();

    let server = fake::Server::answering(
        rooms,
        Box::new(move |req| {
            if req.path == "/_matrix/client/versions" {
                return Some(fake::Reply::Json(
                    json!({
                        "versions": ["v1.11"],
                        "unstable_features": { "org.matrix.simplified_msc3575": true }
                    })
                    .to_string(),
                ));
            }
            if req.method == "POST"
                && req.path == "/_matrix/client/unstable/org.matrix.simplified_msc3575/sync"
            {
                let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                max_c.fetch_max(now, Ordering::SeqCst);
                let (lock, cv) = &*gate_c;
                let mut released = lock.lock().unwrap();
                while !*released {
                    let (guard, timeout) =
                        cv.wait_timeout(released, Duration::from_secs(5)).unwrap();
                    released = guard;
                    if timeout.timed_out() {
                        break;
                    }
                }
                drop(released);
                std::thread::sleep(Duration::from_millis(20));
                let body: Value = serde_json::from_str(&req.body).unwrap();
                bodies_c.lock().unwrap().push(body.clone());
                let subs = body["room_subscriptions"].as_object().unwrap();
                let reply = if subs.contains_key(r_bridged) {
                    fake::Reply::Json(
                        json!({
                            "pos": "p1",
                            "rooms": {
                                r_bridged: {
                                    "initial": true,
                                    "required_state": [
                                        fake::state(
                                            "m.bridge",
                                            "test://signal/1",
                                            json!({
                                                "bridgebot": "@signalbot:localhost",
                                                "protocol": { "id": "signal", "displayname": "Signal" }
                                            }),
                                        )
                                    ]
                                }
                            }
                        })
                        .to_string(),
                    )
                } else if subs.contains_key(r_plain) {
                    fake::Reply::Json(
                        json!({
                            "pos": "p2",
                            "rooms": { r_plain: { "initial": true, "required_state": [] } }
                        })
                        .to_string(),
                    )
                } else {
                    fake::Reply::Status(
                        500,
                        json!({ "errcode": "M_UNKNOWN", "error": "server error" }).to_string(),
                    )
                };
                active_c.fetch_sub(1, Ordering::SeqCst);
                return Some(reply);
            }
            None
        }),
    )
    .await;

    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let own_refresh = Arc::new(watch::Sender::new(0u64));
    let mut own_rx = own_refresh.subscribe();
    let states = BridgeStates::default();
    let mut tasks = rt::JoinSet::new();
    let fetcher = states.start_fetcher(client.clone(), left, tx, own_refresh.clone(), &mut tasks);

    // Queue 3 rooms rapidly plus a duplicate request for r_bridged while the server
    // holds the first response behind `gate`.
    fetcher.request(r_bridged);
    fetcher.request(r_plain);
    fetcher.request(r_fail);
    fetcher.request(r_bridged);

    // Synchronously pending before HTTP completes -> clear_known_bridge_shields stays quiet.
    let plain_room = client.get_room(&RoomId::parse(r_plain).unwrap()).unwrap();
    let pending_info = states.for_room(&plain_room).await;
    assert!(pending_info.pending);
    let mut msgs = vec![
        Message {
            id: "m1".into(),
            shield: Some(Shield::SenderMismatch),
            ..Message::default()
        },
        Message {
            id: "m2".into(),
            shield: Some(Shield::UnverifiedDevice),
            ..Message::default()
        },
    ];
    clear_known_bridge_shields(
        &plain_room,
        &mut msgs,
        &Vector::new(),
        &pending_info,
        &states,
    )
    .await;
    assert_eq!(msgs[0].shield, None, "pending room must not flash ⚠");
    assert_eq!(
        msgs[1].shield,
        Some(Shield::UnverifiedDevice),
        "pending must never hide other shields"
    );

    // Release the mock server so the serialized worker drains all 3 rooms.
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }

    // Wait until all 3 serialized fetches settle.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let _ = own_rx.borrow_and_update();
            let done = {
                let cache = states.lock();
                cache.pending.is_empty() && cache.queue.is_empty()
            };
            if done {
                break;
            }
            own_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("fetches settled");

    // M2: strictly serialized on the single shared conn_id, duplicate coalesced.
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    let bodies = msc4186_bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 3, "duplicate room request must coalesce");
    for body in &bodies {
        assert_eq!(body["conn_id"], SLIDING_SYNC_CONN_ID);
        assert!(body.get("extensions").is_none());
        assert!(body.get("lists").is_none());
        let sub = body["room_subscriptions"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        assert_eq!(sub["timeline_limit"], 0);
        let req_state = sub["required_state"].as_array().unwrap();
        assert!(req_state.contains(&json!(["m.bridge", "*"])));
        assert!(req_state.contains(&json!(["uk.half-shot.bridge", "*"])));
    }

    // Settled bridged room reports Signal + bot and emitted RoomBridges.
    let bridged_room = client.get_room(&RoomId::parse(r_bridged).unwrap()).unwrap();
    let bridged_info = states.for_room(&bridged_room).await;
    assert!(!bridged_info.pending);
    assert_eq!(bridged_info.networks, vec!["Signal"]);
    assert_eq!(
        bridged_info.bots,
        vec![owned_user_id!("@signalbot:localhost")]
    );
    let mut saw_signal = false;
    while let Ok(ev) = rx.try_recv() {
        if let MatrixEvent::RoomBridges { room_id, networks } = ev
            && room_id == r_bridged
            && networks == vec!["Signal".to_owned()]
        {
            saw_signal = true;
        }
    }
    assert!(saw_signal, "expected RoomBridges([Signal]) event");

    // Settled plain (unbridged) room fails closed (keeps ⚠).
    let settled_plain = states.for_room(&plain_room).await;
    assert!(!settled_plain.pending);
    assert!(settled_plain.bots.is_empty());
    let mut plain_msgs = vec![Message {
        id: "m1".into(),
        shield: Some(Shield::SenderMismatch),
        ..Message::default()
    }];
    clear_known_bridge_shields(
        &plain_room,
        &mut plain_msgs,
        &Vector::new(),
        &settled_plain,
        &states,
    )
    .await;
    assert_eq!(plain_msgs[0].shield, Some(Shield::SenderMismatch));

    // Failed lookup fails closed (pending == false, keeps ⚠) and stays uncached for retry.
    let fail_room = client.get_room(&RoomId::parse(r_fail).unwrap()).unwrap();
    let settled_fail = states.for_room(&fail_room).await;
    assert!(!settled_fail.pending);
    assert!(!states.lock().fetched.contains_key(r_fail));
    let mut fail_msgs = vec![Message {
        id: "m1".into(),
        shield: Some(Shield::SenderMismatch),
        ..Message::default()
    }];
    clear_known_bridge_shields(
        &fail_room,
        &mut fail_msgs,
        &Vector::new(),
        &settled_fail,
        &states,
    )
    .await;
    assert_eq!(fail_msgs[0].shield, Some(Shield::SenderMismatch));

    tasks.abort_all();
}

/// However a lookup ends, its room is no longer pending and the open timelines are
/// woken; one that is queued again leaves both, and one that already took the mark off
/// does not take off that of a lookup asked for since.
#[test]
fn a_lookup_that_ends_in_any_way_wakes_the_timelines() {
    const ROOM: &str = "!r1:localhost";
    let states = BridgeStates::default();
    let own_refresh = Arc::new(watch::Sender::new(0u64));
    let ended = |mark: Option<PendingMark>| {
        states.lock().pending.insert(ROOM.to_owned());
        let before = *own_refresh.borrow();
        let mut guard = PendingGuard::new(&states, &own_refresh, ROOM.to_owned());
        if let Some(mark) = mark {
            guard.mark = mark;
        }
        drop(guard);
        (
            states.lock().pending.contains(ROOM),
            *own_refresh.borrow() - before,
        )
    };
    // Early, by a panic or by an abort.
    assert_eq!(ended(None), (false, 1));
    assert_eq!(ended(Some(PendingMark::Cleared)), (true, 1));
    assert_eq!(ended(Some(PendingMark::Requeued)), (true, 0));
}

/// A4-5(a): If the bridge fetch loop panics while rooms are queued, `FetcherAliveGuard`
/// fails closed: all queued rooms' `pending` flags clear, `own_refresh` bumps so open
/// timelines stop suppressing `Shield::SenderMismatch` (`⚠`), and new `request()` calls
/// while the fetch loop is down do not set `pending = true`.
#[tokio::test]
async fn fetch_loop_panic_clears_pending_fail_closed() {
    use matrix_sdk::ruma::room_id;

    use crate::matrix::spaces::fake;

    let server = fake::Server::start(json!({
        "join": {
            "!r1:localhost": fake::joined(false, vec![]),
            "!r2:localhost": fake::joined(false, vec![]),
            "!r3:localhost": fake::joined(false, vec![]),
        }
    }))
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let states = BridgeStates::default();
    let own_refresh = Arc::new(watch::Sender::new(0u64));
    let refresh_rx = own_refresh.subscribe();
    let notify = Arc::new(Notify::new());
    let fetcher = BridgeFetcher {
        states: states.clone(),
        client: client.clone(),
        left: left.clone(),
        notify: notify.clone(),
        own_refresh: own_refresh.clone(),
    };

    // Queue two rooms before the fetch loop panics.
    fetcher.request("!r1:localhost");
    fetcher.request("!r2:localhost");
    assert!(
        states
            .for_room(&client.get_room(room_id!("!r1:localhost")).unwrap())
            .await
            .pending
    );
    assert!(
        states
            .for_room(&client.get_room(room_id!("!r2:localhost")).unwrap())
            .await
            .pending
    );

    // Simulate the fetch loop task holding `FetcherAliveGuard` and panicking.
    let s = states.clone();
    let r = own_refresh.clone();
    let handle = tokio::spawn(async move {
        let _alive = FetcherAliveGuard {
            states: s,
            own_refresh: r,
        };
        panic!("synthetic bridge fetch_loop panic");
    });
    assert!(handle.await.unwrap_err().is_panic());

    // Fail-closed: both queued rooms now report `pending == false`, queue is empty,
    // `own_refresh` was bumped, and requesting a third room does not suppress shields.
    assert!(
        !states
            .for_room(&client.get_room(room_id!("!r1:localhost")).unwrap())
            .await
            .pending
    );
    assert!(
        !states
            .for_room(&client.get_room(room_id!("!r2:localhost")).unwrap())
            .await
            .pending
    );
    assert!(refresh_rx.has_changed().unwrap());

    fetcher.request("!r3:localhost");
    assert!(
        !states
            .for_room(&client.get_room(room_id!("!r3:localhost")).unwrap())
            .await
            .pending,
        "new rooms must fail closed (pending=false) while bridge fetcher is dead"
    );

    // Marking fetcher alive again restores queueing and bumps lag_epoch.
    let prev_lag = states.lag_epoch();
    states.mark_fetcher_alive(&own_refresh);
    assert_eq!(states.lag_epoch(), prev_lag + 1);
    fetcher.request("!r3:localhost");
    assert!(
        states
            .for_room(&client.get_room(room_id!("!r3:localhost")).unwrap())
            .await
            .pending
    );
}
