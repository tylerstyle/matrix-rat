use ratatui::style::Style;

use super::super::marker::{MISMATCH_MARK, marker};
use crate::images::{Graphics, ImageStore};
use crate::model::{Message, MsgKind, Shield, ThreadSummary, demo_rooms};
use crate::theme::{DEFAULT_THEME, Role, Theme};
use crate::ui::hit::HitId;
use crate::ui::timeline::lay::build_rows;
use crate::ui::timeline::tests::{by, dotted, headers, rows_of};

#[test]
fn rows_fit_and_group_by_sender() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let room = &demo_rooms()[0];
    let images = ImageStore::new(Graphics::halfblocks());
    for max in [10, 20, 37, 80] {
        let rows = build_rows(room, max, &theme, None, &images);
        for row in &rows {
            assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
        }
        // Two consecutive messages by bob share one header.
        let headers = rows
            .iter()
            .filter(|r| r.line.spans.first().is_some_and(|s| s.content == "● "))
            .count();
        assert_eq!(headers, room.messages.len() - 1);
    }
}

/// Two accounts on two servers with the same name (no display names: the first
/// part of their ids, as the user's own two had) are two people: a header each,
/// each in the colour of their id, a shield said again for the other.
#[test]
fn senders_who_share_a_name_are_told_apart() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let here = "@samuelsson:home1.test";
    let there = "@samuelsson:home2.test";
    // Coloured by their ids, which have two colours in this theme.
    assert_ne!(theme.user_color(here), theme.user_color(there));
    let (one, two) = (Some(theme.user_color(here)), Some(theme.user_color(there)));
    let mut room = demo_rooms().remove(0);
    for name in ["samuelsson", "Sammy"] {
        room.messages = vec![
            by(here, name, "from one"),
            by(here, name, "from one again"),
            by(there, name, "from the other"),
        ];
        let rows = build_rows(&room, 60, &theme, None, &images);
        assert_eq!(
            headers(&rows),
            [(name.to_owned(), one), (name.to_owned(), two)],
            "{name}"
        );
        // A sender mismatch puts ⚠ in warning colour on each sender's header,
        // never the long text after message bodies.
        for message in &mut room.messages {
            message.shield = Some(Shield::SenderMismatch);
        }
        let mismatch_rows = build_rows(&room, 60, &theme, None, &images);
        let text: Vec<String> = mismatch_rows
            .iter()
            .map(|row| row.line.to_string())
            .collect();
        let label = Shield::SenderMismatch.label();
        assert!(
            text.iter().all(|row| !row.contains(label)),
            "long label must not appear in timeline rows: {text:#?}"
        );
        let warn_style = theme.style(Role::Error);
        let warned: Vec<usize> = mismatch_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.line.spans.first().is_some_and(|s| s.content == "● ")
                    && row
                        .line
                        .spans
                        .iter()
                        .any(|s| s.content == MISMATCH_MARK && s.style == warn_style)
            })
            .map(|(idx, _)| idx)
            .collect();
        assert_eq!(warned.len(), 2, "{text:#?}");
        let other = text.iter().position(|row| row.contains("from the other"));
        assert!(
            other.is_some_and(|other| warned[0] < warned[1] && warned[1] < other),
            "{text:#?}"
        );

        // The SDK says the name is ambiguous: each is named with their id, in a
        // header and in an action line.
        for message in &mut room.messages {
            message.sender_ambiguous = true;
        }
        room.messages[2].kind = MsgKind::Emote;
        let rows = build_rows(&room, 60, &theme, None, &images);
        assert_eq!(
            headers(&rows),
            [(format!("{name} (@samuelsson:home1.test)"), one)],
            "{name}"
        );
        let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        let action = format!("{MISMATCH_MARK} * {name} (@samuelsson:home2.test) from the other");
        assert!(text.iter().any(|row| row.contains(&action)), "{text:#?}");
        // Narrower, the time goes first, then the name gives way before the id
        // does (while keeping room for " ⚠"); nothing is wider than the pane.
        for max in [10, 20, 30, 32, 40] {
            for row in build_rows(&room, max, &theme, None, &images) {
                assert!(row.line.width() <= max, "{max}: {:?}", row.line);
            }
        }
        // At 30 cols with " ⚠" reserved (26 left for name), fit_name keeps the bare id;
        // at 32 cols (28 left), it keeps a shortened display name plus " (@id)".
        let tight = build_rows(&room, 30, &theme, None, &images);
        let (tight_header, _) = &headers(&tight)[0];
        assert_eq!(tight_header, "@samuelsson:home1.test");
        let narrow = build_rows(&room, 32, &theme, None, &images);
        let (header, _) = &headers(&narrow)[0];
        assert!(header.ends_with(" (@samuelsson:home1.test)"), "{header:?}");
    }

    // Someone whose name nobody else has is named as before, and two messages of
    // theirs have one header.
    room.messages = vec![
        by("@alice:example.org", "alice", "hi"),
        by("@alice:example.org", "alice", "again"),
    ];
    let rows = build_rows(&room, 60, &theme, None, &images);
    let alice = Some(theme.user_color("@alice:example.org"));
    assert_eq!(headers(&rows), [("alice".to_owned(), alice)]);
}

