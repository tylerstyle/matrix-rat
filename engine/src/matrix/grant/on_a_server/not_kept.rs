//! A login that is not kept here leaves nothing on the server either.
//!
//! The parts by the browser need a server with OAuth (`scripts/dev-homeserver.sh
//! tuwunel-oidc` or `continuwuity-oauth`), and skip themselves elsewhere.

use matrix_sdk::ruma::OwnedDeviceId;

use super::*;
use crate::matrix::{SecretStoreMode, WorkerOptions, spawn_with};
use crate::paths::Paths;

/// The account's devices as the server has them.
async fn devices(watch: &Client) -> Vec<OwnedDeviceId> {
    let list = watch.devices().await.expect("the devices").devices;
    let mut ids: Vec<_> = list.into_iter().map(|device| device.device_id).collect();
    ids.sort();
    ids
}

fn rat(paths: &Paths) -> (MatrixHandle, MatrixEventRx) {
    spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File))
}

async fn close(rat: MatrixHandle, mut events: MatrixEventRx) {
    rat.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

/// `who` approves the login under way in a browser of their own.
async fn approves(events: &mut MatrixEventRx, who: &(String, String)) {
    let mut address = None;
    wait_for(events, "the login page's address", |e| {
        if let MatrixEvent::BrowserLoginUrl(url) = e {
            address = Some(url.clone());
        }
        address.is_some()
    })
    .await;
    Browser::new(&who.0, &who.1)
        .visit(&address.expect("an address"))
        .await;
}

/// What the login screen says of the login that fails.
async fn failure(events: &mut MatrixEventRx) -> String {
    let waiting = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(said) => return said,
                MatrixEvent::LoggedIn { .. } => panic!("it logged in"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(LONG, waiting)
        .await
        .expect("the login goes on")
}

const LOGGED_OUT: &str = "The login was not kept: its new session was logged out again.";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_login_that_cannot_be_saved_leaves_no_device_on_the_server() {
    trace();
    let me = new_account("ratnotkept").await;
    let watch = plain_login(&me.0, &me.1).await;
    let before = devices(&watch).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{}", me.0));
    for by_browser in [false, true] {
        if by_browser && !offers_oauth().await {
            continue;
        }
        let paths = worker_paths(&root, if by_browser { "browser" } else { "password" });
        // Where the session file goes: the last step of a login fails.
        std::fs::create_dir_all(paths.session_file().join("in-the-way")).unwrap();
        let (a, mut events) = rat(&paths);
        if by_browser {
            a.send(MatrixCmd::LoginBrowser {
                homeserver: homeserver(),
            });
            approves(&mut events, &me).await;
        } else {
            a.send(MatrixCmd::LoginPassword {
                homeserver: homeserver(),
                username: me.0.clone(),
                password: me.1.clone().into(),
            });
        }
        let said = failure(&mut events).await;
        assert!(said.ends_with(LOGGED_OUT), "{said}");
        assert_eq!(devices(&watch).await, before, "by browser: {by_browser}");
        close(a, events).await;
    }
    let _ = watch.logout().await;
    let _ = std::fs::remove_dir_all(&root);
}
