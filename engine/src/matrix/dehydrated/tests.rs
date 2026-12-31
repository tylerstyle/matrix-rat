//! Catching messages while logged out, tried against a homeserver made up here ([`house`]) that
//! remembers what it is told: which requests come, in which order, and whether a message that came
//! in between can be read in the end.
//!
//! [`on`] and [`FINE`] are what the feature says of itself while it is on. [`turned_off_elsewhere`]
//! and [`a_week_goes_by`] do what another app or the time would do, [`new_recovery_key`] what the
//! user asks for.
//!
//! | File | About |
//! |---|---|
//! | `on_off` | turning it on and off |
//! | `fetching` | after a login: the stored device is emptied before it is replaced |
//! | `renewal` | the weekly renewal |
//! | `elsewhere` | another app changed something meanwhile |
//! | `new_key` | the recovery key is set up, entered again, or a new one |
//! | `session` | the rest of a session: the question before a logout, the list of devices, start and end |
//! | `copies` | which of two copies of one message key stays |
//! | `start`, `own_keys` | what a session does at its start about its own device |
//! | `house` | the made-up homeserver, the devices on it, and somebody who writes to them |
//! | `server` | the same against a real homeserver (not run by `cargo test` alone) |

mod copies;
mod elsewhere;
mod fetching;
mod house;
mod new_key;
mod on_off;
mod own_keys;
mod renewal;
mod server;
mod session;
mod start;

use matrix_sdk_base::crypto::olm::InboundGroupSession;
use matrix_sdk_base::crypto::store::CryptoStore;
use serde_json::json;

use self::house::{House, Phone, SECRET, Sender, Trouble};
use super::drain::merged;
use super::*;
use crate::engine::SecretStoreMode;
use crate::matrix::recovery::{self, RecoveryOutcome, reset_key};

fn on(stored: bool, key: bool, current: bool, unfinished: bool) -> Catching {
    Catching::On {
        stored,
        key,
        current,
        unfinished,
    }
}

/// All is well.
const FINE: Catching = Catching::On {
    stored: true,
    key: true,
    current: true,
    unfinished: false,
};

/// The feature's secret as the account data has it now.
fn secret(house: &House) -> serde_json::Value {
    house.state().account[SECRET].clone()
}

/// Turns it off as another app does that knows nothing of this device: the secret and the
/// stored device go.
fn turned_off_elsewhere(house: &House) {
    let mut state = house.state();
    state
        .account
        .insert(SECRET.to_owned(), json!({ "encrypted": {} }));
    state.stored = None;
    state.waiting.clear();
}

/// Lets the renewal come due at the next look.
fn a_week_goes_by(phone: &mut Phone) {
    phone.catcher.times.renew = Duration::ZERO;
}

/// What `DevicesCmd::ResetRecoveryKey` does.
async fn new_recovery_key(phone: &Phone, may_lose: bool) -> RecoveryOutcome {
    let made =
        crate::matrix::devices::new_recovery_key(&phone.client, Some(&phone.catcher), may_lose);
    let (outcome, rest) = made.await.told();
    if let Some(rest) = rest {
        phone.catcher.finish(rest).await;
    }
    outcome
}
