//! What becomes of a message that could not be sent for a reason that may pass: when it is tried again
//! (`outbox` does that), and what the user is told until then.

use std::time::Duration;

/// The pauses before a room goes on after a failure, by the failures in a row there.
pub(super) const PAUSES: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];

/// The text of a message that could not be sent: `reason`, and when the failure may pass,
/// that it is tried again by itself.
pub(super) fn send_error(reason: String, recoverable: bool) -> String {
    match (recoverable, reason.is_empty()) {
        (true, true) => "trying again".to_owned(),
        (true, false) => format!("{reason} · trying again"),
        (false, _) => reason,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_failure_that_may_pass_says_it_is_tried_again() {
        assert_eq!(
            super::send_error("the server could not be reached".into(), true),
            "the server could not be reached · trying again"
        );
        assert_eq!(super::send_error(String::new(), true), "trying again");
        assert_eq!(
            super::send_error("not allowed in this room".into(), false),
            "not allowed in this room"
        );
    }
}
