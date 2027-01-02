//! A finger on a message, and on what hangs on one, while the chat moves under it.

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::layout::Rect;

use super::*;
use crate::app::calls::CALL_CHANGED;
use crate::app::meant::Refused;
use crate::app::rows_seen::{CHAT_CHANGED, JUST_MOVED};
use crate::images::ImageStore;
use crate::images::testing::{kitty, remote_image};
use crate::model::{
    Attachment, ItemRef, MediaKind, MsgKind, PollAnswer, PollInfo, Reaction, SendState,
    ThreadSummary,
};
use crate::time::given::GivenClock;
use crate::ui::hit::Button;

/// A click at this place.
fn click((column, row): (u16, u16), button: MouseButton) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(button),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// What a touch came to, in words.
type Came = Vec<String>;

/// A message on the server. Each has a sender of its own, and so a line with the name.
fn said(id: &str, body: &str) -> Message {
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("$ev{id}"))),
        sender: format!("ann{id}"),
        sender_id: Some(format!("@ann{id}:example.org")),
        time: "12:00".into(),
        body: body.into(),
        ..Message::default()
    }
}

/// One of ours that the server does not have yet.
fn on_its_way(id: &str, body: &str) -> Message {
    Message {
        item: Some(ItemRef::Transaction(format!("txn{id}"))),
        own: true,
        state: SendState::Sending,
        ..said(id, body)
    }
}

pub(super) fn words(ids: &[&str]) -> Vec<Message> {
    ids.iter()
        .map(|id| said(id, &format!("words of {id}")))
        .collect()
}

fn reaction(key: &str) -> Reaction {
    Reaction {
        key: key.into(),
        count: 2,
        own: false,
        failed: false,
    }
}

fn poll(id: &str, answers: &[&str]) -> Message {
    let answers = answers.iter().map(|answer| PollAnswer {
        id: format!("{answer}-{id}"),
        text: format!("answer {answer}"),
        votes: 0,
        own: false,
    });
    Message {
        poll: Some(PollInfo {
            question: format!("question {id}"),
            disclosed: true,
            max_selections: 1,
            answers: answers.collect(),
            total_voters: 0,
            ended: false,
            editable: false,
        }),
        ..said(id, "poll")
    }
}

fn sound(id: &str) -> Attachment {
    let key = format!("mxc://example.org/{id}");
    Attachment {
        source: Box::new(MediaSource::Plain(key.clone().into())),
        key,
        name: "voice.ogg".into(),
        kind: MediaKind::Voice,
        size: Some(12_000),
        audio: None,
        mime: None,
        gif_loop: false,
    }
}

impl Seat {
    /// A chat as a phone shows it, over the whole screen, with these messages and nothing new.
    pub(super) fn in_chat(messages: Vec<Message>) -> Self {
        let mut seat = Self::new(&["Alpha", "Beta"]);
        let rooms = ["Alpha", "Beta"].map(read).into();
        seat.app.on_matrix(MatrixEvent::Rooms(rooms));
        seat.app.images = ImageStore::new(kitty());
        seat.app.open_room(seat.at("Alpha"));
        seat.messages(messages);
        seat.draw();
        seat
    }

    /// The chat's messages are these now. They are not drawn yet.
    fn messages(&mut self, messages: Vec<Message>) {
        self.app.on_matrix(MatrixEvent::Timeline {
            room_id: self.app.room_id().unwrap(),
            generation: self.app.generation,
            messages,
            reached_start: true,
            detached: None,
        });
    }

    pub(super) fn position(&self, id: &str) -> usize {
        let item = Some(ItemRef::Event(format!("$ev{id}")));
        let messages = self.app.messages().iter();
        let is_it = |message: &Message| message.item == item;
        messages.clone().position(is_it).expect("it is in the chat")
    }

    pub(super) fn selected(&self) -> Option<&str> {
        let at = self.app.timeline.selected?;
        Some(&self.app.messages()[at].id)
    }

    /// Whose menu is open, by the message's own id.
    pub(super) fn menu_of(&self) -> Option<&str> {
        if let Some(Modal::Menu(menu)) = &self.app.modal
            && let Target::Message(message) | Target::Link { message, .. } = &menu.target
        {
            Some(&message.id)
        } else {
            None
        }
    }

    /// Where the last frame has these words.
    fn find(&self, words: &str) -> (u16, u16) {
        let screen = self.terminal.backend().to_string();
        let found = screen.lines().enumerate().find_map(|(row, line)| {
            let (before, _) = line.split_once(words)?;
            Some((crate::text::width(before) - 1, row))
        });
        let (column, row) = found.unwrap_or_else(|| panic!("no {words:?} in:\n{screen}"));
        (column as u16, row as u16)
    }

    /// What has come of the touches until now.
    fn came(&mut self) -> Came {
        let mut came = Vec::new();
        came.extend(self.selected().map(|id| format!("selected {id}")));
        while let Ok(command) = self.commands.try_recv() {
            match command {
                MatrixCmd::ToggleReaction {
                    item: ItemRef::Event(event),
                    key,
                    ..
                } => came.push(format!("reacted to {event} with {key}")),
                MatrixCmd::VotePoll {
                    poll_event_id,
                    answers,
                    ..
                } => came.push(format!("voted in {poll_event_id} for {answers:?}")),
                MatrixCmd::OpenThread { root, .. } => came.push(format!("opened thread {root}")),
                _ => {}
            }
        }
        for request in self.app.take_os_requests() {
            if let OsRequest::Open(address) = request {
                came.push(format!("went to {address}"));
            }
        }
        let copied = self.app.pending_copy.take();
        came.extend(copied.map(|text| format!("copied {}", text.as_str())));
        if let Some(Modal::UserInfo(person)) = &self.app.modal {
            came.push(format!("asked who {} is", person.user_id));
        }
        came.extend(self.menu_of().map(|id| format!("menu of {id}")));
        let picture = self.app.images.viewer_info();
        came.extend(picture.map(|picture| format!("looked at {}", picture.key)));
        came
    }
}

