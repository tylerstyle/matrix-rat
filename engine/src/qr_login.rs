//! Logging in with a QR code that a device of the account scans: what the page on the
//! login screen knows at each step, and its words. The code, the field for the digits and
//! what both ways have in common are those of adding a device ([`crate::grant`]).

use crate::grant::{self, Digits, Modules};
use crate::matrix::{GrantEnd, Left, QrLoginEnd};
use crate::time::Instant;

/// The step the page shows.
#[derive(Clone)]
pub enum Step {
    /// The server is asked whether it offers this, and for a code.
    Making,
    Code(Modules),
    Digits(Digits),
    /// The login is approved on the other device; its page may show this code.
    Approve {
        user_code: Option<String>,
    },
    /// This device is logged in and gets the keys.
    Keys {
        /// The user wants to stop, and is told what that means first.
        asked: Option<KeysFocus>,
    },
    /// It is being stopped: what was begun is undone.
    Stopping {
        /// What may be left if nothing more is heard.
        left: Left,
        /// Why, where that was not the user.
        why: Option<QrLoginEnd>,
    },
    Ended {
        end: QrLoginEnd,
        left: Left,
    },
}

/// The button with the keyboard focus, when the user is asked whether to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeysFocus {
    GoOn,
    Stop,
}

/// A login by a code, from the question to the server to its end.
#[derive(Clone)]
pub struct QrLogin {
    /// The request the worker is busy with. What it says about another one is of a login
    /// that is no longer shown.
    pub request: u64,
    pub step: Step,
    /// When this step began: its buttons take Enter only after [`crate::verify::GUARD`],
    /// so that one meant for the step before does not start a login over.
    pub since: Instant,
}

/// Never prints the code, the digits or what the approval page shows.
impl std::fmt::Debug for QrLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let step = match &self.step {
            Step::Making => "making",
            Step::Code(_) => "code",
            Step::Digits(_) => "digits",
            Step::Approve { .. } => "approve",
            Step::Keys { asked: None } => "keys",
            Step::Keys { asked: Some(_) } => "keys, asked to stop",
            Step::Stopping { .. } => "stopping",
            Step::Ended { .. } => "ended",
        };
        f.debug_struct("QrLogin")
            .field("request", &self.request)
            .field("step", &step)
            .finish_non_exhaustive()
    }
}

impl QrLogin {
    pub fn new(request: u64) -> Self {
        Self {
            request,
            step: Step::Making,
            since: Instant::now(),
        }
    }

    /// Goes to `step`.
    pub fn go(&mut self, step: Step) {
        self.step = step;
        self.since = Instant::now();
    }

    /// The buttons take Enter.
    pub fn armed(&self) -> bool {
        self.since.elapsed() >= crate::verify::GUARD
    }

    /// The field for the digits, while it takes them.
    pub fn digits_mut(&mut self) -> Option<&mut Digits> {
        match &mut self.step {
            Step::Digits(digits) if !digits.sent => Some(digits),
            Step::Digits(_)
            | Step::Making
            | Step::Code(_)
            | Step::Approve { .. }
            | Step::Keys { .. }
            | Step::Stopping { .. }
            | Step::Ended { .. } => None,
        }
    }

    /// [`Self::digits_mut`], to read.
    pub fn digits(&self) -> Option<&Digits> {
        match &self.step {
            Step::Digits(digits) if !digits.sent => Some(digits),
            Step::Digits(_)
            | Step::Making
            | Step::Code(_)
            | Step::Approve { .. }
            | Step::Keys { .. }
            | Step::Stopping { .. }
            | Step::Ended { .. } => None,
        }
    }

    /// What may be left on the server if the worker is gone in the middle of this step,
    /// and nobody logged the device out.
    pub fn left_if_lost(&self) -> Left {
        match &self.step {
            Step::Making | Step::Code(_) | Step::Digits(_) => Left::Nothing,
            Step::Approve { .. } => Left::IfApproved,
            Step::Keys { .. } => Left::Device,
            Step::Stopping { left, .. } | Step::Ended { left, .. } => *left,
        }
    }
}

