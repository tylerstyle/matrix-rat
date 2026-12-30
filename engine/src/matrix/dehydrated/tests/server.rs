//! The whole way against a homeserver that supports it (Tuwunel does, Continuwuity does
//! not: there each of these says so and ends).
//!
//! Start one with `scripts/dev-homeserver.sh tuwunel`; then
//! `cargo test dehydrated::tests::server -- --ignored --nocapture --test-threads=1`. Every
//! test makes its own accounts (see `verify::tests::new_account`).

use std::path::Path;

use matrix_sdk::Room;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::{OwnedDeviceId, UserId};
use tokio::task::JoinHandle;

use super::on;
use crate::matrix::dehydrated::*;
use crate::matrix::recovery::RecoveryOutcome;
use crate::matrix::recovery::tests::answer_and_status;
use crate::matrix::verify::tests::{
    accept_invitations, came, homeserver, new_account, plain_login, trace, wait_for, worker_paths,
};
use crate::matrix::{
    DevicesCmd, DevicesEvent, Identity, MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle,
    RecoveryStatus, SecretStoreMode, Security, WorkerOptions, spawn_with,
};
use crate::model::MsgKind;

/// The app of the account `name`, logged in as a new device with a folder of its own.
fn log_in(root: &Path, device: &str, name: &str, password: &str) -> (MatrixHandle, MatrixEventRx) {
    let options = WorkerOptions::app(SecretStoreMode::File, false);
    let (handle, events) = spawn_with(worker_paths(root, device), options);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.to_owned(),
        password: password.to_owned().into(),
    });
    (handle, events)
}