/// A kind of message: one with this id.
type Kind = fn(&str) -> Message;

/// Something that can hang on a message: what it is called, messages that have it, and what there is
/// to click on the one at this position.
type Hangs = (&'static str, Kind, fn(usize) -> HitId);

const PARTS: [Hangs; 10] = [
    ("its words", |id| said(id, "words"), HitId::Message),
    ("its sender", |id| said(id, "words"), HitId::Sender),
    (
        "a link",
        |id| said(id, &format!("https://example.org/{id}")),
        |at| HitId::Link(at, 0),
    ),
    (
        "a reaction",
        |id| Message {
            reactions: vec![reaction("👍"), reaction("🎉")],
            ..said(id, "words")
        },
        |at| HitId::Reaction(at, 1),
    ),
    (
        "an answer of a poll",
        |id| poll(id, &["yes", "no"]),
        |at| HitId::PollAnswer(at, 1),
    ),
    (
        "a picture",
        |id| Message {
            image: Some(remote_image(
                &format!("mxc://example.org/{id}"),
                Some((40, 40)),
            )),
            ..said(id, "cat.png")
        },
        HitId::Image,
    ),
    (
        "a file",
        |id| Message {
            file: Some(sound(id)),
            ..said(id, "▶ Voice message")
        },
        HitId::PlayMedia,
    ),
    (
        "the message it replies to",
        |id| Message {
            reply_to: Some(("eve".into(), format!("before {id}"))),
            reply_event: Some(format!("$evbefore{id}")),
            ..said(id, "words")
        },
        HitId::ReplyQuote,
    ),
    (
        "its thread",
        |id| Message {
            thread: Some(ThreadSummary {
                replies: 3,
                latest: None,
                latest_sender: None,
                unread: false,
                demo_replies: Vec::new(),
            }),
            ..said(id, "words")
        },
        HitId::Thread,
    ),
    (
        "a block of code",
        |id| Message {
            html: Some(format!("<pre><code>code of {id}\n</code></pre>")),
            ..said(id, "code")
        },
        |at| HitId::CopyCode(at, 0),
    ),
];

/// What comes of a touch that began on a part of the second message of the chat. `news`: another
/// message like it has come since, and the one after it is under the finger. `knows`: the page knows
/// what the finger came down on, as it does of a finger and not of a mouse.
fn of_a_touch(
    (what, kind, part): (&str, Kind, fn(usize) -> HitId),
    button: MouseButton,
    news: bool,
    knows: bool,
) -> Came {
    let clock = GivenClock::start();
    let mut messages = vec![said("before1", "one"), said("before2", "two")];
    messages.extend(["1", "2"].map(kind));
    let mut seat = Seat::in_chat(messages.clone());
    clock.pass(JUST_MOVED);
    let mut finger = seat.down(part(seat.position("1")));
    if news {
        messages.push(kind("3"));
        seat.messages(messages);
        seat.draw();
        let now = seat.app.hits.at(finger.at.0, finger.at.1);
        assert_eq!(now, Some(part(seat.position("2"))), "{what}: it has moved");
    }
    if !knows {
        finger.touched = None;
        // (What has only just come there is not clicked in every case.)
        clock.pass(JUST_MOVED);
    }
    seat.app.timeline.selected = None;
    seat.came();
    seat.click(&finger, button);
    let came = seat.came();
    assert!(!came.is_empty(), "{what}: nothing came of it");
    came
}

/// A message comes while a finger is on another one, and moves that up. The tap is still for what it
/// was put on, and the menu of a long press is that message's: Delete is in it.
#[test]
fn a_touch_is_for_the_message_that_the_finger_came_down_on() {
    for part in PARTS {
        for button in [MouseButton::Left, MouseButton::Right] {
            let what = part.0;
            if matches!(what, "its sender" | "an answer of a poll") && button == MouseButton::Right
            {
                // There is no menu on a name, and none on an answer.
                continue;
            }
            let still = of_a_touch(part, button, false, true);
            assert_eq!(still, of_a_touch(part, button, false, false), "{what}");
            // (A mouse is for what it points at.)
            let neighbour = of_a_touch(part, button, true, false);
            assert_ne!(still, neighbour, "{what}");
            let moved = of_a_touch(part, button, true, true);
            assert_eq!(moved, still, "{what}, with {button:?}");
        }
    }
}

/// The newest message is one that the finger is not on, and another one is under the finger than the
/// one it was put on: where that was is told by what it is, and not by its place.
#[test]
fn a_long_press_opens_the_menu_of_its_message_however_the_chat_has_changed() {
    let news: [(&str, &[&[&str]]); 5] = [
        ("one came", &[&["1", "2", "3", "4"]]),
        (
            "several came, one after the other",
            &[
                &["1", "2", "3", "4"],
                &["1", "2", "3", "4", "5"],
                &["1", "2", "3", "4", "5", "6"],
            ],
        ),
        ("older ones were loaded", &[&["8", "9", "1", "2", "3"]]),
        ("one below it is gone", &[&["1", "2"]]),
        (
            "so many came that it is out of sight",
            &[&[
                "1", "2", "3", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m",
                "n", "o", "p", "q", "r", "s", "t", "u",
            ]],
        ),
    ];
    for (what, lists) in news {
        let mut seat = Seat::in_chat(words(&["1", "2", "3"]));
        let finger = seat.down(HitId::Message(1));
        for list in lists {
            seat.messages(words(list));
            seat.draw();
        }
        seat.click(&finger, MouseButton::Right);
        assert_eq!(seat.menu_of(), Some("2"), "{what}");
        assert_eq!(seat.selected(), Some("2"), "{what}");
    }
}

/// Another message at its place is no reason to open the menu of that one, or to do anything to it.
#[test]
fn a_touch_on_a_message_that_is_gone_does_nothing() {
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::in_chat(words(&["1", "2", "3"]));
        let finger = seat.down(HitId::Message(1));
        seat.messages(words(&["1", "3", "4"]));
        seat.draw();
        let now = seat.app.hits.at(finger.at.0, finger.at.1);
        assert_eq!(now, Some(HitId::Message(1)), "another one is there");
        seat.click(&finger, button);
        assert_eq!((seat.selected(), seat.menu_of()), (None, None));
        assert_eq!(seat.toast(), None);
    }
}