#[test]
fn sender_mismatch_splits_mixed_runs_stays_on_narrow_headers_and_marks_emotes() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let warn_style = theme.style(Role::Error);
    let images = ImageStore::new(Graphics::halfblocks());
    let alice = "@alice:example.org";

    let mut clean1 = by(alice, "Alice", "clean one");
    clean1.time = "12:00".into();
    let mut bad1 = by(alice, "Alice", "spoofed one");
    bad1.time = "12:01".into();
    bad1.shield = Some(Shield::SenderMismatch);
    let mut bad2 = by(alice, "Alice", "spoofed two");
    bad2.time = "12:02".into();
    bad2.shield = Some(Shield::SenderMismatch);
    let mut clean2 = by(alice, "Alice", "clean two");
    clean2.time = "12:03".into();

    // SenderMismatch never emits a trailing marker badge.
    assert_eq!(marker(&bad1, false), []);
    bad1.edited = true;
    assert_eq!(marker(&bad1, false), [("(edited)".to_owned(), Role::Muted)]);
    bad1.edited = false;

    let mut room = demo_rooms().remove(0);
    room.messages = vec![clean1, bad1, bad2, clean2];
    let rows = build_rows(&room, 60, &theme, None, &images);
    let hdrs: Vec<(String, bool)> = rows
        .iter()
        .filter(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
        .map(|row| {
            let has_warn = row
                .line
                .spans
                .iter()
                .any(|s| s.content == MISMATCH_MARK && s.style == warn_style);
            (row.line.spans[1].content.to_string(), has_warn)
        })
        .collect();
    // clean1 -> header without ⚠; [bad1, bad2] -> shared header with ⚠; clean2 -> clean header.
    assert_eq!(
        hdrs,
        vec![
            ("Alice".to_owned(), false),
            ("Alice".to_owned(), true),
            ("Alice".to_owned(), false),
        ]
    );
    for row in &rows {
        let line = row.line.to_string();
        if line.contains("spoofed") {
            assert!(!line.contains(MISMATCH_MARK), "body row had ⚠: {line:?}");
            assert!(
                !line.contains(Shield::SenderMismatch.label()),
                "body row had long label: {line:?}"
            );
        }
    }

    // Narrow header truncates the name and drops the timestamp so ⚠ stays visible.
    let mut long_sender = by(alice, "VeryLongDisplayNameHere", "hi");
    long_sender.time = "12:34".into();
    long_sender.shield = Some(Shield::SenderMismatch);
    room.messages = vec![long_sender];
    let narrow_rows = build_rows(&room, 14, &theme, None, &images);
    let header = narrow_rows
        .iter()
        .find(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
        .expect("header row");
    assert!(header.line.width() <= 14, "{:?}", header.line);
    assert!(
        header
            .line
            .spans
            .iter()
            .any(|s| s.content == MISMATCH_MARK && s.style == warn_style),
        "narrow header dropped ⚠: {:?}",
        header.line
    );
    assert!(!header.line.to_string().contains("12:34"));

    // Emote has no sender header row, so ⚠ precedes "* Alice" in warning colour.
    let mut emote = by(alice, "Alice", "waves");
    emote.kind = MsgKind::Emote;
    emote.shield = Some(Shield::SenderMismatch);
    room.messages = vec![emote];
    let emote_rows = build_rows(&room, 50, &theme, None, &images);
    let emote_row = emote_rows
        .iter()
        .find(|row| row.line.to_string().contains("waves"))
        .expect("emote row");
    assert!(
        emote_row.line.to_string().contains("⚠ * Alice waves"),
        "{:?}",
        emote_row.line
    );
    assert!(
        emote_row
            .line
            .spans
            .iter()
            .any(|s| s.content == MISMATCH_MARK && s.style == warn_style),
        "emote ⚠ missing error style: {:?}",
        emote_row.line
    );
}

/// Several messages of one person in a row: the first under its header, each
/// further one with a dot in place of the indent of its first line, in the muted
/// colour of the header's time; the rows a long line is wrapped onto keep the
/// indent. At any width, nothing gets wider than the pane.
#[test]
fn further_messages_of_a_run_start_with_a_dot_on_their_first_line_only() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let mut room = demo_rooms().remove(0);
    let alice = "@alice:example.org";
    room.messages = vec![
        by(alice, "alice", "one"),
        by(alice, "alice", "two"),
        by(
            alice,
            "alice",
            "three, which is long enough to be wrapped onto more rows than one",
        ),
    ];
    let rows = build_rows(&room, 30, &theme, None, &images);
    let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
    assert_eq!(
        text,
        [
            "─────────── Today ────────────",
            "● alice  12:00",
            "  one",
            "· two",
            "· three, which is long enough",
            "  to be wrapped onto more rows",
            "  than one",
        ]
    );
    let dot = rows[3].line.spans[0].style;
    assert_eq!(
        dot,
        Style {
            fg: theme.style(Role::Timestamp).fg,
            ..Style::new()
        },
        "the colour of the header's time, and no background over a selection's"
    );
    assert!(dot.fg.is_some());
    for max in [3, 4, 10, 20, 37, 80] {
        let rows = build_rows(&room, max, &theme, None, &images);
        for row in &rows {
            assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
        }
        for (i, dots) in [(0, 0), (1, 1), (2, 1)] {
            let of = rows_of(&rows, i);
            assert_eq!(of.iter().filter(|row| dotted(row)).count(), dots, "{max}");
            if dots == 1 {
                assert!(dotted(of[0]), "width {max}: on the first line");
            }
        }
    }
}

