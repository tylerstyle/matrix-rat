//! The doubt about who really sent a message in an encrypted room. In a room with a bridge some of
//! them are not right: `matrix/bridge/shields.rs` takes those away.

/// Why a message in an encrypted room cannot be fully trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shield {
    /// Sent from a device its owner has not verified (or that is unknown).
    UnverifiedDevice,
    /// The sender was verified and is not any more: their identity changed, or the user's
    /// own did.
    IdentityChanged,
    /// The sender named in the message is not the one who encrypted it.
    SenderMismatch,
    /// Arrived unencrypted although the room is encrypted.
    NotEncrypted,
    /// The key for this message did not come straight from the sender's device (it
    /// was restored from the backup or passed on by another device), or the device
    /// could not be tied to the sender. Usual for older history on a new device.
    Unconfirmed,
}

impl Shield {
    pub fn label(self) -> &'static str {
        match self {
            Shield::UnverifiedDevice => "⚠ from an unverified device",
            Shield::IdentityChanged => "⚠ sender is no longer verified: see their details",
            Shield::SenderMismatch => "⚠ sent on the sender's behalf (not this room's bridge)",
            Shield::NotEncrypted => "not encrypted",
            Shield::Unconfirmed => "sender not confirmed",
        }
    }

    /// A warning, as opposed to a remark. Messages encrypted by the room's own bridge bot
    /// have [`Shield::SenderMismatch`] cleared before reaching the UI, so a remaining
    /// mismatch is a genuine warning.
    pub fn serious(self) -> bool {
        matches!(
            self,
            Shield::UnverifiedDevice | Shield::IdentityChanged | Shield::SenderMismatch
        )
    }
}