/// The server has it now, and its event has another name than what was sent: it is the same message
/// all the same, and the menu is the one it has by now.
#[test]
fn a_message_that_is_sent_under_the_finger_is_still_the_one() {
    let sent = |id: &str| Message {
        own: true,
        ..said(id, "ours")
    };
    let mut seat = Seat::in_chat(vec![said("1", "one"), on_its_way("2", "ours")]);
    let finger = seat.down(HitId::Message(1));
    seat.messages(vec![said("1", "one"), sent("2"), said("3", "three")]);
    seat.draw();
    seat.click(&finger, MouseButton::Right);
    assert_eq!(seat.menu_of(), Some("2"));
    let Some(Modal::Menu(menu)) = &seat.app.modal else {
        panic!("no menu");
    };
    let Target::Message(target) = &menu.target else {
        panic!("another menu");
    };
    assert!(target.on_server);
}

/// The chat is read anew, and every message has another id of the timeline's own by then: the one
/// that the message had is its neighbour's. Its event is still the same.
#[test]
fn a_message_is_not_taken_for_the_one_that_has_its_number_in_another_timeline() {
    let renamed = |id: &str, message: Message| Message {
        id: id.into(),
        ..message
    };
    let anew = |seat: &mut Seat, messages: Vec<Message>| {
        seat.app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!Alpha".into(),
            generation: seat.app.generation,
        });
        seat.messages(messages);
        seat.draw();
    };
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::in_chat(words(&["1", "2", "3"]));
        let finger = seat.down(HitId::Message(1));
        let messages = vec![
            renamed("2", said("1", "one")),
            renamed("3", said("2", "two")),
            renamed("4", said("3", "three")),
        ];
        anew(&mut seat, messages);
        seat.click(&finger, button);
        assert_eq!(seat.selected(), Some("3"), "the same event");

        // One that was on its way, and has been sent since: nothing tells which one it is.
        let mut seat = Seat::in_chat(vec![said("1", "one"), on_its_way("2", "ours")]);
        let finger = seat.down(HitId::Message(1));
        let messages = vec![
            renamed("2", said("1", "one")),
            renamed("3", said("2", "ours")),
        ];
        anew(&mut seat, messages);
        seat.click(&finger, button);
        assert_eq!((seat.selected(), seat.menu_of()), (None, None));
    }
}

/// The reactions of a message, the answers of a poll and the links in a text are told apart by what
/// they are: others may have come before them.
#[test]
fn a_part_of_a_message_is_known_by_what_it_is() {
    let reacted = |keys: &[&str]| Message {
        reactions: keys.iter().map(|key| reaction(key)).collect(),
        ..said("1", "words")
    };
    let links = |ids: &[&str]| {
        let all: Vec<String> = ids
            .iter()
            .map(|id| format!("https://example.org/{id}"))
            .collect();
        said("1", &all.join(" "))
    };
    let (reaction, answer, link): (HitId, HitId, HitId) = (
        HitId::Reaction(0, 0),
        HitId::PollAnswer(0, 0),
        HitId::Link(0, 0),
    );
    let cases: [(&str, HitId, Message, Message, &[&str]); 6] = [
        (
            "a reaction came before it",
            reaction,
            reacted(&["👍"]),
            reacted(&["🎉", "👍"]),
            &["reacted to $ev1 with 👍"],
        ),
        (
            "the reaction was taken back",
            reaction,
            reacted(&["👍", "🎉"]),
            reacted(&["🎉"]),
            &[],
        ),
        (
            "the answers have another order",
            answer,
            poll("1", &["yes", "no"]),
            poll("1", &["no", "yes"]),
            &["selected 1", "voted in $ev1 for [\"yes-1\"]"],
        ),
        (
            "the answer is gone",
            answer,
            poll("1", &["yes", "no"]),
            poll("1", &["no", "maybe"]),
            &[],
        ),
        (
            "a link came before it",
            link,
            links(&["a"]),
            links(&["b", "a"]),
            &["selected 1", "went to https://example.org/a"],
        ),
        (
            "the link is another one",
            link,
            links(&["a"]),
            links(&["b"]),
            &[],
        ),
    ];
    let clock = GivenClock::start();
    for (what, on, before, after, want) in cases {
        let mut seat = Seat::in_chat(vec![before.clone()]);
        clock.pass(JUST_MOVED);
        let finger = seat.down(on);
        seat.messages(vec![after.clone()]);
        seat.draw();
        seat.came();
        seat.tap(&finger);
        assert_eq!(seat.came(), want, "{what}");

        if what == "the answers have another order" {
            // There is no menu on an answer.
            continue;
        }
        // The menu is the message's, whatever has become of its part.
        let mut seat = Seat::in_chat(vec![before]);
        let finger = seat.down(on);
        seat.messages(vec![after]);
        seat.draw();
        seat.click(&finger, MouseButton::Right);
        assert_eq!(seat.menu_of(), Some("1"), "{what}");
    }
}

