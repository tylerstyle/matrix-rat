//! A device that the account's identity has signed, but that never compared anything or has no
//! signing keys: what the status says of it, and what a verification or the recovery key brings.
//! And that messages from before the verification can be read after it.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, pin_mut};
use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::encryption::identities::Device;
use matrix_sdk::encryption::verification::{SasState, VerificationRequestState};
use matrix_sdk::ruma::OwnedDeviceId;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::secret::request::{
    RequestAction, SecretName, ToDeviceSecretRequestEvent,
};
use tokio::sync::Notify;
use tokio::sync::mpsc::unbounded_channel;

use super::{step, with_keys};
use crate::matrix::testing::{
    Listen, News, another_login, came_within, homeserver, new_account, plain_login, register,
    syncing, trace, wait_for, worker_paths,
};
use crate::matrix::verify::own_identity::set_up_cross_signing;
use crate::matrix::verify::{
    Answer, BackupStatus, DeviceTrust, Identity, Security, SetUpOutcome, VerifyCmd, VerifyStage,
};
use crate::matrix::{
    DevicesCmd, DevicesEvent, MatrixCmd, MatrixEvent, MatrixHandle, RecoveryStatus, SessionTrust,
    spawn,
};
use crate::paths::Paths;
use crate::rt::JoinHandle;

/// A plain SDK client (A) that has the account's signing keys, and a matrix-rat worker
/// (B), on one new account.
struct Beside {
    root: std::path::PathBuf,
    a: Client,
    a_sync: JoinHandle<()>,
    /// A's recovery key, if it set up recovery.
    recovery_key: Option<String>,
    b: MatrixHandle,
    b_events: crate::matrix::MatrixEventRx,
    /// What B said last about how it stands.
    b_status: Security,
    /// What B said last of a verification.
    b_stage: Option<VerifyStage>,
}

impl Beside {
    /// A sets up cross-signing (and recovery, if asked), and B logs in after it, and
    /// after `before_b`, which gets the name and the password of the account.
    async fn new<F: Future<Output = ()>>(
        prefix: &str,
        recovery: bool,
        before_b: impl FnOnce(String, String) -> F,
    ) -> Self {
        let (name, password) = new_account(prefix).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (a, a_sync) = plain_login(&name, &password).await;
        let recovery_key = if recovery {
            let enabled = a.encryption().recovery().enable().await;
            Some(enabled.expect("recovery on A"))
        } else {
            None
        };
        before_b(name.clone(), password.clone()).await;
        let (b, b_events) = spawn(worker_paths(&root, "b"));
        b.send(MatrixCmd::LoginPassword {
            homeserver: homeserver(),
            username: name,
            password: password.into(),
        });
        let mut beside = Self {
            root,
            a,
            a_sync,
            recovery_key,
            b,
            b_events,
            b_status: Security::default(),
            b_stage: None,
        };
        beside
            .stands("unverified with A present", |s| {
                s.identity == Identity::Present
                    && s.device == DeviceTrust::Unverified
                    && s.other_devices
            })
            .await;
        beside
    }

    /// Waits for an event of B's that the check accepts, and notes how B stands, and how
    /// its verification.
    async fn wait(&mut self, what: &str, mut check: impl FnMut(&MatrixEvent, &Security) -> bool) {
        // Changed keys do not end a waiting sync request on Continuwuity 26.11, and its
        // answer comes only once the 30 seconds of the next one are over as well: B may
        // learn of a signature a whole minute later.
        let limit = Duration::from_secs(100);
        let (status, stage) = (&mut self.b_status, &mut self.b_stage);
        let came = came_within(&mut self.b_events, what, limit, |event| {
            match event {
                MatrixEvent::Security(now) => *status = *now,
                MatrixEvent::Verification(update) => *stage = Some(update.stage.clone()),
                _ => {}
            }
            check(event, status)
        })
        .await;
        assert!(came, "B: timed out waiting for {what}: {:?}", self.b_status);
    }

    /// Waits until B stands as the check wants it.
    async fn stands(&mut self, what: &str, check: impl Fn(&Security) -> bool) {
        if !check(&self.b_status) {
            self.wait(what, |_, status| check(status)).await;
        }
    }

