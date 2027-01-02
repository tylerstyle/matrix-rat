//! The message that a finger came down on, and what of it.
//!
//! The chat may move before the finger leaves: a message comes, older ones are loaded, one goes. So the
//! message is kept by what it is, and where it stands is looked up as the touch becomes a click. In the
//! timeline that the finger saw it has an id of its own, which stays as the message is sent (its event
//! gets another name then). In another timeline that id may be a neighbour's: there only the event tells
//! which message it is, and one that had none is not found.
//!
//! Others of its kind may have come before a part of the message, too: a reaction is known by its emoji,
//! an answer of a poll by its id, a link by its address and a block of code by its text. Where the
//! message is there and that part of it is not, a tap does nothing. A long press is for the message: its
//! menu opens all the same.

use crate::action::Pane;
use crate::app::App;
use crate::app::meant::Refused;
use crate::app::rows_seen::CHAT_CHANGED;
use crate::input::{MouseButton, MouseEvent, MouseEventKind};
use crate::model::ItemRef;
use crate::ui::hit::HitId;

/// A message of a room or a thread, and the part of it that was touched. (It has no `Debug`: all of it
/// is private.)
#[derive(Clone, PartialEq, Eq)]
pub struct TouchedMessage {
    room: String,
    thread: Option<String>,
    /// The timeline in which the message has `id` ([`App::ids_of`]).
    ids_of: u64,
    id: String,
    item: Option<ItemRef>,
    /// Where it stood. This tells the messages of the demo apart, which have no ids, and where nothing
    /// comes: they move only as the user deletes one.
    index: usize,
    /// `None`: what was seen there was no part of the message any more, or something else stood there
    /// until a moment ago.
    part: Option<Part>,
}

#[derive(Clone, PartialEq, Eq)]
enum Part {
    Reaction(String),
    Answer(String),
    Link(String),
    Code(String),
    /// The message itself, or something of which it has only one.
    One(HitId),
}

impl App {
    /// The message whose part is on top at this place, if one is.
    pub(super) fn touched_message(&self, column: u16, row: u16) -> Option<TouchedMessage> {
        let (index, hit) = self.hits.message_at(column, row)?;
        let message = self.messages().get(index)?;
        let is_seen = self.is_what_is_seen(column, row);
        Some(TouchedMessage {
            room: self.room_id()?,
            thread: self.thread_key().map(str::to_owned),
            ids_of: self.ids_of,
            id: message.id.clone(),
            item: message.item.clone(),
            index,
            part: is_seen.then(|| self.part_of(index, hit)).flatten(),
        })
    }

    /// What `mouse` is for, which a touch became that had begun on `touched`. It is for nothing where
    /// the chat with that message is not what lies there now, or the message is not in it any more. Nor
    /// is a tap where nobody can say which part of the message was meant: that is told.
    pub(super) fn find_touched(
        &self,
        mouse: &MouseEvent,
        touched: &TouchedMessage,
    ) -> Result<HitId, Refused> {
        if !self.is_chat_at(mouse) {
            return Err(Refused::NotMeant);
        }
        let index = self.find_message_of(touched).ok_or(Refused::NotMeant)?;
        let part = touched.part.as_ref();
        let now = part.and_then(|part| self.hit_of(index, part));
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return Ok(now.unwrap_or(HitId::Message(index)));
        }
        now.ok_or(match part {
            Some(_) => Refused::NotMeant,
            None => Refused::Told(CHAT_CHANGED),
        })
    }

    /// Whether the chat is what lies there, whatever of it: no window, no list and no other pane.
    pub(super) fn is_chat_at(&self, mouse: &MouseEvent) -> bool {
        self.hits.ground_at(mouse.column, mouse.row) == Some(HitId::Pane(Pane::Timeline))
    }

    fn find_message_of(&self, touched: &TouchedMessage) -> Option<usize> {
        if self.room_id().as_ref() != Some(&touched.room)
            || self.thread_key() != touched.thread.as_deref()
        {
            return None;
        }
        if touched.id.is_empty() && touched.item.is_none() {
            return (touched.index < self.messages().len()).then_some(touched.index);
        }
        self.message_now(touched.ids_of, &touched.id, touched.item.as_ref())
    }

    fn part_of(&self, index: usize, hit: HitId) -> Option<Part> {
        let message = self.messages().get(index)?;
        Some(if let HitId::Reaction(_, at) = hit {
            Part::Reaction(message.reactions.get(at)?.key.clone())
        } else if let HitId::PollAnswer(_, at) = hit {
            Part::Answer(message.poll.as_ref()?.answers.get(at)?.id.clone())
        } else if let HitId::Link(_, at) = hit {
            Part::Link(self.links_of(index).into_iter().nth(at)?)
        } else if let HitId::CopyCode(_, at) = hit {
            Part::Code(message.code_blocks().into_iter().nth(at)?.text)
        } else {
            Part::One(hit)
        })
    }

    /// Where this part of the message at `index` is now.
    fn hit_of(&self, index: usize, part: &Part) -> Option<HitId> {
        let message = self.messages().get(index)?;
        match part {
            Part::Reaction(key) => {
                let at = message.reactions.iter().position(|it| it.key == *key)?;
                Some(HitId::Reaction(index, at))
            }
            Part::Answer(id) => {
                let answers = &message.poll.as_ref()?.answers;
                let at = answers.iter().position(|it| it.id == *id)?;
                Some(HitId::PollAnswer(index, at))
            }
            Part::Link(url) => {
                let at = self.find_link(index, url)?;
                Some(HitId::Link(index, at))
            }
            Part::Code(text) => {
                let at = message
                    .code_blocks()
                    .iter()
                    .position(|it| it.text == *text)?;
                Some(HitId::CopyCode(index, at))
            }
            // (Only the message that sounds has it.)
            Part::One(HitId::AudioSpeed) => {
                let is_there = self.hits.has_speed(index);
                is_there.then_some(HitId::AudioSpeed)
            }
            Part::One(hit) => Some(hit.on_message(index)),
        }
    }
}
