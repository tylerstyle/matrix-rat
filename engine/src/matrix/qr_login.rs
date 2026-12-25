//! Logging this app in with a QR code: matrix-rat shows the code, a device of the account
//! scans it (MSC4388, or MSC4108 where the server has only that). What the worker tells
//! the popup in [`crate::qr_login`] about it. The exchange itself, with its store on disk,
//! is `session::by_code`; the browser app does not have it (its login would have to work
//! on an IndexedDB store from the start, as this one does on a folder).

use super::grant::CodeData;

/// The longest code for the approval page that is shown, in characters. The ones servers
/// give have six to nine; a longer one is not for people to compare.
#[cfg(not(target_family = "wasm"))]
const USER_CODE_MAX: usize = 32;

/// How far the login has come. That it is complete is told by
/// [`LoggedIn`](super::MatrixEvent::LoggedIn), as for every other way of logging in.
#[derive(Clone, PartialEq, Eq)]
pub enum QrLoginStep {
    /// The code to show.
    Code(CodeData),
    /// Another device scanned it, and shows two digits to be typed here.
    Scanned,
    /// The digits were right. The login is approved on the other device, or on the page it
    /// opens, which may show `user_code` to compare.
    Approve {
        user_code: Option<String>,
    },
    /// This device is logged in and gets the keys.
    Keys,
    Ended {
        end: QrLoginEnd,
        left: Left,
    },
}

/// Never prints the code or what the approval page shows.
impl std::fmt::Debug for QrLoginStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(_) => f.write_str("Code"),
            Self::Scanned => f.write_str("Scanned"),
            Self::Approve { user_code } => {
                write!(f, "Approve(user_code: {})", user_code.is_some())
            }
            Self::Keys => f.write_str("Keys"),
            Self::Ended { end, left } => write!(f, "Ended({end:?}, left: {left:?})"),
        }
    }
}

impl QrLoginStep {
    /// `user_code` comes from the login server: cleaned for the screen, and not shown at
    /// all when it is no code to compare (cut short, it would look like another one).
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn approve(user_code: &str) -> Self {
        let clean = crate::text::sanitize_line(user_code);
        let clean = clean.trim();
        let fits = !crate::text::is_blank(clean) && clean.chars().count() <= USER_CODE_MAX;
        Self::Approve {
            user_code: fits.then(|| clean.to_owned()),
        }
    }
}

/// Why it ended without a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrLoginEnd {
    /// The user stopped it here.
    Cancelled,
    /// The code (or the approval) was not used in time.
    Expired,
    /// The digits typed are not those of the device that scanned the code.
    WrongDigits,
    NotOffered,
    /// The homeserver typed here is reached over plain http.
    NeedsHttps,
    /// The other device named a homeserver that is not one to log in at, or that could not
    /// be reached.
    BadAddress,
    /// The other device said it was cancelled there.
    CancelledThere,
    /// It was refused where it is approved, or the approval came too late.
    NotApproved,
    /// The other device cannot do this kind of login, or not the way this one does.
    NoCommonWay,
    /// The server did not answer in time, or could not be reached.
    Unreachable,
    /// The server refused a request because there were too many: while they wait for each
    /// other, both devices ask it once a second.
    TooManyRequests,
    /// What an earlier try left on the disk could not be deleted.
    Leftover,
    /// The store of the session before is still open.
    StoreInUse,
    /// No name is free for the store of the session before.
    NoRoomAside,
    /// The login was complete, but the keyring or the disk did not take it.
    NotSaved,
    /// The server logged in another device than the one asked for, whose keys are here.
    OtherDevice,
    Failed,
}

/// What a login that did not complete may have left in the account's list of devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// Nothing: no device was made, or it was logged out again.
    Nothing,
    /// A device, if the login was approved on the other one: the answer of the server may
    /// have been on its way.
    IfApproved,
    /// A device: it could not be logged out.
    Device,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_of_the_approval_page_is_cleaned_and_a_long_one_is_not_shown() {
        let shown = |code: &str| match QrLoginStep::approve(code) {
            QrLoginStep::Approve { user_code } => user_code,
            step => panic!("{step:?}"),
        };
        assert_eq!(shown("ABCD-EFGH").as_deref(), Some("ABCD-EFGH"));
        assert_eq!(shown(" 123456\n").as_deref(), Some("123456"));
        let cleaned = shown("12\u{1b}[31m34\u{202e}").unwrap_or_default();
        assert!(!cleaned.contains(['\u{1b}', '\u{202e}']), "{cleaned:?}");
        assert_eq!(shown(&"7".repeat(USER_CODE_MAX + 1)), None);
        assert_eq!(shown(" \n"), None);
        assert_eq!(shown(""), None);
    }
}
