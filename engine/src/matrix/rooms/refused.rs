//! A message, or a change of one, that the server refused, where the timeline does not know of it (which ones
//! those are says `held_up::refused`): it is marked in the chat like any other, an edit is shown over the
//! message, and the user can try it again or throw it away.
//!
//! `Retry` and `Discard` look into the queue themselves.

use std::collections::HashSet;

use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk::send_queue::{LocalEchoContent, SendHandle};
use matrix_sdk_ui::timeline::TimelineEventItemId;

use crate::matrix::SdkResult;
use crate::matrix::held_up::{Kind, Refused, RefusedChange, RefusedMessage, change_in};
use crate::model::{ItemRef, Message, Reaction, SendState};
use crate::text::sanitize_line;

/// The messages whose deletion was refused while the timeline says that it is on its way, until it says
/// something else.
///
/// If the user throws such a deletion away, the queue has lost it a moment before the timeline hears of
/// that. Until then it looks like one that is just going out, and it is not to be taken for that: the
/// message is there, and its text comes back.
#[derive(Default)]
pub(super) struct Deletions(HashSet<ItemRef>);

impl Deletions {
    /// Whether that of `message` has to be said to wait.
    pub(super) fn has(&self, message: &Message) -> bool {
        let is_noted = |item| self.0.contains(item);
        message.waits.deletion && message.item.as_ref().is_some_and(is_noted)
    }

    fn forget_others(&mut self, messages: &[Message]) {
        self.0.retain(|item| {
            let mut all = messages.iter();
            let message = all.find(|message| message.item.as_ref() == Some(item));
            message.is_some_and(|it| it.waits.deletion || it.delete_error.is_some())
        });
    }
}

/// Marks what was `refused` in `messages`, where the timeline has not done that. `own`: who we are.
pub(super) fn mark(
    messages: &mut [Message],
    refused: &[Refused],
    deletions: &mut Deletions,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    for one in refused {
        let is_it = |message: &&mut Message| match (&message.item, one) {
            (Some(ItemRef::Event(id)), Refused::Change(change)) => *id == change.event.as_str(),
            (Some(ItemRef::Transaction(number)), Refused::Message(refused)) => {
                *number == refused.number.as_str()
            }
            _ => false,
        };
        let Some(message) = messages.iter_mut().find(is_it) else {
            continue;
        };
        match one {
            Refused::Message(refused) => mark_message(message, refused),
            Refused::Change(change) => {
                if change.kind == Kind::Deletion && message.waits.deletion {
                    deletions.0.extend(message.item.clone());
                }
                mark_change(message, change, own, ignored);
            }
        }
    }
    deletions.forget_others(messages);
}

fn mark_message(message: &mut Message, refused: &RefusedMessage) {
    let is_known = message.state == SendState::Failed && !message.tried_again.message;
    if is_known {
        return;
    }
    message.state = SendState::Failed;
    message.tried_again.message = false;
    message.send_error = Some(refused.why.clone());
    message.send_lost = refused.is_lost;
    message.upload = None;
}

fn mark_change(
    message: &mut Message,
    change: &RefusedChange,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    match &change.kind {
        Kind::Edit => {
            // (One that the timeline knows it shows itself, and also a later one that waits.)
            let is_shown = message.edit_error.is_some() || message.waits.edit;
            let edit = change.edit.as_ref().filter(|_| !is_shown);
            if let Some(edit) = edit.and_then(|edit| edit.content()) {
                crate::matrix::convert::lay_over(message, edit, own, ignored);
            }
        }
        Kind::Reaction(key) => mark_reaction(&mut message.reactions, key),
        Kind::Vote | Kind::Deletion => {}
    }
    let (waits, again) = (&mut message.waits, &mut message.tried_again.changes);
    let (error, waits, again) = match &change.kind {
        Kind::Edit => (&mut message.edit_error, &mut waits.edit, &mut again.edit),
        Kind::Reaction(_) => (
            &mut message.reaction_error,
            &mut waits.reaction,
            &mut again.reaction,
        ),
        Kind::Vote => (&mut message.vote_error, &mut false, &mut false),
        Kind::Deletion => (
            &mut message.delete_error,
            &mut waits.deletion,
            &mut again.deletion,
        ),
    };
    *waits &= change.another_waits;
    // (What the timeline takes for a failure that may pass was refused since.)
    if error.is_none() || std::mem::take(again) {
        *error = Some(change.why.clone());
    }
}

/// Our reaction with this `key` was refused. The timeline may not show it at all.
fn mark_reaction(reactions: &mut Vec<Reaction>, key: &str) {
    let key = sanitize_line(key);
    let Some(there) = reactions.iter_mut().find(|there| there.key == key) else {
        reactions.push(Reaction {
            key,
            count: 1,
            own: true,
            failed: true,
        });
        return;
    };
    there.failed = true;
    if !there.own {
        there.own = true;
        there.count += 1;
    }
}

