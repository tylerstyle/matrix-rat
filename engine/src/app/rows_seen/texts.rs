//! The links and the blocks of code of the messages on the screen: each is a part of its message that
//! can be clicked, and its number among the others says nothing of where it leads or what it copies.
//!
//! A text is taken apart once, and not for every frame that it stands in: one can be long, and a screen
//! has many.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

use crate::model::Message;
use crate::rich::Rich;

/// What can be clicked in a text, each as a number made of what it is.
#[derive(Default)]
pub(super) struct Parts {
    /// By their addresses.
    pub(super) links: Vec<u64>,
    /// By what is in them.
    pub(super) code: Vec<u64>,
}

/// The texts of the last frames, by a number made of each.
#[derive(Default)]
pub(super) struct Texts {
    now: HashMap<u64, Parts>,
    before: HashMap<u64, Parts>,
    /// The position of the message that was asked for last, and the number of its text: one can have
    /// many links.
    last: Option<(usize, u64)>,
}

impl Texts {
    /// Another frame was drawn: a text that it does not have is forgotten with the next one.
    pub(super) fn frame_is_drawn(&mut self) {
        self.before = std::mem::take(&mut self.now);
    }

    /// The messages may have changed since the last call.
    pub(super) fn look_again(mut self) -> Self {
        self.last = None;
        self
    }

    /// What can be clicked in the text of `message`, which is at position `at`.
    pub(super) fn parts(&mut self, at: usize, message: &Message, hashes: &RandomState) -> &Parts {
        let text = match self.last {
            Some((of, text)) if of == at => text,
            _ => hashes.hash_one((&message.html, &message.body)),
        };
        self.last = Some((at, text));
        self.now.entry(text).or_insert_with(|| {
            self.before.remove(&text).unwrap_or_else(|| {
                let rich = Rich::of(message.html.as_deref(), &message.body);
                let code = rich.code_blocks.iter();
                Parts {
                    links: rich.links.iter().map(|url| hashes.hash_one(url)).collect(),
                    code: code.map(|block| hashes.hash_one(&block.text)).collect(),
                }
            })
        })
    }

    /// How many texts it knows.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.now.len() + self.before.len()
    }
}
