//! What a session does about the signature of its own device once, at its start
//! ([`recovery::sign_after_start`]): by itself, and in a whole app on the made-up server.

use std::path::PathBuf;

use futures::future::join_all;

use super::house::{APP, House, Phone, Trouble};
use crate::matrix::dehydrated::*;
use crate::matrix::recovery::tests::answer_and_status;
use crate::matrix::recovery::{self, RecoveryOutcome};
use crate::matrix::verify::own_identity_verified;
use crate::matrix::verify::tests::{wait_for, worker_paths};
use crate::matrix::{
    DeviceTrust, DevicesCmd, Identity, MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle,
    SecretStoreMode, Security, WorkerOptions, spawn_with,
};

/// It drops every signature, and says nothing of it.
fn drops() -> Trouble {
    Trouble {
        no_signatures: true,
        ..Trouble::default()
    }
}

/// An app with its folder, which one after the other goes on with.
pub(super) struct App {
    root: PathBuf,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl App {
    pub(super) fn new(name: &str) -> Self {
        let root = crate::matrix::test_folder(&format!("start-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        Self { root }
    }

    pub(super) fn starts(&self) -> (MatrixHandle, MatrixEventRx) {
        // As `serve` has it: without anything that is only the app's.
        self.starts_with(WorkerOptions::agent(SecretStoreMode::File))
    }

    pub(super) fn starts_with(&self, options: WorkerOptions) -> (MatrixHandle, MatrixEventRx) {
        spawn_with(worker_paths(&self.root, "app"), options)
    }

    pub(super) fn asks_to_log_in(house: &House, handle: &MatrixHandle) {
        handle.send(MatrixCmd::LoginPassword {
            homeserver: house.url().to_owned(),
            username: "alice".to_owned(),
            password: String::from("pw").into(),
        });
    }

    /// Logs in, until the server has the keys of the device.
    pub(super) async fn logs_in(&self, house: &House) -> (MatrixHandle, MatrixEventRx) {
        let (handle, mut events) = self.starts();
        Self::asks_to_log_in(house, &handle);
        wait_for(&mut events, "the login", |e| {
            matches!(e, MatrixEvent::LoggedIn { .. })
        })
        .await;
        while !house.state().devices.contains_key(APP) {
            goes_on(house, 1).await;
        }
        (handle, events)
    }

    /// Logs in and sets recovery up, while `house` drops the signatures: the identity is
    /// there, and has not signed this device.
    async fn is_not_signed(&self, house: &House) {
        house.trouble(drops());
        let (handle, mut events) = self.logs_in(house).await;
        // (Keys that go up after the identity was made have its signature with them.)
        goes_on(house, 6).await;
        handle.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request: 1,
            password: None,
        }));
        let outcome = answer_and_status(&mut events, 1, &mut None).await;
        assert!(
            matches!(outcome, RecoveryOutcome::Done { .. }),
            "{outcome:?}"
        );
        ends(handle, events).await;
        assert!(!house.has_signed(APP));
    }
}

pub(super) async fn ends(handle: MatrixHandle, mut events: MatrixEventRx) {
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

/// What is said of this device, up to `there`.
async fn said(
    events: &mut MatrixEventRx,
    what: &str,
    there: impl Fn(&Security) -> bool,
) -> Vec<Security> {
    let mut all = Vec::new();
    wait_for(events, what, |e| {
        if let MatrixEvent::Security(now) = e {
            all.push(*now);
        }
        all.last().is_some_and(&there)
    })
    .await;
    all
}

/// `more` syncs are answered.
pub(super) async fn goes_on(house: &House, more: usize) {
    let until = house.syncs() + more;
    let waiting = async {
        while house.syncs() < until {
            rt::sleep(Duration::from_millis(50)).await;
        }
    };
    rt::timeout(Duration::from_secs(60), waiting).await.unwrap();
}

/// The identity went up as encryption was set up, and the server dropped its signature of
/// this device. The next start makes it again and tells the status anew; what happens to it
/// after that is left to the start after.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_signature_was_lost_as_encryption_was_set_up_is_signed_at_the_next_start() {
    let house = House::open().await;
    let app = App::new("lost");
    app.is_not_signed(&house).await;
    house.trouble(Trouble::default());
    for _ in 0..2 {
        let (signatures, _) = house.asked_about_keys();
        let (handle, mut events) = app.starts();
        let verified = |now: &Security| now.device == DeviceTrust::Verified;
        said(&mut events, "a verified device", verified).await;
        assert!(house.has_signed(APP));
        assert_eq!(house.asked_about_keys().0, signatures + 1);
        // (The status can be faster than the last look of the one who signed.)
        goes_on(&house, 6).await;
        house.unsign(APP);
        let not = |now: &Security| now.device == DeviceTrust::Unverified;
        said(&mut events, "a device that is not verified", not).await;
        goes_on(&house, 6).await;
        assert!(!house.has_signed(APP));
        assert_eq!(house.asked_about_keys().0, signatures + 1, "once a session");
        ends(handle, events).await;
    }
}