/// A line more of the one who wrote the message before.
fn more(of: &str, id: &str) -> Message {
    Message {
        sender: format!("ann{of}"),
        sender_id: Some(format!("@ann{of}:example.org")),
        ..said(id, "more")
    }
}

/// A name for it, the chat, what comes into it, what stood at a place and what does then, and what a tap
/// on that would do.
type Moved = (
    &'static str,
    Vec<Message>,
    Message,
    (HitId, HitId),
    &'static str,
);

/// `news` has just come into a chat with these messages and has moved `is` to where `was` stood until
/// then: the chat, and that place.
fn just_moved(
    clock: &GivenClock,
    messages: &[Message],
    news: &Message,
    (was, is): (HitId, HitId),
) -> (Seat, (u16, u16)) {
    let after = [messages, std::slice::from_ref(news)].concat();
    let at = Seat::in_chat(after.clone()).down(is).at;
    let mut seat = Seat::in_chat(messages.to_vec());
    // (The chat itself has come to this place only now.)
    clock.pass(JUST_MOVED);
    assert_eq!(seat.app.hits.at(at.0, at.1), Some(was));
    seat.messages(after);
    seat.draw();
    assert_eq!(seat.app.hits.at(at.0, at.1), Some(is));
    seat.came();
    (seat, at)
}

/// The chat moves as the hand is on its way, and an answer or a reaction comes to where it goes: one of
/// another message, the neighbour in the same poll, or the one under the words that were aimed at. Nobody
/// sees that in time. So it is not taken, whether a finger or a mouse does it, and the user is told. A
/// moment later it is.
#[test]
fn a_tap_gives_no_vote_to_what_has_just_come_to_its_place() {
    let clock = GivenClock::start();
    let polls = |ids: &[&str]| -> Vec<Message> {
        let all = ids.iter().map(|id| poll(id, &["yes", "no"]));
        all.collect()
    };
    let reacted = |ids: &[&str]| -> Vec<Message> {
        let all = ids.iter().map(|id| Message {
            reactions: vec![reaction("👍")],
            ..said(id, "words")
        });
        all.collect()
    };
    let answer = HitId::PollAnswer;
    let cases: [Moved; 5] = [
        (
            "the answer of another poll",
            polls(&["1", "2"]),
            poll("3", &["yes", "no"]),
            (answer(0, 1), answer(1, 1)),
            "voted in $ev2 for [\"no-2\"]",
        ),
        (
            "the next answer",
            polls(&["1"]),
            more("1", "2"),
            (answer(0, 0), answer(0, 1)),
            "voted in $ev1 for [\"no-1\"]",
        ),
        (
            "the first answer, where the question was",
            polls(&["1"]),
            more("1", "2"),
            (HitId::Message(0), answer(0, 0)),
            "voted in $ev1 for [\"yes-1\"]",
        ),
        (
            "the same reaction of another message",
            reacted(&["1", "2"]),
            reacted(&["3"]).remove(0),
            (HitId::Reaction(0, 0), HitId::Reaction(1, 0)),
            "reacted to $ev2 with 👍",
        ),
        (
            "the reaction, where the words were",
            reacted(&["1"]),
            more("1", "2"),
            (HitId::Message(0), HitId::Reaction(0, 0)),
            "reacted to $ev1 with 👍",
        ),
    ];
    for (what, messages, news, places, done) in cases {
        for by_finger in [true, false] {
            let touch = |seat: &Seat, at| {
                let mut finger = seat.down_at(at);
                finger.touched = finger.touched.filter(|_| by_finger);
                finger
            };
            let (mut seat, at) = just_moved(&clock, &messages, &news, places);
            let finger = touch(&seat, at);
            assert!(!seat.app.is_tap_meant(at, finger.touched.as_ref()));
            seat.tap(&finger);
            assert_eq!(seat.came(), Came::new(), "{what}");
            assert_eq!(seat.toast(), Some(CHAT_CHANGED), "{what}");

            clock.pass(JUST_MOVED);
            let finger = touch(&seat, at);
            assert!(seat.app.is_tap_meant(at, finger.touched.as_ref()));
            seat.tap(&finger);
            assert_eq!(seat.came().last().map(String::as_str), Some(done), "{what}");
            // Who did now what that says would take it back.
            assert_eq!(seat.toast(), None, "{what}");
        }
    }
}

/// An answer of a poll has just slid away from this place, and what `is_next` tells from the others stands
/// there: of a message of somebody else with these words, or between the two.
fn answer_has_gone(clock: &GivenClock, body: &str, is_next: IsNext) -> Gone {
    let messages = vec![poll("1", &["yes", "no"]), said("2", body)];
    // So many lines come that it is at a place where an answer was.
    let gone = (1..8).find_map(|lines| {
        let mut seat = Seat::in_chat(messages.clone());
        clock.pass(JUST_MOVED);
        let before = seat.app.hits.entries().to_vec();
        let mut messages = messages.clone();
        messages.push(Message {
            body: vec!["news"; lines].join("\n"),
            ..more("2", "3")
        });
        seat.messages(messages.clone());
        seat.draw();
        let answers = before
            .iter()
            .filter(|(_, hit)| matches!(hit, HitId::PollAnswer(..)));
        let mut places = answers.flat_map(|(at, _)| at.positions());
        let at = places.find(|at| seat.app.hits.at(at.x, at.y).is_some_and(is_next))?;
        seat.came();
        Some(Gone {
            seat,
            at: (at.x, at.y),
            messages,
        })
    });
    gone.expect("it comes to where an answer stood")
}

