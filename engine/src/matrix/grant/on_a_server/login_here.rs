//! The other way round: this app is logged in by a code that it shows itself. A plain SDK
//! client, as another app would be, holds the account's keys, scans the code, and has a
//! browser that approves the login.
//!
//! These need a server with OAuth on which two devices can meet before one of them is
//! logged in: `scripts/dev-homeserver.sh tuwunel-oidc` is one. With
//! `MATRIX_RAT_DEV_RENDEZVOUS=tuwunel` they meet in the older way (MSC4108), as on a
//! Tuwunel nobody has set up for it. The last test is for a server where they cannot
//! (`MATRIX_RAT_DEV_RENDEZVOUS=off`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use matrix_sdk::authentication::oauth::qrcode::{
    GrantLoginProgress, QRCodeGrantLoginError, QrCodeData, QrProgress,
};
use matrix_sdk::ruma::{OwnedDeviceId, OwnedRoomId};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;

use super::*;
use crate::matrix::recovery::{RecoveryOutcome, set_up};
use crate::matrix::verify::tests::came;
use crate::matrix::{
    BackupStatus, DeviceTrust, Left, QrLoginEnd, QrLoginStep, RecoveryStatus, SecretStoreMode,
    WorkerOptions, spawn_with,
};

/// Written before this app is logged in.
const OLDER: &str = "older than this login";

/// Whether the server lets two devices meet before one of them is logged in.
async fn lets_anyone_meet() -> bool {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .expect("client");
    let support = client.oauth().check_qr_login_support().await;
    support.expect("the server was not asked").can_generate()
}

/// An account with keys and a backup, and an older encrypted message in a room of its.
struct Account {
    name: String,
    password: String,
    root: PathBuf,
    /// The device that is logged in already.
    phone: Client,
    room: OwnedRoomId,
}

impl Account {
    /// `None`, and why, where the server has no such login.
    async fn new(prefix: &str) -> Option<Self> {
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        trace();
        if !offers_oauth().await {
            return None;
        }
        if !lets_anyone_meet().await {
            eprintln!(
                "SKIPPED: on this server no device can show a code before it is logged in: \
                 it has no rendezvous"
            );
            return None;
        }
        let (name, password) = new_account(prefix).await;
        let phone = plain_login(&name, &password).await;
        let outcome = match set_up(&phone, None).await {
            RecoveryOutcome::NeedsPassword { .. } => {
                set_up(&phone, Some(password.clone().into())).await
            }
            outcome => outcome,
        };
        assert!(
            matches!(outcome, RecoveryOutcome::Done { .. }),
            "{outcome:?}"
        );
        let mut create = CreateRoom::new();
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room = phone.create_room(create).await.expect("room");
        room.send(RoomMessageEventContent::text_plain(OLDER))
            .await
            .expect("send");
        let backups = phone.encryption().backups();
        tokio::time::timeout(LONG, backups.wait_for_steady_state())
            .await
            .expect("the backup goes on and on")
            .expect("the message's key is in the backup");
        Some(Self {
            root: std::env::temp_dir().join(format!("matrix-rat-{name}")),
            room: room.room_id().to_owned(),
            name,
            password,
            phone,
        })
    }

    /// The account's devices as the server has them, with their names.
    async fn devices(&self) -> BTreeMap<OwnedDeviceId, Option<String>> {
        let list = self.phone.devices().await.expect("the devices").devices;
        list.into_iter()
            .map(|device| (device.device_id, device.display_name))
            .collect()
    }

    /// The person approves the login on the page at `address`.
    async fn approves(&self, address: &Url) {
        Browser::new(&self.name, &self.password)
            .visit(address.as_str())
            .await;
    }