/// Another app made the identity anew while this one was closed. The key here is of the one
/// before: nothing is signed with it, and this device is not called verified.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_signs_nothing_with_the_key_of_an_identity_that_was_replaced() {
    let house = House::open().await;
    let app = App::new("replaced");
    app.is_not_signed(&house).await;
    house.trouble(Trouble::default());
    house.identity_made_anew().await;
    let (signatures, _) = house.asked_about_keys();
    let (handle, mut events) = app.starts();
    let mut all = said(&mut events, "the replaced identity", |now| {
        now.replaced && !now.signing_keys
    })
    .await;
    goes_on(&house, 6).await;
    ends(handle, {
        while let Ok(event) = events.try_recv() {
            if let MatrixEvent::Security(now) = event {
                all.push(now);
            }
        }
        events
    })
    .await;
    assert!(
        all.iter().all(|now| now.device != DeviceTrust::Verified),
        "{all:?}"
    );
    assert_eq!(all.last().unwrap().identity, Identity::Present);
    assert_eq!(house.asked_about_keys().0, signatures);
    assert!(!house.has_signed(APP));
}

/// The same where this device has not heard of the other identity yet: the server is asked
/// before anything is signed. The key goes, and the new identity is not taken for one that
/// is verified here.
#[tokio::test(flavor = "multi_thread")]
async fn whose_identity_it_is_now_is_asked_before_this_device_is_signed() {
    let house = House::open().await;
    let (phone, _) = house.first().await;
    house.unsign("FIRST");
    phone.look_around().await;
    assert!(!phone.is_signed().await);
    house.identity_made_anew().await;
    let (signatures, _) = house.asked_about_keys();
    recovery::sign_after_start(
        phone.client.clone(),
        Door::default(),
        &recovery::SIGN_PAUSES,
    )
    .await;
    assert_eq!(house.asked_about_keys().0, signatures);
    assert!(!house.has_signed("FIRST"));
    assert!(!phone.is_signed().await);
    let status = phone.client.encryption().cross_signing_status().await;
    assert!(status.is_some_and(|status| !status.has_self_signing));
    assert_eq!(own_identity_verified(&phone.client).await, Some(false));
}