    /// This session in B's list of them, and whether B knows the identity behind the
    /// signatures in it for sure.
    fn listed(event: &MatrixEvent) -> Option<(crate::matrix::Session, bool)> {
        match event {
            MatrixEvent::Devices(DevicesEvent::List { list: Ok(list), .. }) => {
                let own = list.sessions.iter().find(|session| session.current)?;
                Some((own.clone(), list.vouched))
            }
            _ => None,
        }
    }

    fn list_sessions(&self, watch: Option<u64>) {
        self.b.send(MatrixCmd::Devices(DevicesCmd::Watch(watch)));
    }

    /// B's device as `client`, another one of the account, knows it, once it does.
    async fn known_to(&mut self, client: &Client) -> Device {
        self.list_sessions(Some(1));
        let mut listed = None;
        self.wait("its sessions", |event, _| {
            listed = Self::listed(event);
            listed.is_some()
        })
        .await;
        self.list_sessions(None);
        let (own, _) = listed.expect("just seen");
        assert_eq!(own.trust, SessionTrust::Unverified);
        let user_id = client.user_id().unwrap();
        let device_id = OwnedDeviceId::from(own.device_id);
        let encryption = client.encryption();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                // Its sync may tell of B's keys much later.
                crate::matrix::direct::identity_now(client, user_id)
                    .await
                    .unwrap();
                let device = encryption.get_device(user_id, &device_id).await;
                if let Some(device) = device.unwrap() {
                    return device;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
        .await
        .expect("B's keys never came")
    }

    /// A signs B's device by hand (`Device::verify`): the two compare nothing, and A
    /// sends no keys. Returns once B has the signature, as its list of sessions says:
    /// whether it knows the identity that made it for sure.
    async fn signed_by_a(&mut self) -> bool {
        let a = self.a.clone();
        let device = self.known_to(&a).await;
        self.list_sessions(Some(2));
        device.verify().await.expect("A signs B");
        let mut vouched = None;
        self.wait("the signature of A", |event, _| {
            vouched = Self::listed(event)
                .filter(|(own, _)| own.trust == SessionTrust::Verified)
                .map(|(_, vouched)| vouched);
            vouched.is_some()
        })
        .await;
        self.list_sessions(None);
        vouched.expect("just seen")
    }

    /// B asks for a verification with `ask`, `other` answers it, and both say that they
    /// match. Until B says so, nothing changes in how it stands. `other` confirms first,
    /// the safe order (`Order::OldFirst`): if B's confirmation reaches it while its own is
    /// on the way, its done can overtake that, and B then verifies nothing.
    ///
    /// Returns what B says then: that it is verified, or that `other` has not signed it.
    async fn compared_with(&mut self, other: &Client, ask: VerifyCmd) -> VerifyStage {
        let confirmed = Arc::new(Notify::new());
        let answering = tokio::spawn(answer_one_request(other.clone(), confirmed.clone()));
        self.b.send(MatrixCmd::Verification(ask));
        let before = self.b_status.device;
        let run = async {
            let mut answered = false;
            // News of a verification before this one may still come.
            let mut flow = None;
            loop {
                let update = match self.b_events.recv().await.expect("worker stopped") {
                    MatrixEvent::Security(now) => {
                        assert!(answered || now.device == before, "too early: {now:?}");
                        self.b_status = now;
                        continue;
                    }
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Verification(update) => update,
                    _ => continue,
                };
                eprintln!("B: flow {} {:?}", update.flow, update.stage);
                if update.stage == VerifyStage::Waiting {
                    flow = Some(update.flow);
                }
                if flow != Some(update.flow) {
                    continue;
                }
                // It is this device that is verified (again).
                assert!(update.own && update.this_device, "{update:?}");
                self.b_stage = Some(update.stage.clone());
                match update.stage {
                    VerifyStage::Compare { .. } => {
                        confirmed.notified().await;
                        // B has the other side's confirmation by then.
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        answered = true;
                        self.b.send(MatrixCmd::Verification(VerifyCmd::Answer {
                            flow: update.flow,
                            answer: Answer::Match,
                        }));
                    }
                    VerifyStage::Done | VerifyStage::Unsigned => return update.stage,
                    VerifyStage::Unconfirmed => panic!("it verified nothing"),
                    VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
                    _ => {}
                }
            }
        };
        let said = tokio::time::timeout(Duration::from_secs(90), run)
            .await
            .expect("timed out during the verification");
        tokio::time::timeout(Duration::from_secs(10), answering)
            .await
            .expect("the other device did not finish")
            .expect("the other device failed");
        said
    }

    /// The way out with another device: B asks A for a verification, and gets the
    /// signing keys.
    async fn verified_by_a(&mut self) {
        let a = self.a.clone();
        let said = self.compared_with(&a, VerifyCmd::Request).await;
        assert_eq!(said, VerifyStage::Done);
        self.stands("the signing keys", with_keys).await;
    }

    /// The way out with the recovery key: it brings the signing keys and the backup key.
    async fn recovered(&mut self) {
        let key = self.recovery_key.take().expect("a recovery key");
        self.stands("that it needs the recovery key", |s| {
            s.recovery == RecoveryStatus::NeedsKey
        })
        .await;
        self.b.send(MatrixCmd::Recover { key: key.into() });
        let mut recovered = false;
        self.wait("the signing keys and the backup", |event, status| {
            match event {
                MatrixEvent::RecoverResult(Ok(_)) => recovered = true,
                MatrixEvent::RecoverResult(Err(err)) => panic!("recovery failed: {err}"),
                _ => {}
            }
            recovered && with_keys(status) && status.backup == BackupStatus::Enabled
        })
        .await;
    }

    async fn shut_down(mut self) {
        self.b.send(MatrixCmd::Shutdown);
        while self.b_events.recv().await.is_some() {}
        self.a_sync.abort();
        let _ = std::fs::remove_dir_all(self.root);
    }
}

/// B, signed by hand from A: it has the signature, and stays unverified, because it never
/// compared the identity that made it with anything.
async fn signed_by_hand(prefix: &str, recovery: bool) -> Beside {
    let mut beside = Beside::new(prefix, recovery, |_, _| async {}).await;
    assert!(!beside.signed_by_a().await, "B knows the identity for sure");
    assert_eq!(beside.b_status.device, DeviceTrust::Unverified);
    assert!(!beside.b_status.signing_keys, "{:?}", beside.b_status);
    beside
}

/// A device that was only signed by hand is verified by a comparison, as any other.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn signed_by_hand_is_unverified_until_it_compared() {
    trace();
    let mut beside = signed_by_hand("ratbyhand", false).await;
    beside.verified_by_a().await;
    beside.shut_down().await;
}

