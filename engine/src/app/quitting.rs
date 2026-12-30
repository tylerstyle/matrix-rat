//! The user asks to quit (a key, the palette), and something would be lost with the app: a recovery
//! key that is being made, a voice message, a pasted picture, a message begun to somebody there is
//! no chat with yet. One question names all of it, and quitting once more within a few seconds goes
//! ahead, unless something new came in between. (Files that were attached or dropped are not among
//! it: they stay where they were. Drafts are kept.)
//!
//! A signal or a closed window asks nothing ([`App::quit`]). The browser has no Quit; whatever would
//! load its page again asks for each of them by itself ([`App::apply_update`]).

use super::App;
use crate::recovery::LEAVE_AGAIN;
use crate::text::join_and;
use crate::time::Instant;

#[derive(Debug, Default)]
pub(crate) struct Quitting {
    /// What the last question named, and when.
    asked: Option<(Lost, Instant)>,
}

/// What would be lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lost {
    /// A recovery key is being made: a new one, or the first.
    key: Option<Key>,
    /// Voice messages that are not sent, the one being recorded with them.
    voice: usize,
    recording: bool,
    /// Pictures from the clipboard, which only we have in a file.
    pictures: usize,
    /// A message to somebody there is no chat with yet.
    message: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    New,
    First,
}

/// One of them in words.
struct Thing {
    /// Alone, as a sentence without its end, and what becomes of it.
    alone: String,
    then: &'static str,
    /// Among others.
    among: String,
    /// Where there is little room.
    short: String,
}

impl Lost {
    /// Nothing of it is missing in `named`. (A recording that has ended meanwhile is a voice message
    /// like any other: that is not more than was named.)
    fn is_all_in(&self, named: &Self) -> bool {
        // Every field is named, so that a new one is not left out.
        let Self {
            key,
            voice,
            recording,
            pictures,
            message,
        } = *self;
        key.is_none_or(|key| named.key == Some(key))
            && voice <= named.voice
            && recording <= named.recording
            && pictures <= named.pictures
            && message <= named.message
    }

    fn things(&self) -> Vec<Thing> {
        // Every field is named, so that a new one is not left out.
        let Self {
            key,
            voice,
            recording,
            pictures,
            message,
        } = *self;
        let mut things = Vec::new();
        if let Some(key) = key {
            let (alone, then) = match key {
                Key::New => ("A new recovery key is being made", "it would not be shown"),
                Key::First => ("Recovery is being set up", "its key would not be shown"),
            };
            things.push(Thing {
                alone: alone.to_owned(),
                then,
                among: "the recovery key that is being made".to_owned(),
                short: "new key".to_owned(),
            });
        }
        match voice {
            0 => {}
            1 if recording => things.push(Thing {
                alone: "A voice message is being recorded".to_owned(),
                then: IT,
                among: "the voice message being recorded".to_owned(),
                short: "voice message".to_owned(),
            }),
            n => things.push(Thing::waiting(n, "voice message", "voice message")),
        }
        if pictures > 0 {
            things.push(Thing::waiting(pictures, "pasted picture", "picture"));
        }
        if message {
            things.push(Thing {
                alone: "The message you began is not sent".to_owned(),
                then: IT,
                among: "the message you began".to_owned(),
                short: "message".to_owned(),
            });
        }
        things
    }

    /// The question, or nothing if nothing is lost. `fits`: whether there is room for all of a
    /// text.
    fn question(&self, fits: impl Fn(&str) -> bool) -> Option<String> {
        let things = self.things();
        let full = match things.as_slice() {
            [] => return None,
            [Thing { alone, then, .. }] => {
                format!("{alone}. Quit again to leave anyway: {then}.")
            }
            all => {
                let all: Vec<&str> = all.iter().map(|thing| thing.among.as_str()).collect();
                format!(
                    "You would lose {}. Quit again to leave anyway.",
                    join_and(&all)
                )
            }
        };
        if fits(&full) {
            return Some(full);
        }
        // What to do stands first: a window too narrow even for this cuts the end off.
        let short: Vec<String> = things.into_iter().map(|thing| thing.short).collect();
        Some(format!("Quit again to leave. Lost: {}", short.join(", ")))
    }
}

const IT: &str = "it would be lost";

impl Thing {
    /// So many wait to be sent.
    fn waiting(n: usize, what: &str, short: &str) -> Self {
        match n {
            1 => Self {
                alone: format!("A {what} is not sent yet"),
                then: IT,
                among: format!("a {what}"),
                short: short.to_owned(),
            },
            n => Self {
                alone: format!("{n} {what}s are not sent yet"),
                then: "they would be lost",
                among: format!("{n} {what}s"),
                short: format!("{n} {short}s"),
            },
        }
    }
}

impl Quitting {
    /// A picture or a recording has just begun to be among what would be lost: the last question was
    /// not about this one, even if it named as many.
    pub(super) fn something_came(&mut self) {
        self.asked = None;
    }
}

impl App {
    /// The user asked to quit. A recovery key on the screen is saved first; whatever else would be
    /// lost is asked about once.
    pub(crate) fn quit_asked(&mut self) {
        if self.unsaved_key_holds() || self.quitting_asks() {
            self.asks_for_it_again();
        } else {
            self.should_quit = true;
        }
    }

    /// Asks, unless nothing is lost, or no more than what was just asked about.
    fn quitting_asks(&mut self) -> bool {
        let asked = self.quitting.asked.take();
        let lost = self.lost_by_quitting();
        let screen = self.screen;
        let fits = |text: &str| crate::ui::notice_fits(screen, text);
        let Some(question) = lost.question(fits) else {
            return false;
        };
        let now = Instant::now();
        let is_answer = |(named, at): (Lost, Instant)| {
            lost.is_all_in(&named) && now.saturating_duration_since(at) < LEAVE_AGAIN
        };
        if asked.is_some_and(is_answer) {
            return false;
        }
        self.quitting.asked = Some((lost, now));
        self.show_toast(question);
        true
    }

    fn lost_by_quitting(&self) -> Lost {
        let recording = self.recording().is_some();
        let key = match self.devices.recovery_reset {
            true => Key::New,
            false => Key::First,
        };
        Lost {
            key: self.devices.recovery_request.map(|_| key),
            voice: self.attach.voices_unsent() + usize::from(recording),
            recording,
            pictures: self.attach.pasted_unsent(),
            message: self.message_unsent(),
        }
    }
}

#[cfg(test)]
impl Quitting {
    /// The last question was asked so long ago that nothing is an answer to it any more.
    pub(super) fn was_long_ago(&mut self) {
        let (_, at) = self.asked.as_mut().expect("it asked");
        *at = at.checked_sub(LEAVE_AGAIN).unwrap();
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Quitting { asked });

#[cfg(test)]
mod tests;