/// Whatever a further message's first line shows (the quote it replies to, a
/// picture's top row, a poll's question, a file, a deleted or undecryptable
/// message, an edited one, one with a thread), the dot is in front of it; a reaction
/// row between two messages of a run changes nothing. An action line (`/me`) names
/// its sender itself and stands alone: no dot, and a header again after it. So do
/// the "new" line, a day divider and a line of the room's (a join, say).
#[test]
fn the_dot_marks_every_kind_of_further_message_and_nothing_else() {
    use crate::model::{PollAnswer, PollInfo, Reaction};
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut images = ImageStore::new(Graphics::halfblocks());
    let picture = crate::images::testing::remote_image("mxc://example.org/cat", None);
    images.begin_frame();
    images.request(&picture);
    images.on_loaded(
        &picture.key,
        false,
        Ok(crate::images::testing::decoded(64, 32)),
    );
    let alice = "@alice:example.org";
    let said = |body: &str| by(alice, "alice", body);
    let mut room = demo_rooms().remove(0);
    room.messages = vec![
        // 0: the first of the run, with reactions under it.
        Message {
            reactions: vec![Reaction {
                key: "👍".into(),
                count: 2,
                own: false,
                failed: false,
            }],
            ..said("first")
        },
        // 1: after the reaction row, still the same run.
        said("after the reactions"),
        // 2: a reply: the dot goes in front of the quote.
        Message {
            reply_to: Some(("carol".into(), "what carol said".into())),
            ..said("a reply")
        },
        // 3: a picture: the dot is left of its top row.
        Message {
            image: Some(picture.clone()),
            ..said("cat.png")
        },
        // 4, 5: deleted, and not decrypted.
        Message {
            kind: MsgKind::Redacted,
            ..said("Message deleted")
        },
        Message {
            kind: MsgKind::Undecryptable,
            ..said("Unable to decrypt")
        },
        // 6: edited, with a thread under it.
        Message {
            edited: true,
            thread: Some(ThreadSummary {
                replies: 2,
                ..ThreadSummary::default()
            }),
            ..said("edited, with a thread")
        },
        // 7: a poll: the dot is in front of its question.
        Message {
            poll: Some(PollInfo {
                question: "Lunch?".into(),
                disclosed: true,
                max_selections: 1,
                answers: vec![PollAnswer {
                    id: "a".into(),
                    text: "Yes".into(),
                    votes: 0,
                    own: false,
                }],
                total_voters: 0,
                ended: false,
                editable: false,
            }),
            ..said("📊 Lunch?")
        },
        // 8: an action line: no dot; 9: a header again after it.
        Message {
            kind: MsgKind::Emote,
            ..said("waves")
        },
        said("after the action"),
        // 10: a dot again.
        said("on and on"),
        // 11: the "new" line; 12: a header again, 13: a dot.
        Message {
            kind: MsgKind::ReadMarker,
            ..Message::default()
        },
        said("after the new line"),
        said("and on"),
        // 14: a line of the room's; 15: a header again.
        Message {
            kind: MsgKind::System,
            ..by("", "", "bob joined")
        },
        said("after bob joined"),
        // 16: another day; 17: a dot.
        Message {
            day: "Tomorrow".into(),
            ..said("the next day")
        },
        Message {
            day: "Tomorrow".into(),
            ..said("again")
        },
        // 18: someone else; 19: a dot.
        by("@bob:example.org", "bob", "bob speaks"),
        by("@bob:example.org", "bob", "bob again"),
    ];
    let further = [1, 2, 3, 4, 5, 6, 7, 10, 13, 17, 19];
    for max in [12, 30, 80] {
        let rows = build_rows(&room, max, &theme, None, &images);
        let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        for i in 0..room.messages.len() {
            let of = rows_of(&rows, i);
            let dots = of.iter().filter(|row| dotted(row)).count();
            if further.contains(&i) {
                assert_eq!(dots, 1, "width {max}, message {i}: {text:#?}");
                assert!(dotted(of[0]), "width {max}, message {i}: {text:#?}");
            } else {
                assert_eq!(dots, 0, "width {max}, message {i}: {text:#?}");
            }
        }
        // What the dot goes in front of (the action line has an empty row before it).
        let first = |i: usize| {
            let row = rows.iter().find(|row| row.msg == Some(i));
            row.map(|row| row.line.to_string()).unwrap_or_default()
        };
        assert!(first(2).starts_with("· ┃ carol: "), "{text:#?}");
        assert!(first(7).starts_with("· 📊 "), "{text:#?}");
        assert!(first(8).starts_with("  * alice"), "{text:#?}");
        let top = rows_of(&rows, 3)[0];
        assert_eq!(top.image.map(|slot| slot.row), Some(0), "{text:#?}");
        assert_eq!(top.line.to_string(), "· ");
        // The thread's line and the reaction row keep the indent.
        let thread = rows_of(&rows, 6)
            .into_iter()
            .find(|row| row.hits.iter().any(|hit| hit.2 == HitId::Thread(6)));
        assert!(thread.is_some_and(|row| !dotted(row)), "{text:#?}");
    }
}
