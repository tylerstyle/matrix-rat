//! Tests of what stands next to a message while a change of ours to it waits, or was refused. What they
//! look at is made in several files of the timeline.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::model::{ChangesWaiting, Message, MsgKind, PollInfo, Reaction};

/// The demo's first room on a phone, with `message` in it and nothing else.
fn shown(message: Message) -> String {
    let mut app = App::demo();
    app.rooms[0].typing = None;
    app.rooms[0].messages = vec![Message {
        sender: "bob".into(),
        time: "12:00".into(),
        day: "Today".into(),
        ..message
    }];
    let mut terminal = Terminal::new(TestBackend::new(41, 16)).unwrap();
    let draw = |frame: &mut ratatui::Frame<'_>| crate::ui::draw(frame, &mut app);
    terminal.draw(draw).unwrap();
    terminal.backend().to_string()
}

/// A deletion that has not gone out yet does not look like one that has.
#[test]
fn a_change_that_waits_says_so() {
    let deleted = Message {
        kind: MsgKind::Redacted,
        body: "Message deleted".into(),
        ..Message::default()
    };
    assert!(!shown(deleted.clone()).contains("waiting"));
    let waits = ChangesWaiting {
        deletion: true,
        ..ChangesWaiting::default()
    };
    let screen = shown(Message { waits, ..deleted });
    assert!(screen.contains("Message deleted"), "{screen}");
    assert!(screen.contains("◌ deletion waiting"), "{screen}");

    let waits = ChangesWaiting {
        edit: true,
        reaction: true,
        ..ChangesWaiting::default()
    };
    let screen = shown(Message {
        body: "Fixed the typo".into(),
        edited: true,
        waits,
        ..Message::default()
    });
    // Two of them are too much for one row.
    assert!(screen.contains("◌ edit waiting"), "{screen}");
    assert!(screen.contains("◌ reaction waiting"), "{screen}");

    let waits = ChangesWaiting {
        vote: true,
        ..ChangesWaiting::default()
    };
    let screen = shown(Message {
        body: "Where?".into(),
        poll: Some(PollInfo {
            question: "Where?".into(),
            ..PollInfo::default()
        }),
        waits,
        ..Message::default()
    });
    assert!(screen.contains("◌ vote waiting"), "{screen}");
}

/// A reaction that was refused has its ✕ in the chip, and the reason in words.
#[test]
fn a_refused_reaction_says_why() {
    let screen = shown(Message {
        body: "Ship it".into(),
        reactions: vec![Reaction {
            key: "👍".into(),
            count: 1,
            own: true,
            failed: true,
        }],
        reaction_error: Some("not allowed in this room".into()),
        ..Message::default()
    });
    assert!(screen.contains("✕ reaction not sent:"), "{screen}");
    assert!(screen.contains("this room"), "{screen}");
}

#[test]
fn a_refused_vote_says_why() {
    let screen = shown(Message {
        body: "Where?".into(),
        poll: Some(PollInfo {
            question: "Where?".into(),
            ..PollInfo::default()
        }),
        vote_error: Some("not allowed in this room".into()),
        ..Message::default()
    });
    let why = "✕ vote not sent: not allowed in this";
    assert!(screen.contains(why), "{screen}");
}
