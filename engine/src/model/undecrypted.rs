//! Why a message cannot be read ([`UtdWhy`], "unable to decrypt"), what it says in place of its
//! text, and what would help. The library finds the reason once, when the message comes; what this
//! device can do about it changes later, when it is verified or gets the recovery key. So the app
//! asks anew whenever that changes ([`Message::say_what_helps`]).

use super::{Message, MsgKind};
use crate::matrix::{DeviceTrust, RecoveryStatus, Security};

/// Why a message could not be decrypted, as far as the SDK can tell (its `UtdCause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtdWhy {
    /// The key is missing and nothing explains it: it may still arrive.
    NoKey,
    /// Sent while this account was not in the room.
    SentBeforeJoin,
    /// Sent before this device existed, and the account has no key backup.
    HistoryNoBackup,
    /// Sent before this device existed; there is a backup, but this device is not
    /// verified and so cannot use it.
    HistoryNeedsVerification,
    /// Sent before this device existed. It is verified, but the backup stays closed to it
    /// until the recovery key is entered: see [`Self::here`].
    HistoryNeedsRecoveryKey,
    /// The key is missing, and the backup, which may have it, is closed to this device until
    /// the recovery key is entered: see [`Self::here`].
    NoKeyNorBackup,
    /// The sender refuses to give the key to a device like this one (not verified).
    WithheldUnverified,
    /// The sender's device did not give this device the key.
    Withheld,
    /// Refused here: the sender was verified once and is not any more (their identity
    /// changed, or the user's own did).
    SenderIdentityChanged,
    /// Refused here: the sending device is not signed by its owner.
    SenderDeviceUnsigned,
    /// Refused here: the sending device is not known (deleted, or not fetched yet).
    SenderDeviceUnknown,
    /// Not encrypted in a way this program understands.
    Unsupported,
    /// Damaged or not built as it should be (the SDK's `UtdCause::Malformed`): no key
    /// will help.
    Malformed,
}

impl UtdWhy {
    /// The same as this device is now. The SDK (0.21) finds the reason once, when the message
    /// comes, and does not look at it again when the device becomes verified. It also has no
    /// reason of its own for a verified device whose key backup is closed to it: one that made
    /// the account's encryption identity itself is verified by that, and no other device can
    /// give it the key of the backup.
    pub fn here(self, security: &Security) -> Self {
        let verified = security.device == DeviceTrust::Verified;
        let locked = security.recovery == RecoveryStatus::NeedsKey;
        match self {
            Self::HistoryNeedsVerification if verified && locked => Self::HistoryNeedsRecoveryKey,
            // Not in the backup, as far as is known here.
            Self::HistoryNeedsVerification if verified => Self::NoKey,
            Self::NoKey if verified && locked => Self::NoKeyNorBackup,
            Self::NoKey
            | Self::SentBeforeJoin
            | Self::HistoryNoBackup
            | Self::HistoryNeedsVerification
            | Self::HistoryNeedsRecoveryKey
            | Self::NoKeyNorBackup
            | Self::WithheldUnverified
            | Self::Withheld
            | Self::SenderIdentityChanged
            | Self::SenderDeviceUnsigned
            | Self::SenderDeviceUnknown
            | Self::Unsupported
            | Self::Malformed => self,
        }
    }

    /// Whether entering the recovery key may help, as this device is now. It opens the key
    /// backup, and it verifies this device: so on one that is not verified it is a way beside
    /// verifying it with another.
    pub fn recovery_key_helps(self, security: &Security) -> bool {
        if security.recovery != RecoveryStatus::NeedsKey {
            return false;
        }
        match self.here(security) {
            Self::HistoryNeedsRecoveryKey | Self::NoKeyNorBackup => true,
            Self::NoKey | Self::HistoryNeedsVerification | Self::WithheldUnverified => {
                security.device != DeviceTrust::Verified
            }
            Self::SentBeforeJoin
            | Self::HistoryNoBackup
            | Self::Withheld
            | Self::SenderIdentityChanged
            | Self::SenderDeviceUnsigned
            | Self::SenderDeviceUnknown
            | Self::Unsupported
            | Self::Malformed => false,
        }
    }

    /// What the message shows in place of its text.
    pub fn text(self) -> &'static str {
        match self {
            Self::NoKey => "Unable to decrypt: the key for this message has not arrived",
            Self::SentBeforeJoin => "Unable to decrypt: sent before you joined the room",
            Self::HistoryNoBackup => {
                "Unable to decrypt: sent before this device was logged in, and your account \
                 has no key backup"
            }
            Self::HistoryNeedsVerification => {
                "Unable to decrypt: sent before this device was logged in. Verify this \
                 device to read it"
            }
            Self::HistoryNeedsRecoveryKey => {
                "Unable to decrypt: sent before this device was logged in. Enter your \
                 recovery key to read it"
            }
            Self::NoKeyNorBackup => {
                "Unable to decrypt: the key for this message has not arrived. Your recovery \
                 key may bring it"
            }
            Self::WithheldUnverified => {
                "Unable to decrypt: the sender shares keys with verified devices only. \
                 Verify this device"
            }
            Self::Withheld => {
                "Unable to decrypt: the sender's device did not share the key with this device"
            }
            Self::SenderIdentityChanged => {
                "Not decrypted: the sender is no longer verified, see their details"
            }
            Self::SenderDeviceUnsigned => {
                "Not decrypted: sent from a device its owner has not verified"
            }
            Self::SenderDeviceUnknown => {
                "Not decrypted: sent from a device that is unknown or was removed"
            }
            Self::Unsupported => "Unable to decrypt: unknown kind of encryption",
            Self::Malformed => "Unable to decrypt: the message is malformed",
        }
    }

    /// What a "Try again" that changed nothing says: what would help, if anything.
    pub fn advice(self) -> &'static str {
        match self {
            Self::NoKey | Self::Withheld => {
                "Still no key. It may come from another of your devices or from the sender."
            }
            Self::SentBeforeJoin => {
                "Still no key: messages from before you joined stay unreadable unless \
                 their keys are shared with you."
            }
            Self::HistoryNoBackup => {
                "Still no key. Without a key backup, only a key file exported from another \
                 of your devices can bring it."
            }
            Self::HistoryNeedsVerification | Self::WithheldUnverified => {
                "Still no key. Verify this device (or enter your recovery key) first."
            }
            Self::HistoryNeedsRecoveryKey | Self::NoKeyNorBackup => {
                "Still no key. Enter your recovery key: it opens the key backup."
            }
            Self::SenderIdentityChanged
            | Self::SenderDeviceUnsigned
            | Self::SenderDeviceUnknown => {
                "Still not decrypted: the sender's device does not pass this device's checks."
            }
            Self::Unsupported => "This kind of encryption is not supported.",
            Self::Malformed => "The message is malformed and cannot be decrypted.",
        }
    }
}

impl Message {
    /// Has a message that could not be decrypted say what helps this device as it is now.
    pub fn say_what_helps(&mut self, security: &Security) {
        if self.kind == MsgKind::Undecryptable
            && let Some(why) = self.utd
        {
            let text = why.here(security).text();
            if self.body != text {
                self.body = text.to_owned();
            }
        }
    }
}
