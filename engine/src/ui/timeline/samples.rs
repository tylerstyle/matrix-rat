//! For tests: a room with one of everything that messages are laid out from.

use std::sync::Arc;

use matrix_sdk::ruma::OwnedMxcUri;
use matrix_sdk::ruma::events::room::MediaSource;

use crate::images::testing::remote_image;
use crate::matrix::{CustomEmoji, EmotePack};
use crate::model::{
    Attachment, AudioMeta, ItemRef, MediaKind, Message, MsgKind, PollAnswer, PollInfo, Reaction,
    ReadBy, Reader, SendState, Shield, ThreadSummary,
};

/// Custom emoji: one in a text, one on reactions.
pub(crate) const BLOB: &str = "mxc://example.org/blob";
pub(crate) const PARTY: &str = "mxc://example.org/party";
/// The address in one of the messages.
pub(crate) const LINK: &str = "https://example.org/page";

pub(super) fn message(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: sender.to_owned(),
        sender_id: Some(format!("@{sender}:example.org")),
        time: "12:00".to_owned(),
        day: "Monday".to_owned(),
        body: body.to_owned(),
        own: sender == "you",
        ..Message::default()
    }
}

pub(super) fn reaction(key: &str, count: u32) -> Reaction {
    Reaction {
        key: key.to_owned(),
        count,
        own: false,
        failed: false,
    }
}

pub(super) fn readers(names: &[&str]) -> ReadBy {
    ReadBy {
        readers: names
            .iter()
            .map(|name| Reader {
                name: (*name).to_owned(),
                time: "12:01".to_owned(),
                ..Default::default()
            })
            .collect(),
        total: names.len() as u32,
    }
}

/// The line above what is new.
pub(super) fn line() -> Message {
    Message {
        id: "line".to_owned(),
        kind: MsgKind::ReadMarker,
        ..Message::default()
    }
}

/// A pack that names one of them.
pub(crate) fn party_pack() -> EmotePack {
    EmotePack {
        id: "user".into(),
        name: "Mine".into(),
        emojis: vec![CustomEmoji {
            shortcode: "party".into(),
            url: PARTY.into(),
            body: None,
            pack_name: "Mine".into(),
        }],
        stickers: Vec::new(),
        ..EmotePack::default()
    }
}

