//! What the user is told where something has not come from the server yet: first that it is not
//! known yet, then what. While nothing reaches the server, that is the reason, and it is said
//! instead ([`crate::app::App::or_unreached`]): nothing comes "in a moment" then.
//!
//! A notice on a phone shows some 35 letters, so what matters stands at the beginning.

use crate::manage::{PAST_NOT_YET, PERMISSIONS_NOT_YET};

/// Said instead of any of them while nothing reaches the server. In the words of every request that
/// failed for it ([`crate::logsafe::NOT_REACHED`]).
pub const UNREACHED: &str = "The server could not be reached. Try again later.";

/// Whether a room is in the public directory of its server.
pub const LISTED_NOT_YET: &str = "The server has not answered yet.";
/// Whether a room is encrypted.
pub const ENCRYPTED_NOT_YET: &str = "Encryption status is not known yet.";
/// A request to join that is to be withdrawn.
pub const REQUEST_NOT_YET: &str = "Your join request is not here yet. Try again in a moment.";
/// A room that was made, or joined, a moment ago.
pub const ROOM_NOT_YET: &str = "That room is not in your list yet.";

/// Whether `why` says only that something has not come from the server yet.
pub fn is_not_yet(why: &str) -> bool {
    [
        PERMISSIONS_NOT_YET,
        PAST_NOT_YET,
        LISTED_NOT_YET,
        ENCRYPTED_NOT_YET,
        REQUEST_NOT_YET,
        ROOM_NOT_YET,
    ]
    .contains(&why)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (The one on the past of a room stands in a window, which has more rows for it.)
    #[test]
    fn a_phone_shows_the_whole_first_sentence_of_each() {
        for why in [
            UNREACHED,
            PERMISSIONS_NOT_YET,
            LISTED_NOT_YET,
            ENCRYPTED_NOT_YET,
            REQUEST_NOT_YET,
            ROOM_NOT_YET,
        ] {
            let first = why.split(". ").next().unwrap();
            assert!(first.len() <= 35, "{first}: {}", first.len());
        }
    }

    #[test]
    fn a_server_that_is_not_reached_is_told_in_the_same_words_everywhere() {
        let (first, advice) = UNREACHED.split_once(". ").unwrap();
        assert_eq!(first.to_lowercase(), crate::logsafe::NOT_REACHED);
        assert_eq!(advice, "Try again later.");
    }
}
