//! The number (transaction id) with which a message of a client goes to the server.
//!
//! A server takes a message with a number that this device has used before for the same
//! message: it sends nothing and answers with the id of the first. So every message gets a
//! number of its own, but for one that its client may repeat: that one names a key
//! ([`RetryKey`]), and the number is made of it, the same at every try and also after a
//! new start of `serve`.
//!
//! The number is not the key itself:
//! - **The room is in it.** Some servers go by the device and the number alone, whatever
//!   the room: the same key in a second room would get the id of the message in the first,
//!   and nothing would be sent.
//! - **It is a digest.** The number stands in the address of the request, where the server
//!   reads it in an encrypted room too, and the SDK writes it into its log. What the client
//!   calls its message is nobody's business there.
//! - **It begins with a word of ours.** The SDK's numbers, which are the app's too, are 32
//!   hexadecimal digits: none of them can be one of these.
//!
//! What the message says is *not* in it: the server could try out guesses at the text of
//! an encrypted message with it.

use matrix_sdk::ruma::{OwnedTransactionId, RoomId, TransactionId};
use sha2::{Digest, Sha256};

use crate::agent::retry::RetryKey;

/// What the numbers that are made of a key begin with.
const OURS: &str = "matrix-rat-retry-";

/// The number for what is sent to `room` with `key`; without a key, one that was never used.
pub(super) fn of(room: &RoomId, key: Option<&RetryKey>) -> OwnedTransactionId {
    let Some(key) = key else {
        return TransactionId::new();
    };
    // (No key holds a line end: what belongs to the room and what to the key is certain.)
    let digest = Sha256::digest(format!("{room}\n{}", key.as_str()));
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{OURS}{digest}").into()
}

#[cfg(test)]
pub(super) mod tests;