/// The tries are over with the session, however it ends.
#[tokio::test(flavor = "multi_thread")]
async fn the_tries_to_sign_this_device_end_with_the_session() {
    // Enough of them for all of `SIGN_TIME`: they do not end by themselves meanwhile.
    static PAUSES: [Duration; 120] = {
        let mut pauses = [Duration::from_millis(150); 120];
        pauses[0] = Duration::ZERO;
        pauses
    };
    let ends_so = [
        ("shutdown", Some(MatrixCmd::Shutdown)),
        ("logout", Some(MatrixCmd::Logout)),
        ("expired", None),
    ];
    let runs = ends_so.map(async |(name, end)| {
        let house = House::open().await;
        let app = App::new(name);
        app.is_not_signed(&house).await;
        let (signatures, _) = house.asked_about_keys();
        let options = WorkerOptions {
            sign_pauses: &PAUSES,
            ..WorkerOptions::agent(SecretStoreMode::File)
        };
        let (handle, mut events) = app.starts_with(options);
        let first = async {
            while house.asked_about_keys().0 == signatures {
                rt::sleep(Duration::from_millis(10)).await;
            }
        };
        rt::timeout(Duration::from_secs(60), first).await.unwrap();
        let began = Instant::now();
        let left = match end {
            Some(MatrixCmd::Shutdown) => {
                ends(handle, events).await;
                None
            }
            end => {
                match end {
                    Some(end) => handle.send(end),
                    None => house.state().trouble.expired = true,
                }
                wait_for(&mut events, "the end of the session", |e| {
                    matches!(e, MatrixEvent::NeedLogin { .. })
                })
                .await;
                house.state().trouble.expired = false;
                Some((handle, events))
            }
        };
        // (What was on its way at the end is in by then.)
        rt::sleep(Duration::from_millis(500)).await;
        // Each try asks for the account's keys first. It gets no further once the session's
        // store is closed, so the signatures alone would not tell of it.
        let asked = house.asked_about_keys();
        // For about ten tries.
        rt::sleep(Duration::from_millis(1500)).await;
        assert_eq!(house.asked_about_keys(), asked, "{name}");
        assert!(
            began.elapsed() < recovery::SIGN_TIME,
            "{name}: over by itself"
        );
        if let Some((handle, events)) = left {
            ends(handle, events).await;
        }
    });
    join_all(runs).await;
}

/// Signed, or without the key that signs: the server is not asked for anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_asks_nothing_for_a_device_that_is_signed_or_cannot_sign() {
    let house = House::open().await;
    let (signed, _) = house.first().await;
    assert!(signed.is_signed().await);
    let without_keys = Phone::log_in(&house, "SECOND").await;
    without_keys.look_around().await;
    assert!(!without_keys.is_signed().await);
    let before = house.requests();
    recovery::sign_after_start(
        signed.client.clone(),
        Door::default(),
        &recovery::SIGN_PAUSES,
    )
    .await;
    recovery::sign_after_start(
        without_keys.client.clone(),
        Door::default(),
        &recovery::SIGN_PAUSES,
    )
    .await;
    assert_eq!(house.requests(), before);
}

/// The identity that was made here did not get to the server: it signs nothing before it is
/// the account's.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_is_not_the_accounts_yet_signs_nothing() {
    let house = House::open().await;
    let phone = Phone::log_in(&house, "FIRST").await;
    house.trouble(Trouble {
        no_identity: true,
        ..Trouble::default()
    });
    let outcome = recovery::set_up(&phone.client, None).await;
    assert!(matches!(outcome, RecoveryOutcome::Failed(_)), "{outcome:?}");
    let status = phone.client.encryption().cross_signing_status().await;
    assert!(status.is_some_and(|status| status.has_self_signing));
    let before = house.asked_about_keys();
    recovery::sign_after_start(
        phone.client.clone(),
        Door::default(),
        &recovery::SIGN_PAUSES,
    )
    .await;
    assert_eq!(house.asked_about_keys(), (before.0, before.1 + 1));
    assert!(!house.has_signed("FIRST"));
}

/// The server does not say which identity the account has: nothing is signed until it does.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_signed_while_the_server_does_not_say_which_identity_there_is() {
    let house = House::open().await;
    let (phone, _) = house.first().await;
    house.unsign("FIRST");
    phone.look_around().await;
    assert!(!phone.is_signed().await);
    let (signatures, _) = house.asked_about_keys();
    house.trouble(Trouble {
        no_keys: true,
        ..Trouble::default()
    });
    let limit = Duration::from_secs(20);
    let tries = [Duration::ZERO; 2];
    assert!(!recovery::signed_here(&phone.client, &Door::default(), &tries, limit).await);
    assert_eq!(house.asked_about_keys().0, signatures);
    house.trouble(Trouble::default());
    assert!(recovery::signed_here(&phone.client, &Door::default(), &tries, limit).await);
    assert!(house.has_signed("FIRST"));
}