/// Tells it from the others.
type IsNext = fn(HitId) -> bool;

struct Gone {
    seat: Seat,
    at: (u16, u16),
    /// What is in the chat by now.
    messages: Vec<Message>,
}

/// What can come to where an answer stood, and the words of the message below the poll.
const IN_ITS_PLACE: [(&str, IsNext); 3] = [
    ("words", |hit| matches!(hit, HitId::Message(_))),
    ("https://example.org", |hit| matches!(hit, HitId::Link(..))),
    ("the line between", |hit| hit == ON_THE_CHAT),
];

/// The answer that the user aims at slides away as the hand is on its way, and plain words, a link or the
/// empty line between two messages come there. The tap is for none of them, and the user is told, for
/// they have missed the answer. So it is, too, where older messages have come that are not drawn yet. A
/// moment later a tap there is for what it is on.
#[test]
fn a_tap_where_an_answer_has_just_gone_is_told() {
    let clock = GivenClock::start();
    for (body, is_next) in IN_ITS_PLACE {
        for (by_finger, older_came) in [(true, false), (false, false), (true, true), (false, true)]
        {
            let what = format!("{body}, by a finger: {by_finger}, older ones: {older_came}");
            let Gone {
                mut seat,
                at,
                messages,
            } = answer_has_gone(&clock, body, is_next);
            if older_came {
                seat.messages([vec![said("0", "older")], messages].concat());
            }
            let touch = |seat: &Seat| {
                let mut finger = seat.down_at(at);
                finger.touched = finger.touched.filter(|_| by_finger);
                finger
            };
            let finger = touch(&seat);
            assert!(
                !seat.app.is_tap_meant(at, finger.touched.as_ref()),
                "{what}"
            );
            seat.tap(&finger);
            assert_eq!(seat.came(), Came::new(), "{what}");
            assert_eq!(seat.toast(), Some(CHAT_CHANGED), "{what}");

            clock.pass(JUST_MOVED);
            let finger = touch(&seat);
            assert!(seat.app.is_tap_meant(at, finger.touched.as_ref()), "{what}");
            seat.tap(&finger);
            assert_ne!(seat.toast(), Some(CHAT_CHANGED), "{what}");
        }
    }
}

/// Only a tap can have been for the answer: there is no menu on one.
#[test]
fn a_long_press_where_an_answer_has_just_gone_is_told_nothing() {
    let clock = GivenClock::start();
    for (body, is_next) in IN_ITS_PLACE {
        let Gone { mut seat, at, .. } = answer_has_gone(&clock, body, is_next);
        seat.click(&seat.down_at(at), MouseButton::Right);
        assert_eq!(seat.toast(), None, "{body}");
    }
}

/// On an upright phone each of these notices is there whole: one that is cut stays longer, and it ends
/// with what to do.
#[test]
fn the_notice_of_a_change_fits_on_a_phone() {
    for words in [CHAT_CHANGED, CALL_CHANGED, JUST_CHANGED] {
        assert!(crate::text::width(words) <= 36, "{words}");
    }
}

/// On a screen where it is cut all the same, a click on it opens the whole of it, as with every other.
#[test]
fn the_notice_of_a_change_that_is_cut_can_be_opened() {
    let mut seat = Seat::in_chat(vec![said("1", "words")]);
    seat.terminal = Terminal::new(TestBackend::new(28, 40)).unwrap();
    // (A phone has one row for it.)
    seat.app.set_platform(crate::platform::Platform::Browser);
    seat.app.set_key_bar(true);
    seat.app.show_toast(CHAT_CHANGED);
    seat.draw();
    seat.tap(&seat.down(HitId::ToastDetails));
    assert!(matches!(seat.app.modal, Some(Modal::Toast(_))));
}

/// A link says nothing in the user's name, and opens at once.
#[test]
fn a_link_that_has_just_come_to_its_place_opens() {
    let clock = GivenClock::start();
    let linked = |id: &str| said(id, &format!("https://example.org/{id}"));
    let (mut seat, at) = just_moved(
        &clock,
        &["1", "2"].map(linked),
        &linked("3"),
        (HitId::Link(0, 0), HitId::Link(1, 0)),
    );
    seat.tap(&seat.down_at(at));
    assert_eq!(seat.came(), ["selected 2", "went to https://example.org/2"]);
}