    async fn finish(self) {
        if let Some(room) = self.phone.get_room(&self.room) {
            let _ = room.leave().await;
        }
        let _ = self.phone.logout().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// This app's worker, with a profile below `root` and the options of the app itself.
fn rat(root: &Path) -> (MatrixHandle, MatrixEventRx) {
    let options = WorkerOptions {
        recovery_hint: true,
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    spawn_with(worker_paths(root, "rat"), options)
}

/// What the device that scans shows.
#[derive(Debug)]
enum There {
    Digits(u8),
    Approve(Url),
}

/// `phone` scans `code`. Once it has said where to approve the login, it goes on with it
/// when `goes_on` says so: until then it sends no keys.
fn scans(
    phone: &Client,
    code: &[u8],
    goes_on: &Arc<Notify>,
) -> (
    UnboundedReceiver<There>,
    JoinHandle<Result<(), QRCodeGrantLoginError>>,
) {
    let (show, shown) = unbounded_channel();
    let data = QrCodeData::from_bytes(code).expect("the code holds a login");
    let (phone, goes_on) = (phone.clone(), goes_on.clone());
    // One task for both: a scan that is given up is not to wait for `goes_on` any more,
    // and take what is meant for the next one.
    let task = tokio::spawn(async move {
        let oauth = phone.oauth();
        let grant = oauth.grant_login_with_qr_code().scan(&data);
        let mut progress = Box::pin(grant.subscribe_to_progress());
        let watching = async move {
            while let Some(news) = progress.next().await {
                match news {
                    GrantLoginProgress::EstablishingSecureChannel(QrProgress { check_code }) => {
                        let _ = show.send(There::Digits(check_code));
                    }
                    GrantLoginProgress::WaitingForAuth {
                        verification_uri,
                        continuation_sender,
                    } => {
                        let _ = show.send(There::Approve(verification_uri));
                        goes_on.notified().await;
                        let _ = continuation_sender.confirm().await;
                    }
                    GrantLoginProgress::Starting
                    | GrantLoginProgress::SyncingSecrets
                    | GrantLoginProgress::Done => {}
                }
            }
            std::future::pending().await
        };
        tokio::select! {
            ended = grant => ended,
            () = watching => unreachable!("it only watches"),
        }
    });
    (shown, task)
}

async fn there(shown: &mut UnboundedReceiver<There>) -> There {
    tokio::time::timeout(LONG, shown.recv())
        .await
        .expect("the other device shows nothing")
        .expect("the other device gave up")
}

/// The next step of the login `request` here.
async fn here(events: &mut MatrixEventRx, request: u64) -> QrLoginStep {
    let mut next = None;
    wait_for(events, "the login's next step", |e| {
        if let MatrixEvent::LoginQr { request: of, step } = e
            && *of == request
        {
            next = Some(step.clone());
        }
        next.is_some()
    })
    .await;
    next.expect("a step")
}

/// The login `request` up to the digits that the other device shows.
async fn scanned(
    rat: &MatrixHandle,
    events: &mut MatrixEventRx,
    account: &Account,
    request: u64,
    goes_on: &Arc<Notify>,
) -> (
    u8,
    UnboundedReceiver<There>,
    JoinHandle<Result<(), QRCodeGrantLoginError>>,
) {
    rat.send(MatrixCmd::LoginQr {
        request,
        homeserver: homeserver(),
    });
    let code = match here(events, request).await {
        QrLoginStep::Code(data) => data.0,
        other => panic!("not a code: {other:?}"),
    };
    let (mut shown, granting) = scans(&account.phone, &code, goes_on);
    assert_eq!(here(events, request).await, QrLoginStep::Scanned);
    let There::Digits(digits) = there(&mut shown).await else {
        panic!("no digits");
    };
    (digits, shown, granting)
}

/// The same up to the approval: where to approve it.
async fn up_to_the_approval(
    rat: &MatrixHandle,
    events: &mut MatrixEventRx,
    account: &Account,
    request: u64,
    goes_on: &Arc<Notify>,
) -> (Url, JoinHandle<Result<(), QRCodeGrantLoginError>>) {
    let (digits, mut shown, granting) = scanned(rat, events, account, request, goes_on).await;
    rat.send(MatrixCmd::LoginQrDigits { request, digits });
    match here(events, request).await {
        QrLoginStep::Approve { user_code } => {
            assert!(user_code.is_some(), "no code to compare with the page's");
        }
        other => panic!("nothing to approve: {other:?}"),
    }
    let There::Approve(address) = there(&mut shown).await else {
        panic!("no page to approve it on");
    };
    (address, granting)
}

/// Waits until the session here is verified and has all keys. On the way nothing comes
/// that makes the app ask for the recovery key or offer to set recovery up. A login that
/// ends instead is named at once.
async fn has_everything(events: &mut MatrixEventRx) {
    let (mut logged_in, mut asks) = (false, false);
    let mut states = Vec::new();
    let has = came(events, "a verified session with all keys", |e| match e {
        MatrixEvent::LoggedIn { .. } => {
            logged_in = true;
            false
        }
        MatrixEvent::LoginQr {
            step: step @ QrLoginStep::Ended { .. },
            ..
        } => panic!("no session: {step:?}"),
        MatrixEvent::Recovery(RecoveryStatus::NeedsKey)
        | MatrixEvent::Devices(DevicesEvent::RecoveryHint) => {
            asks = true;
            false
        }
        MatrixEvent::Security(s) => {
            states.push((s.device, s.identity, s.recovery, s.backup));
            logged_in
                && s.device == DeviceTrust::Verified
                && s.identity == Identity::Present
                && s.signing_keys
                && s.master_key
                && s.recovery == RecoveryStatus::Ready
                && s.backup == BackupStatus::Enabled
        }
        _ => false,
    })
    .await;
    eprintln!("the session's keys on the way: {states:?}");
    assert!(logged_in, "no session");
    assert!(has, "the session is not verified or lacks keys");
    assert!(!asks, "the app would ask for the recovery key");
}

/// Waits until the older message is read here. The room may not be known yet, so it is
/// opened again until it shows.
async fn reads_the_older_message(
    rat: &MatrixHandle,
    events: &mut MatrixEventRx,
    account: &Account,
) {
    for opened in 1..=20 {
        rat.send(MatrixCmd::OpenRoom {
            room_id: account.room.to_string(),
            generation: opened,
        });
        let shown = async {
            loop {
                let event = events.recv().await.expect("worker stopped");
                if let MatrixEvent::Timeline { messages, .. } = event
                    && messages.iter().any(|message| message.body == OLDER)
                {
                    return;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(4), shown)
            .await
            .is_ok()
        {
            return;
        }
    }
    panic!("the older message is never read");
}

async fn close(rat: MatrixHandle, mut events: MatrixEventRx) {
    rat.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

/// No password and no recovery key: this app is a verified device with all the account's
/// keys right away and after its next start, and the only one that came.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_scanned_code_logs_this_app_in_verified_and_it_stays_so_after_a_restart() {
    let Some(account) = Account::new("ratqrin").await else {
        return;
    };
    let before = account.devices().await;
    let (a, mut events) = rat(&account.root);
    let goes_on = Arc::new(Notify::new());
    goes_on.notify_one();
    let (address, granting) = up_to_the_approval(&a, &mut events, &account, 1, &goes_on).await;
    account.approves(&address).await;
    assert_eq!(here(&mut events, 1).await, QrLoginStep::Keys);
    has_everything(&mut events).await;
    tokio::time::timeout(LONG, granting)
        .await
        .expect("the other device waits on")
        .expect("its task")
        .expect("the other device let it in");
    reads_the_older_message(&a, &mut events, &account).await;

    // One device more, with its name.
    let after = account.devices().await;
    let new: Vec<_> = after
        .iter()
        .filter(|(id, _)| !before.contains_key(*id))
        .collect();
    let [(id, name)] = new[..] else {
        panic!("{} new devices", new.len());
    };
    assert_eq!(name.as_deref(), Some("matrix-rat"));
    assert_eq!(after.len(), before.len() + 1);
    let key = signed_key(&account.phone, id).await;
    close(a, events).await;

    // The next start: the same device with the same keys, and no other.
    let (a, mut events) = rat(&account.root);
    has_everything(&mut events).await;
    reads_the_older_message(&a, &mut events, &account).await;
    assert_eq!(account.devices().await, after);
    assert_eq!(signed_key(&account.phone, id).await, key);
    log_out(a, events).await;
    account.finish().await;
}

/// The signing key of the account's device `id` as the others see it, who take the device
/// for verified.
async fn signed_key(phone: &Client, id: &matrix_sdk::ruma::DeviceId) -> String {
    let me = phone.user_id().expect("logged in");
    let encryption = phone.encryption();
    crate::matrix::direct::identity_now(phone, me)
        .await
        .expect("the account's devices");
    let device = encryption
        .get_device(me, id)
        .await
        .expect("the store")
        .expect("the new device");
    assert!(
        device.is_cross_signed_by_owner(),
        "it is not verified for the others"
    );
    device.ed25519_key().expect("its key").to_base64()
}

/// Stopped when the server has let it in already, and only the keys are missing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_login_stopped_after_its_approval_leaves_no_device_on_the_server() {
    let Some(account) = Account::new("ratqrstop").await else {
        return;
    };
    let before = account.devices().await;
    let (a, mut events) = rat(&account.root);
    // Nobody lets the other device go on: it sends no keys.
    let goes_on = Arc::new(Notify::new());
    let (address, granting) = up_to_the_approval(&a, &mut events, &account, 1, &goes_on).await;
    account.approves(&address).await;
    assert_eq!(here(&mut events, 1).await, QrLoginStep::Keys);
    assert_eq!(
        account.devices().await.len(),
        before.len() + 1,
        "the server has not let it in"
    );
    a.send(MatrixCmd::CancelLogin);
    assert_eq!(
        here(&mut events, 1).await,
        QrLoginStep::Ended {
            end: QrLoginEnd::Cancelled,
            left: Left::Nothing,
        }
    );
    granting.abort();
    assert_eq!(account.devices().await, before);
    let data = worker_paths(&account.root, "rat").data_dir;
    assert!(!data.join("store.login").exists());
    assert!(!data.join("store").exists());

    // And the login screen goes on: the next code logs in.
    goes_on.notify_one();
    let (address, granting) = up_to_the_approval(&a, &mut events, &account, 2, &goes_on).await;
    account.approves(&address).await;
    assert_eq!(here(&mut events, 2).await, QrLoginStep::Keys);
    has_everything(&mut events).await;
    granting
        .await
        .expect("its task")
        .expect("the other device let it in");
    assert_eq!(account.devices().await.len(), before.len() + 1);
    log_out(a, events).await;
    account.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn wrong_digits_typed_here_let_nobody_in() {
    let Some(account) = Account::new("ratqrdigits").await else {
        return;
    };
    let before = account.devices().await;
    let (a, mut events) = rat(&account.root);
    let goes_on = Arc::new(Notify::new());
    let (digits, _shown, granting) = scanned(&a, &mut events, &account, 1, &goes_on).await;
    a.send(MatrixCmd::LoginQrDigits {
        request: 1,
        digits: (digits + 1) % 100,
    });
    assert_eq!(
        here(&mut events, 1).await,
        QrLoginStep::Ended {
            end: QrLoginEnd::WrongDigits,
            left: Left::Nothing,
        }
    );
    granting.abort();
    assert_eq!(account.devices().await, before);
    close(a, events).await;
    account.finish().await;
}

/// Two devices have nowhere to meet before both are logged in.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_server_without_a_rendezvous_is_said_not_to_offer_the_code() {
    trace();
    if !offers_oauth().await {
        return;
    }
    if lets_anyone_meet().await {
        eprintln!(
            "SKIPPED: this server offers the login by a code; start it with \
             `MATRIX_RAT_DEV_RENDEZVOUS=off scripts/dev-homeserver.sh tuwunel-oidc` for this \
             test"
        );
        return;
    }
    let root = std::env::temp_dir().join(format!("matrix-rat-ratqrnone{}", std::process::id()));
    let (a, mut events) = rat(&root);
    a.send(MatrixCmd::LoginQr {
        request: 1,
        homeserver: homeserver(),
    });
    assert_eq!(
        here(&mut events, 1).await,
        QrLoginStep::Ended {
            end: QrLoginEnd::NotOffered,
            left: Left::Nothing,
        }
    );
    close(a, events).await;
    let _ = std::fs::remove_dir_all(root);
}
