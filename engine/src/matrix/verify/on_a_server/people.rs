//! Verifying another person against a homeserver: the request in a direct chat, a second device
//! that answers it first, somebody who confirms before the comparison is over, and a chat that is
//! made for it. The other person is a plain SDK client, moved by hand.

use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, pin_mut};
use matrix_sdk::Client;
use matrix_sdk::encryption::verification::{
    SasState, VerificationRequest, VerificationRequestState,
};
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use tokio::sync::Notify;

use super::{Order, Pair, pair};
use crate::matrix::testing::{
    accept_invitations, first_device, homeserver, new_account, plain_login, trace, wait_for,
};
use crate::matrix::verify::flow::ANSWERED_ELSEWHERE;
use crate::matrix::verify::tests::next_update;
use crate::matrix::verify::{Answer, VerifyCmd, VerifyStage};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::rt::JoinHandle;

/// A plain SDK client (like Element) on a new account, with cross-signing, syncing
/// in the background.
async fn plain_client(prefix: &str) -> (Client, JoinHandle<()>) {
    let (name, password) = new_account(prefix).await;
    plain_login(&name, &password).await
}

/// An encrypted direct chat from `client` with `user`.
async fn direct_chat(client: &Client, user: &UserId) -> String {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    let mut create = CreateRoom::new();
    create.invite = vec![user.to_owned()];
    create.is_direct = true;
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = client.create_room(create).await.expect("room");
    room.room_id().to_string()
}