/// Why it ended without a login.
pub fn end_words(end: QrLoginEnd) -> &'static str {
    match end {
        QrLoginEnd::Cancelled => "Stopped.",
        QrLoginEnd::Expired => grant::end_words(GrantEnd::Expired),
        QrLoginEnd::WrongDigits => {
            "Those were not the digits of the device that scanned the code, so nothing was \
             logged in. Somebody else may have scanned your code. If you only mistyped, \
             start again with a new code."
        }
        QrLoginEnd::NotOffered => {
            "This server does not offer logging in with a QR code. Log in with the browser \
             or with your password instead."
        }
        QrLoginEnd::NeedsHttps => {
            "Logging in with a QR code needs a server that is reached over https: your \
             account's keys come this way. Log in with the browser or with your password \
             instead."
        }
        QrLoginEnd::BadAddress => {
            "The other device named a server that cannot be used to log in here: it did not \
             answer, or it is not reached over https."
        }
        QrLoginEnd::CancelledThere => grant::end_words(GrantEnd::CancelledThere),
        QrLoginEnd::NotApproved => {
            "The login was not approved: it was refused on the other device, or approved \
             too late."
        }
        QrLoginEnd::NoCommonWay => grant::end_words(GrantEnd::NoCommonWay),
        QrLoginEnd::Unreachable => grant::end_words(GrantEnd::Unreachable),
        QrLoginEnd::TooManyRequests => grant::end_words(GrantEnd::TooManyRequests),
        QrLoginEnd::Leftover => {
            "What an earlier login with a QR code left on this machine could not be \
             deleted, so no new one was started. Close any other matrix-rat that is \
             running, or delete the folder store.login in matrix-rat's data folder \
             yourself."
        }
        QrLoginEnd::StoreInUse => {
            "The local store of the session before is still in use; nothing was changed. \
             Try again in a moment."
        }
        QrLoginEnd::NoRoomAside => {
            "Too many stores of earlier logins are kept in matrix-rat's data folder \
             already (store.previous.1 and on). Move some of them elsewhere, then log in \
             again."
        }
        QrLoginEnd::NotSaved => {
            "The login could not be kept on this machine: the disk or the keyring did not \
             take it. matrix-rat's log says more."
        }
        QrLoginEnd::OtherDevice => {
            "The homeserver logged you in as another device than the one asked for, and \
             encrypted messages would not work with that. Nothing was kept here, even if \
             the other device says that the login worked."
        }
        QrLoginEnd::Failed => grant::end_words(GrantEnd::Failed),
    }
}

/// What the page adds to [`end_words`]: what became of the new device.
pub fn left_words(end: QrLoginEnd, left: Left) -> Option<&'static str> {
    match (left, end) {
        (Left::Device, _) => Some(MAY_BE_LEFT),
        (Left::IfApproved, _) => Some(LEFT_IF_APPROVED),
        // Said by the words themselves, or nothing was begun.
        (
            Left::Nothing,
            QrLoginEnd::WrongDigits
            | QrLoginEnd::NotOffered
            | QrLoginEnd::NeedsHttps
            | QrLoginEnd::Leftover
            | QrLoginEnd::StoreInUse
            | QrLoginEnd::NoRoomAside,
        ) => None,
        (
            Left::Nothing,
            QrLoginEnd::Cancelled
            | QrLoginEnd::Expired
            | QrLoginEnd::BadAddress
            | QrLoginEnd::CancelledThere
            | QrLoginEnd::NotApproved
            | QrLoginEnd::NoCommonWay
            | QrLoginEnd::Unreachable
            | QrLoginEnd::TooManyRequests
            | QrLoginEnd::NotSaved
            | QrLoginEnd::OtherDevice
            | QrLoginEnd::Failed,
        ) => Some(grant::NO_DEVICE),
    }
}

/// Said where the new device could not be logged out again.
const MAY_BE_LEFT: &str = "The new device was logged in already and could not be logged out \
     again: it may be left in your account's list of devices. Sign it out from another \
     device.";

/// Said where it ended while the login was being approved.
const LEFT_IF_APPROVED: &str = "If you approved the login on the other device already, a new \
     device may be left in your account's list of devices. Sign it out from there.";

/// Whether "new code" is a way on from `end`.
pub fn may_try_again(end: QrLoginEnd) -> bool {
    !matches!(end, QrLoginEnd::NotOffered | QrLoginEnd::NeedsHttps)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDS: [QrLoginEnd; 17] = [
        QrLoginEnd::Cancelled,
        QrLoginEnd::Expired,
        QrLoginEnd::WrongDigits,
        QrLoginEnd::NotOffered,
        QrLoginEnd::NeedsHttps,
        QrLoginEnd::BadAddress,
        QrLoginEnd::CancelledThere,
        QrLoginEnd::NotApproved,
        QrLoginEnd::NoCommonWay,
        QrLoginEnd::Unreachable,
        QrLoginEnd::TooManyRequests,
        QrLoginEnd::Leftover,
        QrLoginEnd::StoreInUse,
        QrLoginEnd::NoRoomAside,
        QrLoginEnd::NotSaved,
        QrLoginEnd::OtherDevice,
        QrLoginEnd::Failed,
    ];

    #[test]
    fn whatever_ended_it_a_device_that_may_be_left_is_said() {
        for end in ENDS {
            for left in [Left::IfApproved, Left::Device] {
                let words = left_words(end, left).unwrap_or_default();
                assert!(words.contains("may be left"), "{end:?}: {words}");
            }
            let nothing = left_words(end, Left::Nothing).unwrap_or_default();
            assert!(!nothing.contains("left"), "{end:?}: {nothing}");
        }
    }

    #[test]
    fn the_words_are_for_the_new_device_not_for_the_one_that_adds_it() {
        for end in ENDS {
            let words = end_words(end);
            for of_the_other in ["session add a device", "sessions", "got no keys"] {
                assert!(!words.contains(of_the_other), "{end:?}: {words}");
            }
        }
        for way_out in [QrLoginEnd::NotOffered, QrLoginEnd::NeedsHttps] {
            assert!(end_words(way_out).contains("browser"));
            assert!(end_words(way_out).contains("password"));
            assert!(!may_try_again(way_out));
        }
        assert!(end_words(QrLoginEnd::WrongDigits).contains("Somebody else"));
        assert!(end_words(QrLoginEnd::WrongDigits).contains("nothing was logged in"));
    }
}