/// Where nobody can say which part of a message was meant, only a tap on it is told so. The menu of a
/// long press is the message's. And if that has gone meanwhile, or the chat, nothing happens, as with
/// every other message.
#[test]
fn a_touch_on_what_has_just_come_there_is_told_only_as_a_tap_on_its_message() {
    let clock = GivenClock::start();
    let reacted = Message {
        reactions: vec![reaction("👍")],
        ..said("1", "words")
    };
    let news = more("1", "2");
    let places = (HitId::Message(0), HitId::Reaction(0, 0));
    let begin = || just_moved(&clock, std::slice::from_ref(&reacted), &news, places);

    let (mut seat, at) = begin();
    seat.click(&seat.down_at(at), MouseButton::Right);
    assert_eq!(seat.menu_of(), Some("1"));
    assert_eq!(seat.toast(), None);

    for button in [MouseButton::Left, MouseButton::Right] {
        let (mut seat, at) = begin();
        let finger = seat.down_at(at);
        seat.messages(vec![news.clone()]);
        seat.draw();
        seat.click(&finger, button);
        assert_eq!((seat.came(), seat.toast()), (Came::new(), None));

        let (mut seat, at) = begin();
        let finger = seat.down_at(at);
        seat.app.perform(Action::CloseChat);
        seat.draw();
        seat.came();
        seat.click(&finger, button);
        assert_eq!((seat.menu_of(), seat.toast()), (None, None));
        assert!(seat.commands.try_recv().is_err());
    }
}

/// Who has moved the chat themselves knows what comes there, and is not made to wait.
#[test]
fn a_tap_gives_a_vote_at_once_where_the_user_has_scrolled() {
    let _clock = GivenClock::start();
    let ids: Vec<String> = (1..=20).map(|id| id.to_string()).collect();
    let messages = ids.iter().map(|id| poll(id, &["a", "b", "c", "d"]));
    let mut seat = Seat::in_chat(messages.collect());
    let all = seat.app.hits.entries().to_vec();
    let answers = all
        .iter()
        .filter(|(_, hit)| matches!(hit, HitId::PollAnswer(..)));
    let places: Vec<_> = answers.map(|(at, hit)| ((at.x, at.y), *hit)).collect();
    seat.app.on_event(InputEvent::Scroll {
        column: 5,
        row: 10,
        lines: -1,
    });
    seat.draw();
    let other = places.into_iter().find_map(|((column, row), was)| {
        let now = seat.app.hits.at(column, row)?;
        let is_another = now != was && matches!(now, HitId::PollAnswer(..));
        is_another.then_some((column, row))
    });
    let at = other.expect("an answer stands where another one was");
    seat.came();
    seat.tap(&seat.down_at(at));
    let came = seat.came();
    assert!(came.iter().any(|it| it.starts_with("voted")), "{came:?}");
}

/// A swipe still runs, line by line, and a finger stops it. What is under it has just moved, also where
/// the same picture lies there still. What stands beside the chat has not, and counts as ever. Nor has
/// anything where the end was reached, or a moment after the last line.
#[test]
fn what_a_swipe_has_just_moved_is_told_from_what_stands_still() {
    let clock = GivenClock::start();
    let pictured = |id: &str| Message {
        image: Some(remote_image(
            &format!("mxc://example.org/{id}"),
            Some((40, 40)),
        )),
        ..said(id, "cat.png")
    };
    let mut messages: Vec<Message> = (1..=60).map(|id| pictured(&id.to_string())).collect();
    messages.push(poll("61", &["yes", "no"]));
    let mut seat = Seat::in_chat(messages);
    clock.pass(JUST_MOVED);
    let chat = seat.app.hits.rect_of(ON_THE_CHAT).expect("it is drawn");
    let middle = (chat.x + 3, chat.y + chat.height / 2);
    let button = seat.down(HitId::Do(Action::CloseChat)).at;
    let run = |seat: &mut Seat, lines| {
        seat.app.on_event(InputEvent::Scroll {
            column: middle.0,
            row: middle.1,
            lines,
        });
        seat.draw();
    };
    assert!(!seat.app.has_just_moved(middle));
    let mut same_picture = false;
    for _ in 0..chat.height {
        let was = seat.app.hits.at(middle.0, middle.1);
        run(&mut seat, -1);
        let is = seat.app.hits.at(middle.0, middle.1);
        same_picture |= is == was && matches!(is, Some(HitId::Image(_)));
        assert!(seat.app.has_just_moved(middle), "{was:?}, then {is:?}");
        assert!(!seat.app.has_just_moved(button));
        clock.pass(JUST_MOVED);
        assert!(!seat.app.has_just_moved(middle));
    }
    assert!(same_picture);

    run(&mut seat, 500);
    clock.pass(JUST_MOVED);
    run(&mut seat, 1);
    assert!(!seat.app.has_just_moved(middle), "it was at its end");
}

/// A reaction came while nothing was drawn yet, or the message was changed and has another link or
/// another block of code first: the finger came down on what was seen there, which is not what has its
/// number by now. Nor does a click without a finger go there.
#[test]
fn a_part_of_a_message_that_has_moved_unseen_gives_its_touch_to_no_other_one() {
    let reacted = |keys: &[&str]| Message {
        reactions: keys.iter().map(|key| reaction(key)).collect(),
        ..said("1", "words")
    };
    let linked = |ids: &[&str]| {
        let all = ids.iter().map(|id| format!("https://example.org/{id}"));
        said("1", &all.collect::<Vec<_>>().join(" "))
    };
    let code = |texts: &[&str]| {
        let blocks = texts
            .iter()
            .map(|text| format!("<pre><code>{text}\n</code></pre>"));
        Message {
            html: Some(blocks.collect()),
            ..said("1", "code")
        }
    };
    let cases: [(HitId, Message, Message); 3] = [
        (
            HitId::Reaction(0, 0),
            reacted(&["👍"]),
            reacted(&["🎉", "👍"]),
        ),
        (HitId::Link(0, 0), linked(&["a"]), linked(&["b", "a"])),
        (HitId::CopyCode(0, 0), code(&["a"]), code(&["b", "a"])),
    ];
    for (part, before, after) in cases {
        let mut seat = Seat::in_chat(vec![before.clone()]);
        let at = seat.down(part).at;
        seat.messages(vec![after.clone()]);
        let finger = seat.down_at(at);
        seat.draw();
        seat.came();
        seat.tap(&finger);
        assert_eq!(seat.came(), Came::new(), "{part:?}");
        // (Its message is known all the same.)
        seat.click(&finger, MouseButton::Right);
        assert_eq!(seat.menu_of(), Some("1"), "{part:?}");

        let mut seat = Seat::in_chat(vec![before]);
        seat.messages(vec![after]);
        seat.came();
        let touched = None;
        seat.tap(&Finger { at, touched });
        assert_eq!(seat.came(), Came::new(), "{part:?}");
        assert_eq!(seat.toast(), Some(CHAT_CHANGED), "{part:?}");
    }
}

