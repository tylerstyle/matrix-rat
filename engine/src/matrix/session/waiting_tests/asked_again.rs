//! What a window could not ask the server for while there was no connection.

use super::*;
use crate::matrix::dehydrated::Catching;
use crate::matrix::devices::ServerBackup;
use crate::matrix::verify::Identity;
use crate::modal::Setting;

/// The worker asks for it again after this time in any case.
const BY_THE_CLOCK: Duration = Duration::from_secs(30);
const NOT_ASKED: &str = "Could not ask the server whether a key backup is there";
const ASKED: &str = "There is no key backup on the server";

/// What the window shows of the server and was asked: its sessions, its backup, whether messages are
/// caught, and whether the account has an identity. (That the backup was asked for does not show: it
/// is before the third of them.)
fn known(app: &App) -> Option<[bool; 4]> {
    let list = app.devices.list.as_ref()?;
    let catching = app.devices.catching?;
    let security = app.verify.security?;
    Some([
        list.is_ok(),
        app.devices.backup != ServerBackup::Unknown,
        !matches!(catching, Catching::Unknown | Catching::Unreached),
        security.identity != Identity::Unknown,
    ])
}

/// The app starts without a connection, and the window of the key backup is opened. As the connection
/// is back all of it is there: nothing of it waits for the clock.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_key_backup_window_lacks_is_there_as_the_connection_is_back() {
    let stage = Stage::new("asked-again").await;
    stage.turns.has_no_backup.store(true, Ordering::SeqCst);
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.quits().await;

    stage.connected(false);
    let began = tokio::time::Instant::now();
    let mut alice = Person::starts(&stage.root);
    alice
        .until("the session", |app| app.user_id.is_some())
        .await;
    alice.app.perform(Action::Setting(Setting::KeyBackup));
    alice
        .until("that nothing could be asked", |app| {
            known(app) == Some([false; 4])
        })
        .await;
    let screen = alice.screen();
    assert!(screen.contains(NOT_ASKED), "{screen}");

    stage.connected(true);
    // (As the browser's page does when it hears that there is a network again.)
    alice.worker.send(MatrixCmd::NudgeSync);
    alice
        .until("all of it", |app| known(app) == Some([true; 4]))
        .await;
    assert!(began.elapsed() < BY_THE_CLOCK, "{:?}", began.elapsed());
    let screen = alice.screen();
    assert!(screen.contains(ASKED), "{screen}");
    alice.quits().await;
}
