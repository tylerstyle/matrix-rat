//! The key with which a client can repeat a send without sending twice.
//!
//! When the answer to a send does not come, the client cannot know whether the message is
//! in the room. A Matrix server takes a message with the number (transaction id) of an
//! earlier one of the same device for that one: it sends nothing and gives back the id of
//! the first. So a client that means to repeat names a key of its own with the first try,
//! and the same key with the next: `serve` makes the same number of it
//! (`matrix::agent::number`), and the message is there once.
//!
//! The server does not compare what is sent. A key that comes back with another message
//! would get the id of the old one, and the new one would be lost without a word. [`Used`]
//! notices that for the keys that came since `serve` was started.

use std::collections::VecDeque;
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::LazyLock;

use super::proto::Refusal;

/// The longest key, in characters.
pub const MAX_RETRY_KEY: usize = 128;
/// What a key may be, for those who choose one.
pub const RETRY_KEY_RULE: &str = "1 to 128 characters of A-Z a-z 0-9 . _ ~ -";
/// How many keys are remembered with what they were used for.
const KEPT: usize = 1000;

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

/// What the marks are made with: chosen anew at every start, so that nobody who sees a mark
/// can try out what it was made of.
static SECRET: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// `what` as one number, by which it is known again until `serve` ends.
pub fn mark(what: impl Hash) -> u64 {
    SECRET.hash_one(what)
}

/// What the last [`KEPT`] keys were used for, newest first: a mark of each key in its room,
/// and one of what was sent with it. Neither can be read back.
#[derive(Default)]
pub struct Used(VecDeque<(u64, u64)>);

impl Used {
    /// Notes that `what` is sent to the room `room_id` with `key`. Refused if the key was
    /// used there for something else.
    pub fn note(&mut self, room_id: &str, key: &RetryKey, what: impl Hash) -> Result<(), Refusal> {
        let (key, what) = (mark((room_id, key)), mark(what));
        match self.0.iter().find(|(known, _)| *known == key) {
            Some((_, sent)) if *sent != what => Err(Refusal::bad(
                "this retry key was used for another message in this room: nothing was sent now. \
                 Repeat a message exactly as it was, and take a new key for a new one",
            )),
            Some(_) => Ok(()),
            None => {
                self.0.truncate(KEPT - 1);
                self.0.push_front((key, what));
                Ok(())
            }
        }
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

    /// A hash that is the same in every program could be made of a guess, and compared.
    #[test]
    fn a_mark_can_be_made_here_only() {
        use std::hash::{DefaultHasher, Hasher};
        let mut open = DefaultHasher::new();
        "hello".hash(&mut open);
        assert_ne!(mark("hello"), open.finish());
        assert_eq!(mark("hello"), mark("hello"));
    }

    #[test]
    fn a_key_that_was_used_for_something_else_in_the_room_is_refused() {
        let mut used = Used::default();
        let hello = ("send", "hello");
        for _ in 0..3 {
            used.note("!a", &key("1"), hello).unwrap();
        }
        // Another text, and the same text as an answer to a message.
        for other in [("send", "hullo"), ("reply", "hello")] {
            let refused = used.note("!a", &key("1"), other).unwrap_err();
            assert_eq!(refused.code, Code::BadRequest);
            assert!(refused.message.contains("a new key"), "{refused:?}");
        }
        // What was refused took nobody's place.
        used.note("!a", &key("1"), hello).unwrap();
        // Another key, and the same one in another room.
        used.note("!a", &key("2"), ("send", "hullo")).unwrap();
        used.note("!b", &key("1"), ("send", "hullo")).unwrap();
    }

    #[test]
    fn only_so_many_keys_are_remembered_and_the_oldest_goes_first() {
        let mut used = Used::default();
        for n in 0..=KEPT {
            used.note("!a", &key(&n.to_string()), n).unwrap();
        }
        assert_eq!(used.0.len(), KEPT);
        used.note("!a", &key("1"), "other").unwrap_err();
        used.note("!a", &key("0"), "other").unwrap();
        assert_eq!(used.0.len(), KEPT);
    }
}