/// The free space over a short chat, the line "new" and the button to the newest message are no
/// message: whatever has come under the finger since, it was not aimed at.
#[test]
fn a_finger_beside_the_messages_means_none_that_has_come_under_it() {
    let linked = |id: &str| said(id, "https://example.org");
    // Where the link of the first message goes as the second one comes.
    let later = Seat::in_chat(vec![linked("1"), linked("2")]);
    let at = later.down(HitId::Link(0, 0)).at;
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::in_chat(vec![linked("1")]);
        assert_eq!(seat.app.hits.at(at.0, at.1), Some(ON_THE_CHAT));
        let finger = seat.down_at(at);
        seat.messages(vec![linked("1"), linked("2")]);
        seat.draw();
        let now = seat.app.hits.at(at.0, at.1);
        assert_eq!(now, Some(HitId::Link(0, 0)), "a link is there now");
        seat.came();
        seat.click(&finger, button);
        // A tap on the chat itself selects its newest message, as it always did.
        let want: &[&str] = match button {
            MouseButton::Left => &["selected 2"],
            _ => &[],
        };
        assert_eq!(seat.came(), want);
    }
}

const ON_THE_CHAT: HitId = HitId::Pane(Pane::Timeline);

#[test]
fn a_finger_on_the_line_of_what_is_new_means_no_message_that_has_come_there() {
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::in_chat(words(&["1", "2"]));
        seat.app.close_chat();
        seat.rooms(&["Alpha", "Beta"]);
        seat.app.unread.settle_immediately();
        seat.app.open_room(seat.at("Alpha"));
        seat.messages(words(&["1", "2", "3"]));
        seat.draw();
        let line = |app: &App| {
            let is_line = |message: &Message| message.kind == MsgKind::ReadMarker;
            app.messages().iter().position(is_line)
        };
        assert!(line(&seat.app).is_some());
        let at = seat.find("new");
        assert_eq!(seat.app.hits.at(at.0, at.1), Some(ON_THE_CHAT));
        let finger = seat.down_at(at);
        seat.messages(words(&["1", "2", "3", "4"]));
        seat.draw();
        let now = seat.app.hits.at(at.0, at.1);
        assert!(matches!(now, Some(HitId::Message(_) | HitId::Sender(_))));
        seat.app.timeline.selected = None;
        seat.came();
        seat.click(&finger, button);
        assert_eq!(seat.menu_of(), None);
        assert!(seat.app.modal.is_none());
        assert_ne!(seat.selected(), Some("3"));
    }
}

/// More messages than the screen has rows, all of the same person: there is one in each row.
fn long_chat() -> Seat {
    let messages = (0..60).map(|n| Message {
        sender: "ann".into(),
        sender_id: Some("@ann:example.org".into()),
        ..said(&format!("{n}"), &format!("words of {n} {}", "x".repeat(24)))
    });
    Seat::in_chat(messages.collect())
}

const TO_NEWEST: HitId = HitId::Button(Button::JumpToNewest);

/// The button goes as the newest message is there, and one of the messages is at its place.
#[test]
fn a_finger_on_the_button_to_the_newest_message_means_no_message() {
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = long_chat();
        seat.app.timeline.scroll = 9;
        seat.draw();
        let finger = seat.down(TO_NEWEST);
        seat.app.timeline.scroll = 0;
        seat.draw();
        let now = seat.app.hits.at(finger.at.0, finger.at.1);
        assert_eq!(now, Some(HitId::Message(59)), "a message is there now");
        seat.came();
        seat.click(&finger, button);
        assert_eq!(seat.came(), Came::new());
    }
    // (Where it still is, it does what it did.)
    let mut seat = long_chat();
    seat.app.timeline.scroll = 9;
    seat.draw();
    let finger = seat.down(TO_NEWEST);
    seat.tap(&finger);
    assert_eq!(seat.app.timeline.scroll, 0);
}