/// A room with a bit of everything the rows are made from.
pub(crate) fn all() -> Vec<Message> {
    let mut code = message("b1", "bob", "fn main() {}");
    code.html = Some("<pre><code class=\"language-rust\">fn main() {}\n</code></pre>".into());
    let mut spoiler = message("b2", "bob", "the end is near");
    spoiler.html = Some("the <span data-mx-spoiler>end</span> is near".into());
    let mut emoji = message("c1", "carol", "hi :blob: there");
    emoji.html = Some(format!(
        "hi <img data-mx-emoticon src=\"{BLOB}\" alt=\":blob:\"> there"
    ));
    emoji.reactions = vec![reaction(PARTY, 2), reaction("👍", 1)];
    let mut picture = message("c2", "carol", "cat.png");
    picture.image = Some(remote_image("mxc://example.org/cat", None));
    let mut sized = message("c3", "carol", "dog.png");
    sized.image = Some(remote_image("mxc://example.org/dog", Some((640, 480))));
    sized.image.as_mut().unwrap().caption = Some("A dog, with its caption".into());
    let mut system = message("s1", "bob", "bob changed the topic");
    system.kind = MsgKind::System;
    let mut reply = message("a3", "alice", "Yes!");
    reply.reply_to = Some(("bob".into(), "the end is near".into()));
    reply.reply_event = Some("$b2".into());
    let mut thread = message("b3", "bob", "Who is in for a thread?");
    thread.thread = Some(ThreadSummary {
        replies: 2,
        latest: Some(("alice".into(), "me".into())),
        latest_sender: None,
        unread: true,
        demo_replies: Vec::new(),
    });
    let mut emote = message("a4", "alice", "waves");
    emote.kind = MsgKind::Emote;
    let mut voice = message("a5", "alice", "🎤 note.ogg · 0:12 · 2 kB\n▁▃▆█");
    voice.file = Some(Attachment {
        key: "mxc://example.org/voice".into(),
        name: "note.ogg".into(),
        size: Some(2000),
        kind: MediaKind::Voice,
        source: Box::new(MediaSource::Plain(OwnedMxcUri::from(
            "mxc://example.org/voice",
        ))),
        audio: Some(Arc::new(AudioMeta {
            duration: Some(std::time::Duration::from_secs(12)),
            waveform: vec![100, 300, 600, 1000],
            mime: None,
        })),
        mime: None,
        gif_loop: false,
    });
    let mut poll = message("d1", "dave", "📊 Lunch?");
    poll.poll = Some(PollInfo {
        question: "Lunch?".into(),
        disclosed: true,
        max_selections: 1,
        answers: vec![
            PollAnswer {
                id: "x".into(),
                text: "Pizza".into(),
                votes: 2,
                own: false,
            },
            PollAnswer {
                id: "y".into(),
                text: "Soup".into(),
                votes: 1,
                own: true,
            },
        ],
        total_voters: 3,
        ended: false,
        editable: false,
    });
    let mut redacted = message("d2", "dave", "Message deleted");
    redacted.kind = MsgKind::Redacted;
    let mut utd = message("d3", "dave", "Unable to decrypt");
    utd.kind = MsgKind::Undecryptable;
    utd.reactions = vec![reaction(PARTY, 1)];
    let mut sending = message("y1", "you", "on my way");
    sending.state = SendState::Sending;
    let mut failed = message("y2", "you", "lost in the post");
    failed.state = SendState::Failed;
    failed.send_error = Some("too large".into());
    let mut bridged = message("e1", "erin", "from the bridge");
    bridged.shield = Some(Shield::SenderMismatch);
    let mut bridged_too = message("e2", "erin", "from the bridge too");
    bridged_too.shield = Some(Shield::SenderMismatch);
    let mut long = message(
        "f1",
        "frank",
        "A new day, and a long message that wraps over more than one row of the \
         pane, and then some more words to be sure.",
    );
    long.day = "Tuesday".into();
    long.edited = true;
    long.pinned = true;
    long.read_by = readers(&["alice", "bob"]);
    let answer = |id: &str, votes: u32, own: bool| PollAnswer {
        id: id.to_owned(),
        text: format!("Answer {id}"),
        votes,
        own,
    };
    let mut votes = message("h3", "hugo", "📊 Which days?");
    votes.poll = Some(PollInfo {
        question: "Which days?".into(),
        disclosed: false,
        max_selections: 3,
        answers: vec![
            answer("mon", 4, true),
            answer("tue", 0, false),
            answer("wed", 2, true),
            answer("thu", 1, false),
        ],
        total_voters: 5,
        ended: true,
        editable: false,
    });
    let mut refused = message("y3", "you", "an edit that was refused");
    refused.edit_error = Some("not allowed in this room".into());
    refused.reactions = vec![Reaction {
        failed: true,
        ..reaction("👎", 1)
    }];
    refused.reaction_error = Some("not allowed in this room".into());
    let mut full = message("f3", "frank", &"x".repeat(56));
    full.read_by = readers(&["carol"]);
    vec![
        message("a1", "alice", "Good morning"),
        message("a2", "alice", &format!("See {LINK} for the plan")),
        code,
        spoiler,
        emoji,
        picture,
        sized,
        system,
        reply,
        thread,
        emote,
        voice,
        poll,
        redacted,
        utd,
        sending,
        line(),
        failed,
        bridged,
        bridged_too,
        long,
        message("f2", "frank", "and https://example.com/other too"),
        full,
        sound("h1", MediaKind::Audio, "song.ogg"),
        sound("h2", MediaKind::Video, "cat.mp4"),
        votes,
        refused,
    ]
}

/// Something to play that is no voice message.
fn sound(id: &str, kind: MediaKind, name: &str) -> Message {
    let key = format!("mxc://example.org/{name}");
    let mut message = message(id, "hugo", name);
    message.file = Some(Attachment {
        source: Box::new(MediaSource::Plain(OwnedMxcUri::from(key.as_str()))),
        key,
        name: name.to_owned(),
        size: Some(2_000_000),
        kind,
        audio: None,
        mime: None,
        gif_loop: false,
    });
    message
}