/// Asks `user` for verification (in the direct chat), as Element would.
async fn request_user(client: &Client, user: &UserId) -> VerificationRequest {
    let known = async {
        loop {
            if let Some(identity) = crate::matrix::direct::identity_now(client, user)
                .await
                .expect("keys")
            {
                break identity;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    };
    let identity = tokio::time::timeout(Duration::from_secs(60), known)
        .await
        .expect("they have no identity");
    identity
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .expect("request")
}

/// The asking side, as Element plays it: begins the comparison once the other side
/// is ready, and confirms the emoji.
async fn run_requester(request: VerificationRequest) {
    run_requester_after(request, None).await;
}

/// The same, but it confirms the emoji only once `go` is notified, if given.
async fn run_requester_after(request: VerificationRequest, go: Option<Arc<Notify>>) {
    let changes = request.changes();
    pin_mut!(changes);
    let sas = loop {
        match request.state() {
            VerificationRequestState::Ready { .. } => {
                break request.start_sas().await.expect("start").expect("sas");
            }
            VerificationRequestState::Cancelled(info) => panic!("cancelled: {}", info.reason()),
            _ => {}
        }
        changes.next().await.expect("request changes");
    };
    let sas_changes = sas.changes();
    pin_mut!(sas_changes);
    loop {
        match sas.state() {
            SasState::KeysExchanged { .. } => {
                if let Some(go) = &go {
                    go.notified().await;
                }
                sas.confirm().await.expect("confirm");
            }
            SasState::Done { .. } => return,
            SasState::Cancelled(info) => panic!("cancelled: {}", info.reason()),
            _ => {}
        }
        sas_changes.next().await.expect("comparison changes");
    }
}

/// `v` asks the worker of `u_id` for verification, until the worker has seen it: it
/// may not know V's device yet and then ignores the request. Returns the request and
/// the worker's number for it.
async fn ask_worker(
    v: &Client,
    u_id: &UserId,
    u_events: &mut crate::matrix::MatrixEventRx,
) -> (VerificationRequest, u64) {
    for _ in 0..4 {
        let request = request_user(v, u_id).await;
        let seen = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match u_events.recv().await.expect("worker stopped") {
                    MatrixEvent::Verification(update) => return update,
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await;
        match seen {
            Ok(update) => {
                assert_eq!(update.stage, VerifyStage::Requested);
                assert!(!update.own);
                assert_eq!(update.peer, v.user_id().unwrap().as_str());
                return (request, update.flow);
            }
            Err(_) => {
                let _ = request.cancel().await;
            }
        }
    }
    panic!("U never saw V's request");
}

/// The worker `u` and the plain client `v` verify each other, in a direct chat made
/// for it: afterwards the account of `u` trusts what `v` sends.
pub(in crate::matrix) async fn verify_each_other(
    u: &MatrixHandle,
    u_events: &mut crate::matrix::MatrixEventRx,
    u_id: &UserId,
    v: &Client,
) {
    let chat = direct_chat(v, u_id).await;
    accept_invitations(u, u_events, &[chat].into()).await;
    let (request, flow) = ask_worker(v, u_id, u_events).await;
    let answer = |answer| {
        u.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };
    answer(Answer::Accept);
    let requester = tokio::spawn(run_requester(request));
    loop {
        match next_update(u_events, "U").await.stage {
            VerifyStage::Compare { .. } => answer(Answer::Match),
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    requester.await.expect("V failed");
}

/// Once a verification of another person is shown as done, our signature on their
/// identity is on the server: whoever quits then keeps it. We confirm first here, so
/// that the other side's confirmation ends it: it comes with the sync of the rooms,
/// and the SDK would send the signature with the next round of the one for the
/// encryption, up to half a minute later.
/// `cargo test a_finished_verification -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_finished_verification_of_a_person_is_on_the_server() {
    let (name, password) = new_account("ratsigner").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (u, mut u_events) = first_device(&root, &name, &password).await;
    let (v, v_sync) = plain_client("ratsignee").await;
    let v_id = v.user_id().unwrap().to_owned();
    let u_id = UserId::parse(format!("@{name}:{}", v_id.server_name())).unwrap();
    let chat = direct_chat(&v, &u_id).await;
    accept_invitations(&u, &mut u_events, &[chat].into()).await;

    // Another device of ours, to see what the server has: it shows our signatures on
    // other people to us only.
    let witness = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .unwrap();
    witness
        .matrix_auth()
        .login_username(&name, &password)
        .send()
        .await
        .unwrap();
    let signed = async || {
        crate::matrix::direct::identity_now(&witness, &v_id)
            .await
            .unwrap()
            .expect("V has an identity")
            .master_key()
            .signatures()
            .get(&u_id)
            .is_some()
    };

    let (request, flow) = ask_worker(&v, &u_id, &mut u_events).await;
    let answer = |answer| {
        u.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };
    answer(Answer::Accept);
    let go = Arc::new(Notify::new());
    let requester = tokio::spawn(run_requester_after(request, Some(go.clone())));
    loop {
        match next_update(&mut u_events, "U").await.stage {
            VerifyStage::Compare { .. } => answer(Answer::Match),
            VerifyStage::Confirmed => {
                assert!(!signed().await, "signed before the other side confirmed");
                go.notify_one();
            }
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => {
                panic!("cancelled: {reason}")
            }
            _ => {}
        }
    }
    let done = crate::time::Instant::now();
    let at_once = signed().await;
    let mut there = at_once;
    while !there && done.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        there = signed().await;
    }
    assert!(
        at_once,
        "shown as done, but the server had no signature yet (there after a while: {there}, {:?})",
        done.elapsed()
    );
    requester.await.expect("V failed");
    u.send(MatrixCmd::Shutdown);
    while u_events.recv().await.is_some() {}
    v_sync.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// The other side says it is done while the emoji are still being compared: that
/// verifies nobody, and the comparison goes on. Once both have confirmed, it is over.
/// `cargo test a_done_before_the_comparison -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_done_before_the_comparison_is_over_verifies_nobody() {
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::key::verification::done::KeyVerificationDoneEventContent;
    use matrix_sdk::ruma::events::relation::Reference;

    let (name, password) = new_account("rathasty").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (u, mut u_events) = first_device(&root, &name, &password).await;
    let (v, v_sync) = plain_client("rathastyv").await;
    let u_id = UserId::parse(format!("@{name}:{}", v.user_id().unwrap().server_name())).unwrap();
    let chat = direct_chat(&v, &u_id).await;
    let room = v.get_room(&RoomId::parse(&chat).unwrap()).unwrap();
    accept_invitations(&u, &mut u_events, &[chat].into()).await;

    let (request, flow) = ask_worker(&v, &u_id, &mut u_events).await;
    let asked = matrix_sdk::ruma::EventId::parse(request.flow_id()).unwrap();
    let answer = |answer| {
        u.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };
    answer(Answer::Accept);
    let go = Arc::new(Notify::new());
    let requester = tokio::spawn(run_requester_after(request, Some(go.clone())));
    loop {
        match next_update(&mut u_events, "U").await.stage {
            VerifyStage::Compare { .. } => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    room.send(KeyVerificationDoneEventContent::new(Reference::new(asked)))
        .await
        .unwrap();
    let hasty = tokio::time::timeout(
        Duration::from_secs(5),
        next_update(&mut u_events, "U after the early done"),
    )
    .await;
    assert!(hasty.is_err(), "{:?}", hasty.map(|update| update.stage));

    answer(Answer::Match);
    loop {
        match next_update(&mut u_events, "U").await.stage {
            VerifyStage::Confirmed => go.notify_one(),
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    requester.await.expect("V failed");
    u.send(MatrixCmd::Shutdown);
    while u_events.recv().await.is_some() {}
    v_sync.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// Other people verify a matrix-rat user in a direct chat: the request names us and
/// is accepted; a second person asking meanwhile is declined (not left waiting);
/// the comparison ends with each side trusting the other.
/// `cargo test other_people -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn other_people_verify_in_a_direct_chat() {
    use std::collections::HashSet;

    trace();
    let (name, password) = new_account("ratpeer").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (u, mut u_events) = first_device(&root, &name, &password).await;
    let (v, v_sync) = plain_client("ratpeerv").await;
    let (w, w_sync) = plain_client("ratpeerw").await;
    let server = v.user_id().unwrap().server_name().to_owned();
    let u_id = UserId::parse(format!("@{name}:{server}")).unwrap();
    let chats: HashSet<String> =
        [direct_chat(&v, &u_id).await, direct_chat(&w, &u_id).await].into();

    // matrix-rat accepts both invitations.
    accept_invitations(&u, &mut u_events, &chats).await;

    // V asks.
    let (v_request, u_flow) = ask_worker(&v, &u_id, &mut u_events).await;

    // W asks meanwhile: U is busy and says no, rather than leave W waiting. (Again
    // U may not know W's device at first.)
    let mut declined = false;
    for _ in 0..4 {
        let w_request = request_user(&w, &u_id).await;
        let w_changes = w_request.changes();
        pin_mut!(w_changes);
        let cancelled = tokio::time::timeout(Duration::from_secs(10), async {
            while !w_request.is_cancelled() {
                w_changes.next().await;
            }
        })
        .await;
        if cancelled.is_ok() {
            declined = true;
            break;
        }
        let _ = w_request.cancel().await;
    }
    assert!(declined, "W's request was not declined");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match u_events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(text) if text.starts_with("Declined") => return,
                MatrixEvent::Verification(update) => panic!("unexpected: {update:?}"),
                _ => {}
            }
        }
    })
    .await
    .expect("U did not say it declined");

    // U accepts V; V begins the comparison; both confirm.
    u.send(MatrixCmd::Verification(VerifyCmd::Answer {
        flow: u_flow,
        answer: Answer::Accept,
    }));
    let requester = tokio::spawn(run_requester(v_request));
    let began = crate::time::Instant::now();
    let run = async {
        loop {
            let update = next_update(&mut u_events, "U").await;
            assert_eq!(update.flow, u_flow);
            assert!(!update.own);
            match update.stage {
                VerifyStage::Compare { .. } => {
                    u.send(MatrixCmd::Verification(VerifyCmd::Answer {
                        flow: u_flow,
                        answer: Answer::Match,
                    }));
                }
                VerifyStage::Done => return,
                VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
                _ => {}
            }
        }
    };
    // Each step is answered at once (it takes two or three seconds here). An answer
    // that waits for the encryption sync's poll takes 30 seconds: see `send_queued`.
    tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .expect("the verification took too long: are queued answers sent at once?");
    eprintln!("U done after {:?}", began.elapsed());
    tokio::time::timeout(Duration::from_secs(10), requester)
        .await
        .expect("V did not finish")
        .expect("V failed");
    eprintln!("V done after {:?}", began.elapsed());
    // V signed U's identity; it shows once V fetches it back from the server.
    let trusted = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let identity = crate::matrix::direct::identity_now(&v, &u_id).await;
            if identity.ok().flatten().is_some_and(|i| i.is_verified()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await;
    assert!(trusted.is_ok(), "V does not trust U after the verification");

    u.send(MatrixCmd::Shutdown);
    while u_events.recv().await.is_some() {}
    v_sync.abort();
    w_sync.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// `v` asks the account of the pair for verification, until both devices show it: either
/// may not know V's device yet and then ignores the request. Returns the request and the
/// numbers that A and B have for it.
async fn ask_both(v: &Client, u_id: &UserId, pair: &mut Pair) -> (VerificationRequest, u64, u64) {
    for _ in 0..6 {
        let request = request_user(v, u_id).await;
        let (mut on_a, mut on_b) = (None, None);
        let look = async {
            loop {
                let (device, open, event) = tokio::select! {
                    event = pair.a_events.recv() => ("A", &mut on_a, event),
                    event = pair.b_events.recv() => ("B", &mut on_b, event),
                };
                let MatrixEvent::Verification(update) = event.expect("worker stopped") else {
                    continue;
                };
                eprintln!("{device}: flow {} {:?}", update.flow, update.stage);
                match update.stage {
                    VerifyStage::Requested => *open = Some(update.flow),
                    // One from before, which was withdrawn.
                    _ if *open == Some(update.flow) => *open = None,
                    _ => {}
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(12), look).await;
        assert!(!request.is_cancelled(), "nobody answered it");
        if let (Some(on_a), Some(on_b)) = (on_a, on_b) {
            return (request, on_a, on_b);
        }
        let _ = request.cancel().await;
    }
    panic!("A and B never showed V's request at the same time");
}

/// Someone asks an account with two verified devices, and both show it. Answered on one, it
/// is over on the other, whose buttons do nothing to it any more. Closed on one, it waits on
/// the other; and to decline it on one is to decline it.
/// `cargo test answered_on_one -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_request_is_answered_on_one_of_two_devices() {
    trace();
    let mut pair = pair("ratboth").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    pair.finish(Order::OldFirst).await;
    let (v, v_sync) = plain_client("ratbothv").await;
    let server = v.user_id().unwrap().server_name().to_owned();
    let u_id = UserId::parse(format!("@{}:{server}", pair.name)).unwrap();
    let chat = direct_chat(&v, &u_id).await;
    accept_invitations(&pair.a, &mut pair.a_events, &[chat].into()).await;
    let answer = |device: &MatrixHandle, flow, answer| {
        device.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };

    // Answered on A: B says so.
    let (request, on_a, on_b) = ask_both(&v, &u_id, &mut pair).await;
    answer(&pair.a, on_a, Answer::Accept);
    let first = request.flow_id().to_owned();
    let requester = tokio::spawn(run_requester(request));
    let gone = next_update(&mut pair.b_events, "B").await;
    let reason = ANSWERED_ELSEWHERE.to_owned();
    assert_eq!(gone.stage, VerifyStage::Cancelled { reason });
    answer(&pair.b, on_b, Answer::Cancel);
    loop {
        match next_update(&mut pair.a_events, "A").await.stage {
            VerifyStage::Compare { .. } => answer(&pair.a, on_a, Answer::Match),
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    requester.await.expect("V failed");
    // The SDK of V takes a new request for a second one at the same time, and ends both,
    // until a sync has it forget the one that is done.
    let forgotten = async {
        while (v.encryption().get_verification_request(&u_id, &first).await).is_some() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), forgotten)
        .await
        .expect("V never forgot the first request");

    // Closed on B, declined on A.
    let (request, on_a, on_b) = ask_both(&v, &u_id, &mut pair).await;
    answer(&pair.b, on_b, Answer::Leave);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!request.is_cancelled(), "B cancelled it for all");
    answer(&pair.a, on_a, Answer::Cancel);
    let declined = async {
        while !request.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(15), declined)
        .await
        .expect("V never heard that A declined");
    pair.shut_down().await;
    v_sync.abort();
}

/// Someone there is no chat with yet: the direct chat is made for the verification, and
/// the other person accepts the invitation some seconds later. They are then asked at
/// once, without a second try, and the two verify each other.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_person_is_verified_in_a_chat_made_for_it() {
    use crate::matrix::RoomCategory;

    trace();
    let (u_name, u_password) = new_account("ratfirstu").await;
    let (v_name, v_password) = new_account("ratfirstv").await;
    let u_root = std::env::temp_dir().join(format!("matrix-rat-{u_name}"));
    let v_root = std::env::temp_dir().join(format!("matrix-rat-{v_name}"));
    let ((u, mut u_events), (v, mut v_events)) = tokio::join!(
        first_device(&u_root, &u_name, &u_password),
        first_device(&v_root, &v_name, &v_password)
    );
    let v_id = format!("@{v_name}:localhost");
    u.send(MatrixCmd::Verification(VerifyCmd::RequestUser {
        user_id: v_id,
    }));

    let mut chat = None;
    wait_for(&mut v_events, "V invited", |e| {
        if let MatrixEvent::Rooms(listed) = e {
            chat = listed
                .iter()
                .find(|r| r.category == RoomCategory::Invite)
                .map(|r| r.id.clone());
        }
        chat.is_some()
    })
    .await;
    // A person reads the invitation first.
    tokio::time::sleep(Duration::from_secs(3)).await;
    v.send(MatrixCmd::Join {
        room_id: chat.expect("the chat"),
    });

    let (mut u_done, mut v_done) = (false, false);
    let began = crate::time::Instant::now();
    while !(u_done && v_done) {
        tokio::select! {
            update = next_update(&mut u_events, "U") => match update.stage {
                VerifyStage::Compare { .. } => u.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Match,
                })),
                VerifyStage::Done => u_done = true,
                VerifyStage::Cancelled { reason } => panic!("U: cancelled: {reason}"),
                _ => {}
            },
            update = next_update(&mut v_events, "V") => match update.stage {
                VerifyStage::Requested => v.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Accept,
                })),
                VerifyStage::Compare { .. } => v.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Match,
                })),
                VerifyStage::Done => v_done = true,
                VerifyStage::Cancelled { reason } => panic!("V: cancelled: {reason}"),
                _ => {}
            },
        }
    }
    eprintln!("verified {:?} after V joined", began.elapsed());
    for (handle, mut events) in [(u, u_events), (v, v_events)] {
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
    }
    let _ = std::fs::remove_dir_all(u_root);
    let _ = std::fs::remove_dir_all(v_root);
}