/// The same with the recovery key.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn signed_by_hand_is_unverified_until_it_recovered() {
    trace();
    let mut beside = signed_by_hand("ratbyhandkey", true).await;
    beside.recovered().await;
    beside.shut_down().await;
}

/// B, verified without the signing keys: the state the race leaves, but every time. B
/// compares with a third device (C), which knows the account's identity for sure and has
/// none of the signing keys: so it cannot sign B, which says that it is not verified yet. A
/// gets B's requests for the keys and refuses, for good, since it does not trust B yet. Only
/// then A signs B, by hand, and sends no keys with that: B says by itself that it is verified.
async fn unkeyed(prefix: &str, recovery: bool) -> Beside {
    let mut third = None;
    let mut beside = Beside::new(prefix, recovery, |name, password| {
        let third = &mut third;
        async move {
            let c = another_login(&name, &password).await;
            let user_id = c.user_id().unwrap();
            let identity = crate::matrix::direct::identity_now(&c, user_id)
                .await
                .unwrap();
            let identity = identity.expect("the identity on C");
            identity.verify().await.expect("C trusts the identity");
            let status = c.encryption().cross_signing_status().await.unwrap();
            assert!(!status.has_self_signing && !status.has_user_signing);
            let c_sync = syncing(&c);
            *third = Some((c, c_sync));
        }
    })
    .await;
    let (c, c_sync) = third.expect("C");
    // The SDK has answered a request, or not, by when the handler for it runs.
    let (tx, mut asked) = unbounded_channel();
    beside
        .a
        .add_event_handler(move |ev: ToDeviceSecretRequestEvent| {
            let tx = tx.clone();
            async move {
                if let RequestAction::Request(wanted) = ev.content.action {
                    let _ = tx.send(wanted.name);
                }
            }
        });
    // C can only answer a device that it knows. (It is not signed itself, so a request
    // to all the verified devices would not reach it.)
    beside.known_to(&c).await;
    let device_id = c.device_id().unwrap().to_string();
    let said = beside
        .compared_with(&c, VerifyCmd::RequestDevice { device_id })
        .await;
    assert_eq!(said, VerifyStage::Unsigned);
    assert_eq!(beside.b_status.device, DeviceTrust::Unverified);
    c_sync.abort();
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut open = vec![
            SecretName::CrossSigningMasterKey,
            SecretName::CrossSigningSelfSigningKey,
            SecretName::CrossSigningUserSigningKey,
            SecretName::RecoveryKey,
        ];
        while !open.is_empty() {
            let name = asked.recv().await.expect("A stopped");
            open.retain(|wanted| *wanted != name);
        }
    })
    .await
    .expect("B never asked A for the keys");
    assert!(beside.signed_by_a().await, "B knows the identity");
    beside
        .stands("that it is verified", |s| s.device == DeviceTrust::Verified)
        .await;
    if beside.b_stage != Some(VerifyStage::Done) {
        beside
            .wait("the end of its verification", |event, _| {
                matches!(event, MatrixEvent::Verification(update)
                    if update.stage == VerifyStage::Done)
            })
            .await;
    }
    let status = &beside.b_status;
    assert!(crate::verify::keys_missing(status), "{status:?}");
    beside
}

