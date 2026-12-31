//! People who go by the same name are told apart by their user IDs, as "bob (@bob:example.org)".
//!
//! The Matrix library marks some of them, but not all: [`mark_namesakes`] says which it leaves out.
//! So the worker and the app have messages go through it before they are shown
//! (`matrix/rooms/to_show.rs`, `app/complete.rs`). [`Namesakes`] does the same in two steps, for an
//! archive, whose messages are written one by one.
//!
//! [`fit_name`] shortens such a name and leaves the user ID whole for as long as it can.

use std::collections::HashMap;
use std::fmt;

use super::{DeletedBy, Deletion, Message, MsgKind};

/// A name that someone else in the room goes by too, told apart as Element does:
/// `name (@user:server)`. The ID is made safe for the terminal.
pub fn disambiguated(name: &str, user_id: &str) -> String {
    format!("{name} ({})", crate::text::sanitize_line(user_id))
}

/// `shown` without the ID [`disambiguated`] put after it for `user_id`, if it has it.
fn plain_name<'a>(shown: &'a str, user_id: &str) -> &'a str {
    told_apart(shown, user_id).unwrap_or(shown)
}

/// The name in `shown` if [`disambiguated`] told it apart for `user_id`.
fn told_apart<'a>(shown: &'a str, user_id: &str) -> Option<&'a str> {
    shown
        .strip_suffix(')')?
        .strip_suffix(user_id)?
        .strip_suffix(" (")
}

/// Tells apart people of one name among `messages` where the SDK does not: it knows
/// only the members it has loaded, those without a display name not among each other,
/// and not those who left. Two user IDs seen under one name (as senders, as whom a
/// line is about, as the writers of what is quoted or of a thread's latest reply, as
/// readers) are each named with their ID; and whoever the SDK found ambiguous on one
/// of their messages is named with the ID in the quotes, thread lines, readers and
/// system lines about them too, which the SDK leaves as they were made.
///
/// Only adds what is missing: what was told apart stays as it is, and the pass may
/// be made again on what it made. Costs a lookup per name given, and nothing more
/// where nobody is to be told apart.
pub fn mark_namesakes(messages: &mut [Message]) -> bool {
    mark_namesakes_among(messages, None)
}

/// Says whether someone other than an ID (the second) goes by a name (the first)
/// beyond the messages: among the room's members, as far as they are known.
pub type Elsewhere<'a> = &'a dyn Fn(&str, &str) -> bool;

/// [`mark_namesakes`], where `elsewhere` also says who else goes by a name. Whether any
/// message changed (marks are only ever added).
pub fn mark_namesakes_among(messages: &mut [Message], elsewhere: Option<Elsewhere<'_>>) -> bool {
    let mut namesakes = Namesakes::default();
    for message in messages.iter() {
        namesakes.learn(message);
    }
    if elsewhere.is_none() && namesakes.nobody() {
        return false;
    }
    let mut changed = false;
    for message in messages.iter_mut() {
        changed |= namesakes.mark_among(message, elsewhere);
    }
    changed
}

/// Who shares a name with someone else among the messages it was shown, for
/// [`mark_namesakes`]; what it knows can be put on other messages too (an archive's,
/// written one by one after it has seen them all).
#[derive(Default)]
pub struct Namesakes {
    /// Each name with the one ID seen under it, `None` once there is a second.
    seen: HashMap<String, Option<String>>,
    /// Those the SDK found ambiguous on one of their messages.
    flagged: std::collections::HashSet<String>,
}

/// Hand-written: names and IDs stay out of logs.
impl fmt::Debug for Namesakes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Namesakes")
            .field("seen", &self.seen.len())
            .field("flagged", &self.flagged.len())
            .finish_non_exhaustive()
    }
}

impl Namesakes {
    /// Takes in the people of `message`.
    pub fn learn(&mut self, message: &Message) {
        for (name, id) in message.people() {
            match self.seen.get_mut(name) {
                Some(only) => {
                    if only.as_deref() != Some(id) {
                        *only = None;
                    }
                }
                None => {
                    self.seen.insert(name.to_owned(), Some(id.to_owned()));
                }
            }
        }
        if message.sender_ambiguous
            && let Some(id) = &message.sender_id
            && !self.flagged.contains(id)
        {
            self.flagged.insert(id.clone());
        }
    }

