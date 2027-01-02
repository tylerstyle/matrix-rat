//! What a window could not ask the server for while there was no connection.

use std::cell::Cell;

use tokio::time::Instant;

use super::*;
use crate::matrix::dehydrated::Catching;
use crate::matrix::devices::ServerBackup;
use crate::modal::Setting;

/// The worker asks for it again after this time in any case.
const BY_THE_CLOCK: Duration = Duration::from_secs(30);
const NOT_ASKED: &str = "Could not ask the server whether a key backup is there";
const ASKED: &str = "There is no key backup on the server";

/// What the window shows of the server and was asked: its sessions, its backup, and whether messages
/// are caught. (That the backup was asked for does not show: it is before the third of them.)
fn known(app: &App) -> Option<[bool; 3]> {
    let list = app.devices.list.as_ref()?;
    let catching = app.devices.catching?;
    Some([
        list.is_ok(),
        app.devices.backup != ServerBackup::Unknown,
        !matches!(catching, Catching::Unknown | Catching::Unreached),
    ])
}

impl Person {
    /// Until the server was not asked for any keys for a while. (After a login, or a start, the SDK
    /// fetches those of this account, and that alone has the worker look at the sessions anew.)
    async fn has_all_keys(&mut self, stage: &Stage) {
        let last = Cell::new((0, Instant::now()));
        let calm = |_: &App| {
            let requests = stage.server.requests();
            let keys = requests.iter().filter(|one| one.path.contains("/keys/"));
            let asked = keys.count();
            if asked != last.get().0 {
                last.set((asked, Instant::now()));
            }
            last.get().1.elapsed() > Duration::from_secs(1)
        };
        self.until("all keys", calm).await;
    }
}

/// The connection goes, and the window of the key backup is opened. Once the connection is back all
/// of it is there, before the clock would ask. This does not show what had the worker ask: here it
/// does so as well when nobody tells it that the sync is back. (That it asks when it is told, the
/// tests of `devices` and `verify` show.)
#[tokio::test(flavor = "multi_thread")]
async fn what_the_key_backup_window_lacks_is_there_as_the_connection_is_back() {
    let stage = Stage::new("asked-again").await;
    stage.turns.has_no_backup.store(true, Ordering::SeqCst);
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.has_all_keys(&stage).await;

    stage.connected(false);
    let opened = Instant::now();
    alice.app.perform(Action::Setting(Setting::KeyBackup));
    alice
        .until("that nothing could be asked", |app| {
            known(app) == Some([false; 3])
        })
        .await;
    let screen = alice.screen();
    assert!(screen.contains(NOT_ASKED), "{screen}");

    stage.connected(true);
    // (As the browser's page does when it hears that there is a network again.)
    alice.worker.send(MatrixCmd::NudgeSync);
    alice
        .until("all of it", |app| known(app) == Some([true; 3]))
        .await;
    let took = opened.elapsed();
    assert!(took < BY_THE_CLOCK, "{took:?}");
    let screen = alice.screen();
    assert!(screen.contains(ASKED), "{screen}");
    alice.quits().await;
}