/// B, verified without the signing keys, asks for a verification again, and gets them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn verified_without_keys_verify_again() {
    trace();
    let mut beside = unkeyed("ratagain", false).await;
    beside.verified_by_a().await;
    beside.shut_down().await;
}

/// The same with the recovery key.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn verified_without_keys_recovery_key() {
    trace();
    let mut beside = unkeyed("ratrecover", true).await;
    beside.recovered().await;
    beside.shut_down().await;
}

/// The other device as a plain SDK client (like Element would be): answers one
/// verification request and confirms the emoji. Notifies `confirmed` once its
/// confirmation is out.
async fn answer_one_request(client: Client, confirmed: Arc<Notify>) {
    let (tx, mut rx) = unbounded_channel();
    client.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
        let tx = tx.clone();
        async move {
            let _ = tx.send((ev.sender, ev.content.transaction_id.to_string()));
        }
    });
    let (user_id, flow_id) = rx.recv().await.expect("a request");
    let request = client
        .encryption()
        .get_verification_request(&user_id, &flow_id)
        .await
        .expect("known request");
    let changes = request.changes();
    pin_mut!(changes);
    request.accept().await.expect("accept");
    let sas = loop {
        if let VerificationRequestState::Transitioned { verification } = request.state()
            && let Some(sas) = verification.sas()
        {
            break sas;
        }
        changes.next().await.expect("request changes");
    };
    let sas_changes = sas.changes();
    pin_mut!(sas_changes);
    sas.accept().await.expect("accept the comparison");
    let mut answered = false;
    loop {
        match sas.state() {
            SasState::KeysExchanged { .. } if !answered => {
                sas.confirm().await.expect("confirm");
                answered = true;
                confirmed.notify_one();
            }
            SasState::Done { .. } => return,
            SasState::Cancelled(info) => panic!("cancelled: {}", info.reason()),
            _ => {}
        }
        sas_changes.next().await.expect("comparison changes");
    }
}