/// What was refused of the message `wanted`, in the send queue of `room`: changes of it, or `None` for the
/// message itself.
pub(super) async fn in_the_queue(
    room: &Room,
    wanted: &TimelineEventItemId,
) -> anyhow::Result<Vec<(Option<Kind>, SendHandle)>> {
    let (waiting, _) = room.send_queue().subscribe().await.sdk()?;
    let refused = waiting.into_iter().filter_map(|one| {
        let (change, request) = match one.content {
            LocalEchoContent::Event {
                serialized_event,
                send_handle,
                send_error: Some(_),
            } => (change_in(&serialized_event), send_handle),
            LocalEchoContent::Redaction {
                redacts,
                send_handle,
                send_error: Some(_),
                ..
            } => (Some((Kind::Deletion, redacts)), send_handle),
            LocalEchoContent::Event { .. }
            | LocalEchoContent::React { .. }
            | LocalEchoContent::Redaction { .. } => return None,
        };
        let (kind, of) = match change {
            Some((kind, event)) => (Some(kind), TimelineEventItemId::EventId(event)),
            None => (None, TimelineEventItemId::TransactionId(one.transaction_id)),
        };
        (of == *wanted).then_some((kind, request))
    });
    Ok(refused.collect())
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::message::{ReplacementMetadata, RoomMessageEventContent};
    use matrix_sdk::ruma::{owned_event_id, user_id};
    use matrix_sdk_base::store::SerializableEventContent;

    use super::*;
    use crate::matrix::held_up::UnsentEdit;
    use crate::model::{ChangesWaiting, MsgKind};

    fn mark_all(messages: &mut [Message], refused: &[Refused]) {
        let own = user_id!("@me:localhost");
        let mut deletions = Deletions::default();
        mark(messages, refused, &mut deletions, own, &HashSet::new());
    }

    fn edited_into(words: &str) -> RefusedChange {
        let event = owned_event_id!("$e:localhost");
        let content = RoomMessageEventContent::text_plain(words);
        let content = content.make_replacement(ReplacementMetadata::new(event.clone(), None));
        let content = SerializableEventContent::new(&content.into()).unwrap();
        RefusedChange {
            event,
            kind: Kind::Edit,
            edit: Some(UnsentEdit::new(content)),
            why: "too large".to_owned(),
            another_waits: false,
        }
    }

    /// The text that was refused is laid over a message only where nothing newer is shown, and never over
    /// one that is deleted. It is marked in every case.
    #[test]
    fn a_refused_edit_covers_neither_a_later_one_nor_a_deletion() {
        type Changes = fn(&mut Message);
        let cases: [(&str, Changes, &str); 4] = [
            ("the timeline does not know", |_| {}, "better"),
            (
                "the timeline shows it",
                |message| message.edit_error = Some("no".to_owned()),
                "hello",
            ),
            (
                "a later one waits",
                |message| message.waits.edit = true,
                "hello",
            ),
            (
                "it is deleted",
                |message| message.kind = MsgKind::Redacted,
                "hello",
            ),
        ];
        for (what, changes, shown) in cases {
            let mut message = Message {
                item: Some(ItemRef::Event("$e:localhost".to_owned())),
                body: "hello".to_owned(),
                own: true,
                ..Message::default()
            };
            changes(&mut message);
            let mut messages = [message];
            let refused = [Refused::Change(edited_into("better"))];
            mark_all(&mut messages, &refused);
            assert_eq!(messages[0].body, shown, "{what}");
            assert!(messages[0].edit_error.is_some(), "{what}");
        }
    }

    /// The timeline still takes each for one that waits, or says that it is tried again.
    #[test]
    fn a_refused_change_is_not_said_to_wait_unless_another_one_does() {
        let all = ChangesWaiting {
            edit: true,
            deletion: true,
            reaction: true,
            vote: false,
        };
        let kinds = [Kind::Edit, Kind::Deletion, Kind::Reaction("yes".to_owned())];
        for (n, kind) in kinds.into_iter().enumerate() {
            for (is_known, another_waits) in [(false, false), (true, false), (false, true)] {
                let mut message = Message {
                    item: Some(ItemRef::Event("$e:localhost".to_owned())),
                    waits: all,
                    ..Message::default()
                };
                if is_known {
                    message.tried_again.changes = all;
                    let before = Some("it could not be reached".to_owned());
                    (message.edit_error, message.delete_error) = (before.clone(), before.clone());
                    message.reaction_error = before;
                }
                let refused = Refused::Change(RefusedChange {
                    kind: kind.clone(),
                    another_waits,
                    ..edited_into("better")
                });
                let mut messages = [message];
                mark_all(&mut messages, &[refused]);
                let [message] = messages;
                let errors = [
                    message.edit_error,
                    message.delete_error,
                    message.reaction_error,
                ];
                assert_eq!(errors[n].as_deref(), Some("too large"));
                let of = |it: ChangesWaiting| [it.edit, it.deletion, it.reaction];
                assert_eq!(of(message.waits)[n], another_waits);
                assert!(!of(message.tried_again.changes)[n]);
                let others = of(message.waits).into_iter().filter(|waits| *waits).count();
                assert_eq!(others, 2 + usize::from(another_waits));
            }
        }
    }

    /// What the timeline says of a message that was refused for good is the same, and stays.
    #[test]
    fn a_refused_message_is_shown_so_whatever_the_timeline_says() {
        type Changes = fn(&mut Message);
        let cases: [(&str, Changes, &str, bool); 4] = [
            ("it waits", |_| {}, "too large", true),
            (
                "it is on its way",
                |message| message.upload = Some((1, 2)),
                "too large",
                true,
            ),
            (
                "it is tried again",
                |message| {
                    message.state = SendState::Failed;
                    message.tried_again.message = true;
                    message.send_error = Some("it could not be reached".to_owned());
                },
                "too large",
                true,
            ),
            (
                "the timeline knows it",
                |message| {
                    message.state = SendState::Failed;
                    message.send_error = Some("no".to_owned());
                },
                "no",
                false,
            ),
        ];
        let refused = [Refused::Message(RefusedMessage {
            number: "1".into(),
            thread: None,
            why: "too large".to_owned(),
            is_lost: true,
        })];
        for (what, changes, why, is_lost) in cases {
            let mut messages = ["1", "2"].map(|number| {
                let mut message = Message {
                    item: Some(ItemRef::Transaction(number.to_owned())),
                    state: SendState::Sending,
                    ..Message::default()
                };
                changes(&mut message);
                message
            });
            let before = messages[1].clone();
            mark_all(&mut messages, &refused);
            let [message, other] = messages;
            assert_eq!(message.send_error.as_deref(), Some(why), "{what}");
            assert!(message.failed_for_good(), "{what}");
            assert!(message.upload.is_none(), "{what}");
            assert_eq!(message.send_lost, is_lost, "{what}");
            assert_eq!(other.state, before.state, "{what}");
            assert_eq!(other.send_error, before.send_error, "{what}");
        }
    }

    /// The deletion of a message as one chat shows it, from one look to the next. What the timeline says of
    /// it: whether it is on its way. The next is whether the queue holds it as refused.
    #[test]
    fn a_refused_deletion_that_is_thrown_away_waits_until_the_timeline_knows_it() {
        let own = user_id!("@me:localhost");
        let mut deletions = Deletions::default();
        let mut shows = |on_its_way: bool, refused: &[Kind]| {
            let refused = refused.iter().map(|kind| {
                Refused::Change(RefusedChange {
                    kind: kind.clone(),
                    ..edited_into("better")
                })
            });
            let mut messages = [Message {
                item: Some(ItemRef::Event("$e:localhost".to_owned())),
                own: true,
                ..Message::default()
            }];
            messages[0].waits.deletion = on_its_way;
            let refused: Vec<_> = refused.collect();
            mark(
                &mut messages,
                &refused,
                &mut deletions,
                own,
                &HashSet::new(),
            );
            super::super::mark_held(&mut messages, false, &Default::default(), &deletions);
            let [message] = messages;
            (message.delete_error.is_some(), message.waits.deletion)
        };
        const NOT_SENT: (bool, bool) = (true, false);
        const WAITS: (bool, bool) = (false, true);
        const NOTHING: (bool, bool) = (false, false);
        // A usual one, also after one that was refused and is over.
        for _ in 0..2 {
            assert_eq!(shows(true, &[]), NOTHING);
            assert_eq!(shows(false, &[]), NOTHING);

            assert_eq!(shows(true, &[Kind::Deletion]), NOT_SENT);
            assert_eq!(shows(true, &[Kind::Deletion]), NOT_SENT);
            assert_eq!(shows(true, &[]), WAITS);
            assert_eq!(shows(true, &[]), WAITS);
            assert_eq!(shows(false, &[]), NOTHING);
        }
        // Behind an edit that was refused it waits itself. Once that is thrown away it goes, as usual.
        assert_eq!(shows(true, &[Kind::Edit]), WAITS);
        assert_eq!(shows(true, &[]), NOTHING);
    }
}