    /// Takes in the room's members, each a name and a user ID, after the messages:
    /// those who go by a name seen among them, as only they can change what is told
    /// apart there. A ban line about someone who wrote nothing then names them with
    /// the ID where a member goes by the same name.
    pub fn learn_members<'a>(&mut self, members: impl IntoIterator<Item = (&'a str, &'a str)>) {
        for (name, id) in members {
            if let Some(only) = self.seen.get_mut(name)
                && only.as_deref() != Some(id)
            {
                *only = None;
            }
        }
    }

    /// Nobody seen is to be told apart.
    fn nobody(&self) -> bool {
        self.flagged.is_empty() && self.seen.values().all(Option::is_some)
    }

    /// Someone else goes by `name`.
    fn shared(&self, name: &str) -> bool {
        matches!(self.seen.get(name), Some(None))
    }

    /// Whether [`Namesakes::mark`] names anyone of `message` with the ID.
    pub fn touches(&self, message: &Message) -> bool {
        message
            .people()
            .any(|(name, id)| self.shared(name) || self.flagged.contains(id))
    }

    /// Names with their IDs the people of `message` who are to be told apart.
    pub fn mark(&self, message: &mut Message) {
        self.mark_among(message, None);
    }

    /// [`Namesakes::mark`], with `elsewhere` as for [`mark_namesakes_among`]. Whether
    /// `message` changed.
    pub fn mark_among(&self, message: &mut Message, elsewhere: Option<Elsewhere<'_>>) -> bool {
        let shared = |name: &str| self.shared(name);
        let elsewhere = |name: &str, id: &str| elsewhere.is_some_and(|other| other(name, id));
        let apart =
            |name: &str, id: &str| shared(name) || self.flagged.contains(id) || elsewhere(name, id);
        // Whether `shown` was told apart just now.
        let tell = |shown: &mut String, id: &str| {
            let now = told_apart(shown.as_str(), id).is_none() && apart(shown.as_str(), id);
            if now {
                *shown = disambiguated(shown.as_str(), id);
            }
            now
        };
        let mut changed = false;
        if let Some(id) = &message.sender_id
            && !message.sender_ambiguous
            && (shared(&message.sender) || elsewhere(&message.sender, id))
        {
            message.sender_ambiguous = true;
            changed = true;
        }
        if let (Some((name, _)), Some(id)) = (&mut message.reply_to, &message.reply_sender) {
            changed |= tell(name, id);
        }
        if let Some(thread) = &mut message.thread
            && let (Some((name, _)), Some(id)) = (&mut thread.latest, &thread.latest_sender)
        {
            changed |= tell(name, id);
        }
        for reader in &mut message.read_by.readers {
            if let Some(id) = &reader.id
                && !reader.ambiguous
                && apart(&reader.name, id)
            {
                reader.ambiguous = true;
                changed = true;
            }
        }
        // Whoever deleted it, unless the name shown is the user ID itself.
        if let Some(Deletion {
            by: DeletedBy::Other { user_id, name },
            ..
        }) = &mut message.deleted
            && name != user_id
        {
            changed |= tell(name, user_id);
        }
        // A line that begins with whom it is about ("bob joined").
        if let Some((name, id)) = &message.subject
            && apart(name, id)
        {
            let whole = disambiguated(name, id);
            if !message.body.starts_with(&whole)
                && let Some(rest) = message.body.strip_prefix(name.as_str())
                && let Some(rest) = rest.strip_prefix(' ')
            {
                message.body = format!("{whole} {rest}");
                changed = true;
            }
        }
        // And one that ends with who did it ("bob was banned by carol").
        if message.kind == MsgKind::System
            && let Some(id) = &message.sender_id
            && message
                .subject
                .as_ref()
                .is_some_and(|(_, about)| about != id)
            && apart(&message.sender, id)
            && let Some(rest) = message.body.strip_suffix(message.sender.as_str())
            && rest.ends_with(" by ")
        {
            message.body = format!("{rest}{}", disambiguated(&message.sender, id));
            changed = true;
        }
        changed
    }
}

impl Message {
    /// The people the message names, each by their name as given (not told apart)
    /// and user ID: its sender, whom its line is about, whoever wrote what it quotes,
    /// the latest reply of its thread, its readers, and whoever deleted it.
    fn people(&self) -> impl Iterator<Item = (&str, &str)> {
        let sender = self
            .sender_id
            .as_deref()
            .filter(|_| self.kind != MsgKind::ReadMarker)
            .map(|id| (self.sender.as_str(), id));
        let subject = self
            .subject
            .as_ref()
            .map(|(name, id)| (name.as_str(), id.as_str()));
        let quoted = self
            .reply_to
            .as_ref()
            .zip(self.reply_sender.as_deref())
            .map(|((name, _), id)| (plain_name(name, id), id));
        let latest = self.thread.as_ref().and_then(|thread| {
            let (name, _) = thread.latest.as_ref()?;
            let id = thread.latest_sender.as_deref()?;
            Some((plain_name(name, id), id))
        });
        let readers = self.read_by.readers.iter().filter_map(|reader| {
            let id = reader.id.as_deref()?;
            Some((reader.name.as_str(), id))
        });
        let deleter = match &self.deleted {
            Some(Deletion {
                by: DeletedBy::Other { user_id, name },
                ..
            }) => Some((plain_name(name, user_id), user_id.as_str())),
            _ => None,
        };
        sender
            .into_iter()
            .chain(subject)
            .chain(quoted)
            .chain(latest)
            .chain(readers)
            .chain(deleter)
    }
}

/// `shown`, a name as it is shown (told apart by [`disambiguated`] or not), in at most
/// `columns` columns. Too wide, a told-apart name is shortened before its user ID,
/// which is what tells the two apart and stays whole; where not even one letter of the
/// name fits beside it, the ID alone is shown; where that does not fit either, the
/// whole is cut from its end, as any other name is.
pub fn fit_name(shown: &str, columns: usize) -> String {
    use crate::text::{truncate, width};
    if width(shown) <= columns {
        return shown.to_owned();
    }
    if let Some(at) = shown.rfind(" (@")
        && shown.ends_with(')')
    {
        let (name, id) = shown.split_at(at);
        let id_width = width(id);
        // A letter and "…" at least.
        if columns >= id_width + 2 {
            return truncate(name, columns - id_width) + id;
        }
        let bare = &id[2..id.len() - 1];
        if width(bare) <= columns {
            return bare.to_owned();
        }
    }
    truncate(shown, columns)
}

#[cfg(test)]
mod tests;