/// Encrypted history written before this device existed becomes readable once it is
/// verified: the other device sends the backup key, and the timeline decrypts the
/// old message by itself. The first device is a plain SDK client, because only it
/// can create the key backup that matrix-rat cannot set up yet. Same setup and
/// variables as `two_devices_verify_each_other`;
/// `cargo test history_unlocks -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn history_unlocks_after_verification() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::model::MsgKind;

    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let token = std::env::var("MATRIX_RAT_TEST_REGISTRATION_TOKEN")
        .unwrap_or_else(|_| "devtoken".to_owned());
    let stamp = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let name = format!("rathistory{stamp}");
    let password = format!("pw-{stamp}");
    register(&homeserver, &name, &password, &token).await;

    // Device A: cross-signing, recovery with a key backup, one encrypted message.
    let a = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client A");
    a.matrix_auth()
        .login_username(&name, &password)
        .send()
        .await
        .expect("login A");
    a.sync_once(SyncSettings::default()).await.expect("sync A");
    assert_eq!(
        set_up_cross_signing(&a, Some(password.clone().into())).await,
        SetUpOutcome::Done
    );
    a.encryption()
        .recovery()
        .enable()
        .await
        .expect("recovery on A");
    let mut create = CreateRoom::new();
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = a.create_room(create).await.expect("room");
    let secret = format!("written before B existed {stamp}");
    room.send(RoomMessageEventContent::text_plain(&secret))
        .await
        .expect("send");
    a.encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("room key backed up");
    let syncing = tokio::spawn({
        let a = a.clone();
        async move { a.sync(SyncSettings::default()).await }
    });
    // A confirms first, B a moment later: the safe order, `Order::OldFirst`.
    let a_confirmed = Arc::new(Notify::new());
    let answering = tokio::spawn(answer_one_request(a.clone(), a_confirmed.clone()));

    // Device B: matrix-rat. The message is there but cannot be read.
    let root = std::env::temp_dir().join(format!("matrix-rat-history-{stamp}"));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "b".into(),
    };
    paths.create_dirs().unwrap();
    let (b, mut events) = spawn(paths);
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: name.clone(),
        password: password.clone().into(),
    });
    let room_id = room.room_id().to_string();
    let mut opened = false;
    let mut locked = false;
    let mut ready = false;
    wait_for(&mut events, "B to see the locked message", |e| {
        match e {
            MatrixEvent::Rooms(rooms) if !opened && rooms.iter().any(|r| r.id == room_id) => {
                opened = true;
                b.send(MatrixCmd::OpenRoom {
                    room_id: room_id.clone(),
                    generation: 1,
                });
            }
            MatrixEvent::Timeline { messages, .. } => {
                locked |= messages.iter().any(|m| m.kind == MsgKind::Undecryptable);
            }
            MatrixEvent::Security(s) => ready = s.other_devices,
            _ => {}
        }
        locked && ready
    })
    .await;
    // A must have heard of B before B asks.
    let wait_for_a = async {
        let user_id = a.user_id().unwrap().to_owned();
        while a
            .encryption()
            .get_user_devices(&user_id)
            .await
            .unwrap()
            .devices()
            .count()
            < 2
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait_for_a)
        .await
        .expect("A never saw B");

    let request = MatrixCmd::Verification(VerifyCmd::Request);
    let mut news = News::of(&b, &mut events, request);
    let (mut emoji, mut done) = (Vec::new(), false);
    let run = async {
        while !done {
            let next = news.hear(|event| match event {
                MatrixEvent::Verification(update) => Some(update.clone()),
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                _ => None,
            });
            let update = next.await;
            if matches!(update.stage, VerifyStage::Compare { .. }) {
                a_confirmed.notified().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            step(&b, MatrixEvent::Verification(update), &mut emoji, &mut done);
        }
    };
    tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("timed out during the verification");
    tokio::time::timeout(Duration::from_secs(10), answering)
        .await
        .expect("A did not finish")
        .expect("A failed");

    // No restart: the backup key arrives, and the old message decrypts.
    let (mut verified, mut backup, mut readable) = (false, false, false);
    wait_for(&mut news, "B verified, with backup, reading history", |e| {
        match e {
            MatrixEvent::Security(s) => {
                verified = s.device == DeviceTrust::Verified;
                backup = s.backup == BackupStatus::Enabled;
            }
            MatrixEvent::Timeline { messages, .. } => {
                readable = messages
                    .iter()
                    .any(|m| m.body == secret && m.kind != MsgKind::Undecryptable);
            }
            _ => {}
        }
        verified && backup && readable
    })
    .await;

    b.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    syncing.abort();
    let _ = std::fs::remove_dir_all(root);
}
