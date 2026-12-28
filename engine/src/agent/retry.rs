//! The key with which a client can repeat a send without sending twice.
//!
//! When the answer to a send does not come, the client cannot know whether the message is
//! in the room. A Matrix server takes a message with the number (transaction id) of an
//! earlier one of the same device for that one: it sends nothing and gives back the id of
//! the first. So a client that means to repeat names a key of its own with the first try,
//! and the same key with the next: `serve` makes the same number of it
//! (`matrix::agent::number`), and the message is there once.

use super::proto::Refusal;

/// The longest key, in characters.
pub const MAX_RETRY_KEY: usize = 128;
/// What a key may be, for those who choose one.
pub const RETRY_KEY_RULE: &str = "1 to 128 characters of A-Z a-z 0-9 . _ ~ -";

/// A key that was checked: there is no other way to one.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RetryKey(String);

/// Hand-written: a client may choose a word that says something.
impl std::fmt::Debug for RetryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RetryKey")
    }
}

impl RetryKey {
    /// `key`, which is the part `name` of a request, if it can be one.
    pub fn parse(name: &str, key: &str) -> Result<Self, Refusal> {
        let fine = (1..=MAX_RETRY_KEY).contains(&key.len())
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c));
        if fine {
            Ok(Self(key.to_owned()))
        } else {
            Err(Refusal::bad(format!("\"{name}\" must be {RETRY_KEY_RULE}")))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::super::proto::Code;
    use super::*;

    fn key(key: &str) -> RetryKey {
        RetryKey::parse("key", key).unwrap()
    }

    #[test]
    fn a_retry_key_is_a_short_word_that_can_stand_in_an_address() {
        for fine in ["a", "A-z_0.9~", "-", &"k".repeat(MAX_RETRY_KEY)] {
            assert_eq!(key(fine).as_str(), fine);
        }
        for bad in [
            "",
            &"k".repeat(MAX_RETRY_KEY + 1),
            "a/b",
            "a?b",
            "a%b",
            "a b",
            " a",
            "a\n",
            "é",
            "ａ",
            "\u{0}",
        ] {
            let refused = RetryKey::parse("retry_key", bad).unwrap_err();
            assert_eq!(refused.code, Code::BadRequest, "{bad:?}");
            assert_eq!(
                refused.message, "\"retry_key\" must be 1 to 128 characters of A-Z a-z 0-9 . _ ~ -",
                "{bad:?}"
            );
        }
        assert!(RETRY_KEY_RULE.contains(&MAX_RETRY_KEY.to_string()));
    }

    #[test]
    fn debug_shows_nothing_of_a_retry_key() {
        assert_eq!(format!("{:?}", key("launch-codes")), "RetryKey");
    }
}