async fn log_out(handle: MatrixHandle, mut events: MatrixEventRx) {
    handle.send(MatrixCmd::Logout);
    wait_for(&mut events, "the logout", |e| {
        matches!(e, MatrixEvent::LoggedOut)
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

/// The answer to a request about recovery, and the last encryption status before it.
async fn recovery(events: &mut MatrixEventRx, wanted: u64) -> (RecoveryKey, Option<Security>) {
    let mut status = None;
    match answer_and_status(events, wanted, &mut status).await {
        RecoveryOutcome::Done { key, .. } => (key, status),
        other => panic!("no recovery key: {other:?}"),
    }
}

/// What the server and this device have of it, once `wanted` says it is what is waited
/// for.
async fn catching(
    handle: &MatrixHandle,
    events: &mut MatrixEventRx,
    what: &str,
    wanted: impl Fn(Catching) -> bool,
) -> Catching {
    handle.send(MatrixCmd::Devices(DevicesCmd::Watch(Some(1))));
    let mut got = Catching::Unknown;
    wait_for(events, what, |e| {
        if let MatrixEvent::Devices(DevicesEvent::Catching { state, .. }) = e {
            got = *state;
        }
        got != Catching::Unknown && wanted(got)
    })
    .await;
    got
}

/// The answer to a request about it.
async fn answer(
    handle: &MatrixHandle,
    events: &mut MatrixEventRx,
    request: u64,
    command: CatchCmd,
) -> CatchOutcome {
    handle.send(MatrixCmd::Devices(DevicesCmd::Catch { request, command }));
    let mut got = None;
    wait_for(events, "the answer about catching messages", |e| {
        if let MatrixEvent::Devices(DevicesEvent::Catch {
            request: of,
            outcome,
        }) = e
            && *of == request
        {
            got = Some(outcome.clone());
        }
        got.is_some()
    })
    .await;
    got.unwrap()
}

/// Alice's account with recovery set up, and Bob, whose app is another one; both in an
/// encrypted room.
struct Two {
    root: std::path::PathBuf,
    name: String,
    password: String,
    key: RecoveryKey,
    bob: matrix_sdk::Client,
    syncing: JoinHandle<()>,
    room: Room,
}

impl Two {
    /// With Alice's first device. `None` where the server does not support it.
    async fn new(prefix: &str) -> Option<(Self, MatrixHandle, MatrixEventRx)> {
        trace();
        let (name, password) = new_account(prefix).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (alice, mut events) = log_in(&root, "first", &name, &password);
        wait_for(&mut events, "no identity yet", |e| {
            matches!(e, MatrixEvent::Security(s)
                if s.identity == Identity::Missing && s.recovery == RecoveryStatus::NotSetUp)
        })
        .await;
        alice.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request: 1,
            password: Some(Zeroizing::new(password.clone())),
        }));
        let (key, status) = recovery(&mut events, 1).await;
        // (The status that says so can come before the answer.)
        let ready = |s: &Security| s.recovery == RecoveryStatus::Ready && s.signing_keys;
        if !status.as_ref().is_some_and(ready) {
            wait_for(
                &mut events,
                "recovery ready",
                |e| matches!(e, MatrixEvent::Security(s) if ready(s)),
            )
            .await;
        }
        let state = catching(&alice, &mut events, "the server's word", |_| true).await;
        if state == Catching::Unsupported {
            eprintln!("SKIPPED: this homeserver has no dehydrated devices (MSC3814)");
            log_out(alice, events).await;
            let _ = std::fs::remove_dir_all(root);
            return None;
        }
        // Setting recovery up does not turn it on.
        assert_eq!(state, Catching::Off);
        let (bobs, his) = new_account(&format!("{prefix}bob")).await;
        let (bob, syncing) = plain_login(&bobs, &his).await;
        let room = {
            use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
            use matrix_sdk::ruma::events::InitialStateEvent;
            use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
            let server = bob.user_id().unwrap().server_name();
            let mut create = CreateRoom::new();
            create.invite = vec![UserId::parse(format!("@{name}:{server}")).unwrap()];
            create.initial_state = vec![
                InitialStateEvent::with_empty_state_key(
                    RoomEncryptionEventContent::with_recommended_defaults(),
                )
                .to_raw_any(),
            ];
            bob.create_room(create).await.expect("room")
        };
        let rooms = [room.room_id().to_string()].into();
        accept_invitations(&alice, &mut events, &rooms).await;
        let two = Self {
            root,
            name,
            password,
            key,
            bob,
            syncing,
            room,
        };
        Some((two, alice, events))
    }

    async fn turn_on(&self, alice: &MatrixHandle, events: &mut MatrixEventRx) {
        let command = CatchCmd::On {
            key: self.key.clone(),
            may_lose: false,
        };
        let outcome = answer(alice, events, 2, command).await;
        assert!(matches!(outcome, CatchOutcome::On), "{outcome:?}");
        let state = catching(alice, events, "on", |state| state != Catching::Off).await;
        assert_eq!(state, on(true, true, true, false));
    }

    /// Waits until Bob's app knows of so many logins and stored devices of Alice. Returns
    /// the ids of the stored ones.
    async fn bob_sees(&self, logins: usize, stored: usize) -> Vec<OwnedDeviceId> {
        let server = self.bob.user_id().unwrap().server_name();
        let alice = UserId::parse(format!("@{}:{server}", self.name)).unwrap();
        let encryption = self.bob.encryption();
        let mut seen = (0, 0);
        for _ in 0..60 {
            let _ = crate::matrix::direct::identity_now(&self.bob, &alice).await;
            if let Ok(all) = encryption.get_user_devices(&alice).await {
                let dehydrated: Vec<_> = all
                    .devices()
                    .filter(|d| d.is_dehydrated())
                    .map(|d| d.device_id().to_owned())
                    .collect();
                seen = (all.devices().count() - dehydrated.len(), dehydrated.len());
                if seen == (logins, stored) {
                    return dehydrated;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("Bob sees {seen:?} of Alice, not {:?}", (logins, stored));
    }

    /// Alice logs out of her only device and Bob writes. She logs in as a new device,
    /// opens the room, sees that the message cannot be read, and enters her recovery key.
    /// Whether the message becomes readable in the room as it is open; and the new device.
    async fn away_and_back(
        &self,
        alice: MatrixHandle,
        events: MatrixEventRx,
        stored: usize,
        device: &str,
    ) -> (bool, MatrixHandle, MatrixEventRx) {
        const TEXT: &str = "written while nobody was there";
        let text = format!("{TEXT}, before {device}");
        log_out(alice, events).await;
        self.bob_sees(0, stored).await;
        self.room
            .send(RoomMessageEventContent::text_plain(&text))
            .await
            .expect("Bob's message");
        let (alice, mut events) = log_in(&self.root, device, &self.name, &self.password);
        let room_id = self.room.room_id().to_string();
        let mut asked = false;
        wait_for(&mut events, "the message, not to be read", |e| match e {
            MatrixEvent::Rooms(rooms)
                if !asked && rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
            {
                asked = true;
                alice.send(MatrixCmd::OpenRoom {
                    room_id: room_id.clone(),
                    generation: 1,
                });
                false
            }
            MatrixEvent::Timeline { messages, .. } => {
                assert!(!messages.iter().any(|m| m.body == text), "readable already");
                messages.iter().any(|m| m.kind == MsgKind::Undecryptable)
            }
            _ => false,
        })
        .await;
        alice.send(MatrixCmd::Recover {
            key: self.key.as_str().to_owned().into(),
        });
        // The room is not opened again: what is on the screen changes by itself.
        let (mut read, mut done) = (false, stored == 0);
        let came = came(&mut events, "the message in the open room", |e| {
            match e {
                MatrixEvent::Timeline { messages, .. } => {
                    read = messages.iter().any(|m| m.body == text);
                }
                MatrixEvent::Devices(DevicesEvent::Fetching(news)) => match news {
                    Fetching::Running { .. } => {}
                    Fetching::Done { keys } => {
                        assert!(*keys >= 1);
                        done = true;
                    }
                    Fetching::Failed(why) => panic!("not fetched: {why:?}"),
                },
                _ => {}
            }
            read && done
        })
        .await;
        (came, alice, events)
    }

    async fn end(self, alice: MatrixHandle, events: MatrixEventRx) {
        log_out(alice, events).await;
        self.syncing.abort();
        let _ = self.room.leave().await;
        let _ = self.bob.logout().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_message_sent_while_alice_was_logged_out_everywhere_turns_readable_in_the_open_room() {
    let Some((two, alice, mut events)) = Two::new("ratcatch").await else {
        return;
    };
    two.turn_on(&alice, &mut events).await;
    let first = two.bob_sees(1, 1).await;
    let (read, alice, mut events) = two.away_and_back(alice, events, 1, "second").await;
    assert!(read, "the message stayed locked");
    // The new device goes on with it, without having been asked to: once more.
    let state = catching(&alice, &mut events, "on", |state| {
        state == on(true, true, true, false)
    });
    state.await;
    // Another one took the place of the first, which nobody deleted.
    let second = two.bob_sees(1, 1).await;
    assert_ne!(second, first, "it was not replaced");
    let (read, alice, events) = two.away_and_back(alice, events, 1, "third").await;
    assert!(read, "the second message stayed locked");
    two.end(alice, events).await;
}

/// The control: without the feature the same message stays locked, so what the other
/// tests see is not the key backup's doing or anything else's.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn without_it_a_message_sent_while_alice_was_logged_out_everywhere_stays_locked() {
    let Some((two, alice, events)) = Two::new("ratnocatch").await else {
        return;
    };
    let (read, alice, events) = two.away_and_back(alice, events, 0, "second").await;
    assert!(!read, "readable without the feature");
    two.end(alice, events).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn after_a_new_recovery_key_it_opens_what_was_caught() {
    let Some((mut two, alice, mut events)) = Two::new("ratcatchnew").await else {
        return;
    };
    two.turn_on(&alice, &mut events).await;
    let old = two.key.clone();
    alice.send(MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey {
        request: 3,
        may_lose: false,
    }));
    (two.key, _) = recovery(&mut events, 3).await;
    assert_ne!(two.key.as_str(), old.as_str());
    let state = catching(&alice, &mut events, "on", |state| state != Catching::Off).await;
    assert_eq!(state, on(true, true, true, false));
    two.bob_sees(1, 1).await;
    let (read, alice, events) = two.away_and_back(alice, events, 1, "second").await;
    assert!(read, "the message stayed locked");
    two.end(alice, events).await;
}

/// Two devices of the account: the one hears by itself, with the sync, that the other
/// turned it off, and the server has nothing of it any more.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn turned_off_on_one_device_it_is_off_on_the_other_and_on_the_server() {
    let Some((two, first, mut first_events)) = Two::new("ratcatchoff").await else {
        return;
    };
    two.turn_on(&first, &mut first_events).await;
    let (second, mut second_events) = log_in(&two.root, "second", &two.name, &two.password);
    wait_for(
        &mut second_events,
        "the login",
        |e| matches!(e, MatrixEvent::Security(s) if s.recovery == RecoveryStatus::NeedsKey),
    )
    .await;
    second.send(MatrixCmd::Recover {
        key: two.key.as_str().to_owned().into(),
    });
    wait_for(&mut second_events, "recovered", |e| {
        matches!(e, MatrixEvent::Security(s)
            if s.recovery == RecoveryStatus::Ready && s.signing_keys)
    })
    .await;
    let all_well = on(true, true, true, false);
    catching(&second, &mut second_events, "taken up", |state| {
        state == all_well
    })
    .await;
    // The first one's popup is open: it sees the change without asking again.
    catching(&first, &mut first_events, "on", |state| state == all_well).await;
    let outcome = answer(&second, &mut second_events, 5, CatchCmd::Off).await;
    assert!(matches!(outcome, CatchOutcome::Off), "{outcome:?}");
    wait_for(&mut first_events, "off on the first device", |e| {
        matches!(
            e,
            MatrixEvent::Devices(DevicesEvent::Catching {
                state: Catching::Off,
                ..
            })
        )
    })
    .await;
    two.bob_sees(2, 0).await;
    log_out(second, second_events).await;
    two.end(first, first_events).await;
}