/// And the other way round: the button, or the line of a call with its own, comes over the message.
#[test]
fn a_finger_on_a_message_presses_no_button_that_has_come_over_it() {
    let mut seat = long_chat();
    seat.app.timeline.scroll = 9;
    seat.draw();
    let at = seat.down(TO_NEWEST).at;
    seat.app.timeline.scroll = 0;
    seat.draw();
    let finger = seat.down_at(at);
    seat.app.timeline.scroll = 9;
    seat.draw();
    assert_eq!(seat.app.hits.at(at.0, at.1), Some(TO_NEWEST));
    seat.tap(&finger);
    assert_eq!(seat.app.timeline.scroll, 9);
    assert_eq!(seat.selected(), Some("59"));

    let call = HitId::Do(Action::OpenCall);
    let ring = |participants| {
        let alpha = RoomSummary {
            call_participants: participants,
            ..read("Alpha")
        };
        MatrixEvent::Rooms(vec![alpha, read("Beta")])
    };
    let mut seat = long_chat();
    seat.app.on_matrix(ring(1));
    seat.draw();
    let at = seat.down(call).at;
    seat.app.on_matrix(ring(0));
    seat.draw();
    let finger = seat.down_at(at);
    let under = seat.app.hits.at(at.0, at.1);
    let Some(HitId::Message(message) | HitId::Sender(message)) = under else {
        panic!("no message under the finger: {under:?}");
    };
    let id = seat.app.messages()[message].id.clone();
    seat.app.on_matrix(ring(1));
    seat.draw();
    assert_eq!(seat.app.hits.at(at.0, at.1), Some(call));
    seat.came();
    seat.click(&finger, MouseButton::Right);
    seat.tap(&finger);
    assert_eq!(seat.app.take_os_requests(), Vec::new());
    assert!(seat.selected().is_none_or(|selected| selected == id));
}

/// The pill with the speed is there only on the message that sounds: a finger that came down on it
/// means no other one's.
#[test]
fn a_finger_on_the_speed_of_a_sound_is_for_that_sound() {
    let with_speed = |ids: &[&str], on: &str| {
        let sounds = ids.iter().map(|id| Message {
            file: Some(sound(id)),
            ..said(id, "▶ Voice message")
        });
        let mut seat = Seat::in_chat(sounds.collect());
        let of = HitId::Message(seat.position(on));
        let row = seat.app.hits.last_rect_of(of).unwrap();
        let pill = Rect::new(row.right() - 4, row.y, 4, 1);
        seat.app.hits.add(pill, HitId::AudioSpeed);
        seat
    };
    let seat = with_speed(&["1", "2"], "1");
    let finger = seat.down(HitId::AudioSpeed);
    let Some(Touched::Message(touched)) = finger.on() else {
        panic!("it is a part of a message");
    };
    for (sounds, want) in [("1", Ok(HitId::AudioSpeed)), ("2", Err(Refused::NotMeant))] {
        let seat = with_speed(&["1", "2", "3"], sounds);
        let at = seat.down(ON_THE_CHAT).at;
        let tap = click(at, MouseButton::Left);
        assert_eq!(seat.app.find_touched(&tap, touched), want);
        let long = click(at, MouseButton::Right);
        let menu = want.unwrap_or(HitId::Message(seat.position("1")));
        assert_eq!(seat.app.find_touched(&long, touched), Ok(menu));
    }
}

/// Another chat, a thread, a window or the room list is there by then: the finger has nothing to do
/// with any of it.
#[test]
fn a_touch_on_a_message_does_nothing_to_what_has_taken_its_place() {
    type Cover = fn(&mut Seat);
    let covers: [(&str, Cover); 4] = [
        ("another chat", |seat| {
            seat.app.open_room(seat.at("Beta"));
            seat.messages(words(&["1", "2", "3"]));
        }),
        ("the room list", |seat| seat.app.close_chat()),
        ("a window", |seat| seat.app.perform(Action::OpenPalette)),
        ("a thread", |seat| {
            seat.app.open_thread(2);
            seat.messages(words(&["3", "1", "2", "4", "5", "6", "7", "8"]));
        }),
    ];
    for (what, cover) in covers {
        for button in [MouseButton::Left, MouseButton::Right] {
            let mut seat = Seat::in_chat(words(&["1", "2", "3"]));
            let finger = seat.down(HitId::Message(1));
            cover(&mut seat);
            seat.draw();
            let (focus, modal) = (seat.app.focus, seat.app.modal.is_some());
            seat.came();
            seat.click(&finger, button);
            assert_eq!(seat.came(), Came::new(), "{what}");
            assert_eq!(
                (seat.app.focus, seat.app.modal.is_some()),
                (focus, modal),
                "{what}"
            );
            assert_eq!(seat.toast(), None, "{what}");
        }
    }
}

/// The demo's messages have no ids, and stay where they are.
#[test]
fn a_touch_in_the_demo_is_for_the_message_that_is_there() {
    for button in [MouseButton::Left, MouseButton::Right] {
        let mut seat = Seat::in_chat(Vec::new());
        seat.app = App::demo();
        seat.app.open_room(0);
        seat.draw();
        let on = seat.app.hits.entries().iter().rev();
        let on = on
            .map(|(_, id)| *id)
            .find(|id| matches!(id, HitId::Message(_)));
        let Some(HitId::Message(at)) = on else {
            panic!("no message in the demo");
        };
        let rect = seat.app.hits.last_rect_of(HitId::Message(at)).unwrap();
        let finger = seat.down_at((rect.right() - 1, rect.y));
        seat.click(&finger, button);
        assert_eq!(seat.app.timeline.selected, Some(at));
        let menu = matches!(seat.app.modal, Some(Modal::Menu(_)));
        assert_eq!(menu, button == MouseButton::Right);
    }
}

/// Nothing of a message is in the logs: no id, no text, no address.
#[test]
fn what_a_finger_touched_in_a_chat_is_not_printed() {
    for (what, kind, part) in PARTS {
        let seat = Seat::in_chat(vec![kind("secret")]);
        let touch = seat.down(part(0)).touched.unwrap();
        let printed = format!("{touch:?}");
        assert_eq!(printed, "Touch { on: Message, window: None }", "{what}");
    }
    let seat = Seat::in_chat(Vec::new());
    let touch = seat.app.touched_at(20, 20);
    assert_eq!(format!("{:?}", touch.on), "Chat");
}
