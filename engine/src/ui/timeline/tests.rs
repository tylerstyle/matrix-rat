use super::*;
use crate::images::Graphics;
use crate::model::demo_rooms;
use crate::theme::DEFAULT_THEME;

#[test]
fn shields_are_marked_after_the_text() {
    let mut message = Message {
        body: "hello".into(),
        ..Message::default()
    };
    assert_eq!(marker(&message, false), []);
    message.shield = Some(Shield::UnverifiedDevice);
    message.edited = true;
    assert_eq!(
        marker(&message, false),
        [(
            "⚠ from an unverified device (edited)".to_owned(),
            Role::Error
        )]
    );
    // Said once for a run of messages from the same sender, not on every line.
    assert_eq!(
        marker(&message, true),
        [("(edited)".to_owned(), Role::Muted)]
    );
    // Not a warning, only a remark; and it shows up in the laid-out rows.
    message.shield = Some(Shield::NotEncrypted);
    message.edited = false;
    assert_eq!(
        marker(&message, false),
        [("not encrypted".to_owned(), Role::Muted)]
    );
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![message];
    let images = ImageStore::new(Graphics::halfblocks());
    let text: String = build_rows(&room, 60, &theme, None, &images)
        .iter()
        .map(|row| row.line.to_string())
        .collect();
    assert!(
        text.contains("hello") && text.contains("not encrypted"),
        "{text}"
    );
}

#[test]
fn custom_emoji_reactions_show_their_shortcode_never_their_address() {
    use crate::matrix::{CustomEmoji, EmotePack};
    use crate::model::Reaction;
    let emotes = EmoteCatalog {
        packs: vec![EmotePack {
            id: "user".into(),
            name: "Mine".into(),
            emojis: vec![CustomEmoji {
                shortcode: "blobcat".into(),
                url: "mxc://example.org/blobcat".into(),
                body: None,
                pack_name: "Mine".into(),
            }],
            stickers: Vec::new(),
            ..EmotePack::default()
        }],
    };
    assert_eq!(reaction_label("👍", &emotes), "👍");
    assert_eq!(
        reaction_label("mxc://example.org/blobcat", &emotes),
        ":blobcat:"
    );
    assert_eq!(
        reaction_label(" MXC://example.org/other", &emotes),
        rich::EMOTICON_PLACEHOLDER
    );

    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![Message {
        body: "hello".into(),
        reactions: [
            "mxc://example.org/blobcat",
            "mxc://example.org/unknown",
            "🐀",
        ]
        .into_iter()
        .map(|key| Reaction {
            key: key.into(),
            count: 2,
            own: false,
            failed: false,
        })
        .collect(),
        ..Message::default()
    }];
    let images = ImageStore::new(Graphics::halfblocks());
    let view = EmoteView {
        catalog: &emotes,
        ignored: &BTreeSet::new(),
    };
    let text: String = build_layout(&room, 60, &theme, None, &images, None, &view)
        .rows
        .iter()
        .map(|row| row.line.to_string())
        .collect();
    assert!(text.contains(" :blobcat: 2 "), "{text}");
    assert!(text.contains(" :?: 2 "), "{text}");
    assert!(text.contains(" 🐀 2 "), "{text}");
    assert!(!text.contains("mxc"), "{text}");
}

const BLOB: &str = "mxc://example.org/blob";
const PARTY: &str = "mxc://example.org/party";

/// A message from `sender` with a custom emoji in its text (inside `<span>` and
/// `</span>`, if given), and a reaction made with another.
fn emoji_message(sender: &str, around: (&str, &str)) -> Message {
    use crate::model::Reaction;
    Message {
        body: "hi :blob: there".into(),
        html: Some(format!(
            "hi {}<img data-mx-emoticon src=\"{BLOB}\" alt=\":blob:\">{} there",
            around.0, around.1
        )),
        sender_id: Some(sender.into()),
        reactions: vec![Reaction {
            key: PARTY.into(),
            count: 2,
            own: false,
            failed: false,
        }],
        ..Message::default()
    }
}

fn emoji_layout(
    message: Message,
    images: &ImageStore,
    ignored: &BTreeSet<String>,
    revealed: Option<usize>,
) -> (Layout, String) {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![message];
    let view = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored,
    };
    let layout = build_layout(&room, 60, &theme, revealed, images, None, &view);
    let text = layout
        .rows
        .iter()
        .map(|row| row.line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    (layout, text)
}

/// Where pictures are painted: row, column and address.
fn spots(layout: &Layout) -> Vec<(usize, u16, &str)> {
    layout
        .rows
        .iter()
        .enumerate()
        .flat_map(|(n, row)| row.emotes.iter().map(move |s| (n, s.col, s.url.as_str())))
        .collect()
}

#[test]
fn custom_emoji_take_two_cells_once_their_picture_is_there() {
    use crate::images::testing::{decoded, kitty};
    let nobody = BTreeSet::new();
    let message = || emoji_message("@alice:example.org", ("", ""));
    let mut images = ImageStore::new(kitty());

    // Not there yet: their names, as before, and both are wanted.
    let (layout, text) = emoji_layout(message(), &images, &nobody, None);
    assert!(text.contains("  hi :blob: there"), "{text}");
    assert!(text.contains("   :?: 2 "), "{text}");
    assert_eq!(
        layout.emote_wants,
        [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
    );
    assert!(spots(&layout).is_empty());

    // There: two cells each, in the text and on the reaction, painted over.
    images.begin_frame();
    images.request_emotes([BLOB, PARTY]);
    images.on_emote(BLOB, Ok(decoded(64, 64)));
    images.on_emote(PARTY, Ok(decoded(64, 64)));
    let (layout, text) = emoji_layout(message(), &images, &nobody, None);
    let lines: Vec<&str> = text.lines().collect();
    let row = lines.iter().position(|l| l.contains("hi")).unwrap();
    let chips = lines.iter().position(|l| l.contains(" 2 ")).unwrap();
    assert_eq!(lines[row].trim_end(), "  hi    there");
    assert_eq!(lines[chips].trim_end(), "      2");
    assert_eq!(spots(&layout), [(row, 5, BLOB), (chips, 3, PARTY)]);
    assert!(!text.contains("blob") && !text.contains(":?:"), "{text}");

    // One that failed keeps its name.
    let mut failed = ImageStore::new(kitty());
    failed.begin_frame();
    failed.request_emotes([BLOB]);
    failed.on_emote(BLOB, Err("could not be loaded".into()));
    let (layout, text) = emoji_layout(message(), &failed, &nobody, None);
    assert!(text.contains("hi :blob: there"), "{text}");
    assert!(spots(&layout).is_empty());

    // Without kitty's protocol, or with pictures off: names, and nothing wanted.
    for graphics in [Graphics::halfblocks(), Graphics::off()] {
        let images = ImageStore::new(graphics);
        let (layout, text) = emoji_layout(message(), &images, &nobody, None);
        assert!(text.contains("hi :blob: there"), "{text}");
        assert!(layout.emote_wants.is_empty());
        assert!(spots(&layout).is_empty());
    }
}

#[test]
fn a_reaction_chip_too_wide_for_the_pane_shows_its_name_cut_short() {
    use crate::images::testing::{decoded, kitty};
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut images = ImageStore::new(kitty());
    images.begin_frame();
    images.request_emotes([PARTY]);
    images.on_emote(PARTY, Ok(decoded(64, 64)));
    let mut room = demo_rooms().remove(0);
    let mut message = emoji_message("@alice:example.org", ("", ""));
    message.reactions[0].count = 1_234_567_890;
    room.messages = vec![message];
    let nobody = BTreeSet::new();
    let view = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored: &nobody,
    };
    let chip = |layout: &Layout| -> (String, usize) {
        let row = layout
            .rows
            .iter()
            .find(|row| row.hits.iter().any(|hit| hit.2 == HitId::Reaction(0, 0)))
            .expect("a chip");
        (row.line.to_string(), row.emotes.len())
    };
    // Twelve columns for the chip; with the picture it would take fifteen.
    let (text, pictures) = chip(&build_layout(&room, 14, &theme, None, &images, None, &view));
    assert!(text.trim_start().starts_with(":?: 123"), "{text:?}");
    assert_eq!(pictures, 0);
    // With room enough, the picture.
    let (text, pictures) = chip(&build_layout(&room, 17, &theme, None, &images, None, &view));
    assert_eq!(text.trim(), "1234567890", "{text:?}");
    assert_eq!(pictures, 1);
}

#[test]
fn hidden_messages_and_ignored_people_fetch_no_emoji_pictures() {
    use crate::images::testing::kitty;
    let images = ImageStore::new(kitty());
    let nobody = BTreeSet::new();
    let alice = "@alice:example.org";

    // Under a spoiler: only once the message is uncovered. The reaction is not
    // covered by it.
    let spoiler = || emoji_message(alice, ("<span data-mx-spoiler>", "</span>"));
    let (layout, text) = emoji_layout(spoiler(), &images, &nobody, None);
    assert_eq!(layout.emote_wants, [(0, PARTY.to_owned())]);
    assert!(!text.contains("blob"), "{text}");
    let (layout, _) = emoji_layout(spoiler(), &images, &nobody, Some(0));
    assert_eq!(
        layout.emote_wants,
        [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
    );

    // Under a spoiler inside a table cell: hidden until uncovered too.
    let table_spoiler = || {
        emoji_message(
            alice,
            (
                "<table><tr><th>Note</th></tr><tr><td><span data-mx-spoiler>",
                "</span></td></tr></table>",
            ),
        )
    };
    let (layout, text) = emoji_layout(table_spoiler(), &images, &nobody, None);
    assert_eq!(layout.emote_wants, [(0, PARTY.to_owned())]);
    assert!(!text.contains("blob"), "{text}");
    let (layout, _) = emoji_layout(table_spoiler(), &images, &nobody, Some(0));
    assert_eq!(
        layout.emote_wants,
        [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
    );

    // Deleted, or not decrypted (its reactions are still there): nothing.
    for kind in [MsgKind::Redacted, MsgKind::Undecryptable] {
        let hidden = Message {
            kind,
            ..emoji_message(alice, ("", ""))
        };
        assert!(
            emoji_layout(hidden, &images, &nobody, None)
                .0
                .emote_wants
                .is_empty(),
            "{kind:?}"
        );
    }

    // From someone ignored: nothing either.
    let ignored = BTreeSet::from([alice.to_owned()]);
    let (layout, _) = emoji_layout(emoji_message(alice, ("", "")), &images, &ignored, None);
    assert!(layout.emote_wants.is_empty());
}

/// A deleted message `by`, with `reason`.
fn deleted(reason: &str, by: crate::model::DeletedBy) -> Message {
    Message {
        kind: MsgKind::Redacted,
        deleted: Some(crate::model::Deletion {
            reason: Some(reason.into()),
            by,
        }),
        ..by_bob("Message deleted")
    }
}

fn by_bob(body: &str) -> Message {
    by("@bob:example.org", "bob", body)
}

/// The reason and the name are someone else's text: a link, bold and code in them
/// are shown as written, in one plain span: nothing to click, nothing bold, no
/// link preview wanted.
#[test]
fn a_deletion_reason_is_drawn_as_it_is_written() {
    use crate::model::DeletedBy;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let reason = "see [x](https://example.org), **b** and `c` <b>html</b>";
    let mut room = demo_rooms().remove(0);
    room.messages = vec![
        deleted(reason, DeletedBy::Sender),
        deleted(
            reason,
            DeletedBy::Other {
                user_id: "@carol:example.org".into(),
                name: "**carol** [me](https://example.org)".into(),
            },
        ),
    ];
    let view = PreviewView {
        store: &PreviewStore::default(),
        mode: LinkPreviews::All,
        encrypted: false,
        ignored: &BTreeSet::new(),
    };
    let emotes = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored: &BTreeSet::new(),
    };
    let layout = build_layout(&room, 140, &theme, None, &images, Some(&view), &emotes);
    assert!(layout.wants.is_empty(), "no link preview");
    let text: Vec<String> = layout.rows.iter().map(|row| row.line.to_string()).collect();
    assert!(
        text.contains(&format!("  Message deleted: {reason}")),
        "{text:#?}"
    );
    // The second in a run of bob's, after the dot.
    assert!(
        text.contains(&format!(
            "· Deleted by **carol** [me](https://example.org): {reason}"
        )),
        "{text:#?}"
    );
    let lines: Vec<&Row> = layout
        .rows
        .iter()
        .filter(|row| row.line.to_string().contains("eleted"))
        .collect();
    assert_eq!(lines.len(), 2);
    for row in lines {
        assert!(
            row.hits
                .iter()
                .all(|(_, _, hit)| !matches!(hit, HitId::Link(..))),
            "{row:?}"
        );
        // One span after the indent, in the muted look of a deleted message.
        assert_eq!(row.line.spans.len(), 2, "{row:?}");
        let style = row.line.spans[1].style;
        assert_eq!(style, theme.style(Role::ReplyQuote));
        assert!(!style.add_modifier.contains(Modifier::BOLD));
    }
}

/// A reason as long as one can be is cut to the width, and leaves room for the
/// marker after it on the same row; where too little of the line would be left
/// beside it, the marker gets a row of its own. Without a marker the line takes the
/// whole width.
/// However narrow the pane, a deleted message stays within its width: a line with
/// a long reason, and an empty one (demo data) whose marker is wider than the body,
/// which then goes on a row of its own, cut.
#[test]
fn a_deleted_message_fits_any_width() {
    use crate::model::DeletedBy;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let marked = |message: Message| Message {
        saved: true,
        pinned: true,
        ..message
    };
    let empty = marked(Message {
        kind: MsgKind::Redacted,
        ..by_bob("")
    });
    let long = marked(deleted(
        &"y".repeat(crate::model::Deletion::REASON_MAX),
        DeletedBy::Us,
    ));
    let mut room = demo_rooms().remove(0);
    // The rows after the header.
    let message_rows = |room: &Room, max: usize| -> Vec<String> {
        let rows = build_rows(room, max, &theme, None, &images);
        let header = rows
            .iter()
            .position(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
            .unwrap();
        for row in &rows[header + 1..] {
            assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
        }
        rows[header + 1..]
            .iter()
            .map(|row| row.line.to_string())
            .collect()
    };
    for message in [empty, long] {
        room.messages = vec![message];
        for max in 6..=40 {
            message_rows(&room, max);
        }
    }
    // The empty line, then "(pinned) (saved)" (16 columns) cut to a body of 10.
    room.messages[0] = marked(Message {
        kind: MsgKind::Redacted,
        ..by_bob("")
    });
    assert_eq!(message_rows(&room, 12), ["  ", "  (pinned) …"]);
    // Wide enough: beside it.
    assert_eq!(message_rows(&room, 30), ["   (pinned) (saved)"]);
}

/// The ✕ of a reaction of ours that could not be sent is red on the chip's own
/// background, not a hole in the chip.
#[test]
fn a_failed_reaction_chip_keeps_its_background() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let mut room = demo_rooms().remove(0);
    room.messages = vec![Message {
        body: "Ship it".into(),
        own: true,
        reactions: vec![crate::model::Reaction {
            key: "👍".into(),
            count: 1,
            own: true,
            failed: true,
        }],
        ..Message::default()
    }];
    let rows = build_rows(&room, 40, &theme, None, &images);
    let chip = rows
        .iter()
        .flat_map(|row| &row.line.spans)
        .find(|span| span.content == "✕")
        .expect("the chip's ✕");
    let own = theme.style(Role::ReactionOwn);
    assert_eq!(chip.style, own.patch(theme.style(Role::Error)));
    assert_eq!(chip.style.bg, own.bg);
    assert_eq!(chip.style.fg, theme.style(Role::Error).fg);
}

#[test]
fn a_long_reason_keeps_the_marker_in_view() {
    use crate::model::DeletedBy;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let reason = "y".repeat(crate::model::Deletion::REASON_MAX);
    let mut message = deleted(&reason, DeletedBy::Us);
    message.saved = true;
    message.pinned = true;
    // Our deletion of it could not be sent, besides.
    message.delete_error = Some(String::new());
    let mut room = demo_rooms().remove(0);
    room.messages = vec![message.clone()];
    // The rows after the day and the header.
    let message_rows = |room: &Room, max: usize| -> Vec<Row> {
        let rows = build_rows(room, max, &theme, None, &images);
        for row in &rows {
            assert!(row.line.width() <= max, "width {max}: {row:?}");
        }
        let header = rows
            .iter()
            .position(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
            .unwrap();
        rows[header + 1..].to_vec()
    };
    let text =
        |rows: &[Row]| -> Vec<String> { rows.iter().map(|row| row.line.to_string()).collect() };
    for max in [60, 120, 500] {
        let rows = message_rows(&room, max);
        // One row: the line, cut, with its marker.
        assert_eq!(rows.len(), 1, "width {max}: {:?}", text(&rows));
        let line = rows[0].line.to_string();
        assert!(line.starts_with("  Deleted by you: yyy"), "{line}");
        assert!(
            line.ends_with("y… (pinned) (saved) ✕ deletion not sent"),
            "{line}"
        );
        assert_eq!(rows[0].line.width(), max);
        assert_eq!(rows[0].msg, Some(0));
        // "✕ deletion not sent" in its own colour.
        let error = rows[0].line.spans.last().unwrap();
        assert_eq!(error.content, "✕ deletion not sent");
        assert_eq!(error.style, theme.style(Role::Error));
    }
    // Too narrow for both: the line, cut, then the marker on a row of its own.
    let rows = message_rows(&room, 44);
    assert_eq!(
        text(&rows),
        [
            "  Deleted by you: yyyyyyyyyyyyyyyyyyyyyyyyy…",
            "  (pinned) (saved) ✕ deletion not sent"
        ]
    );
    // No marker: the whole width for the line.
    room.messages[0].saved = false;
    room.messages[0].pinned = false;
    room.messages[0].delete_error = None;
    let rows = message_rows(&room, 40);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].line.width(), 40);
    assert!(rows[0].line.to_string().ends_with("y…"));
    // A short line and its marker side by side, uncut.
    let mut short = deleted("oops", DeletedBy::Sender);
    short.saved = true;
    room.messages = vec![short];
    let rows = message_rows(&room, 40);
    assert_eq!(text(&rows), ["  Message deleted: oops (saved)"]);
}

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

/// A message by `sender`, a name, from the account `id`.
fn by(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: body.into(),
        sender: sender.into(),
        sender_id: Some(id.into()),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    }
}

/// The name each sender's header shows, and its colour.
fn headers(rows: &[Row]) -> Vec<(String, Option<ratatui::style::Color>)> {
    rows.iter()
        .filter(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
        .map(|row| {
            let name = &row.line.spans[1];
            (name.content.to_string(), name.style.fg)
        })
        .collect()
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
fn mismatch_mark_is_single_cell_without_vs16() {
    assert_eq!(MISMATCH_MARK, "\u{26a0}");
    assert!(!MISMATCH_MARK.contains('\u{fe0f}'));
    assert_eq!(width(MISMATCH_MARK), 1);
}

#[test]
fn timeline_title_keeps_via_label_at_narrow_widths() {
    let signal = vec!["Signal".to_owned()];
    let both = vec!["Signal".to_owned(), "IRC".to_owned()];

    assert_eq!(timeline_title("@", "Alice", &[], false, 40), "@Alice");
    assert_eq!(timeline_title("#", "rust", &[], true, 40), "Thread · #rust");
    assert_eq!(
        timeline_title("@", "Alice", &signal, false, 40),
        "@Alice · via Signal"
    );
    assert_eq!(
        timeline_title("#", "ops", &both, false, 40),
        "#ops · via Signal, IRC"
    );
    assert_eq!(
        timeline_title("@", "Alice", &signal, true, 40),
        "Thread · @Alice · via Signal"
    );

    // Phone width: room name shortens first so " · via Signal" stays intact.
    let narrow = timeline_title("@", "A Very Long Contact Name", &signal, false, 24);
    assert!(narrow.ends_with(" · via Signal"), "{narrow:?}");
    assert!(narrow.starts_with('@'), "{narrow:?}");
    assert!(width(&narrow) <= 24, "{narrow:?}");

    // Narrow thread title still preserves " · via Signal".
    let narrow_thread = timeline_title("#", "engineering-updates", &signal, true, 30);
    assert!(narrow_thread.starts_with("Thread · #"), "{narrow_thread:?}");
    assert!(
        narrow_thread.ends_with(" · via Signal"),
        "{narrow_thread:?}"
    );
    assert!(width(&narrow_thread) <= 30, "{narrow_thread:?}");

    // Extremely small budget never exceeds max_width.
    for max in [0, 4, 8, 12] {
        let tiny = timeline_title("@", "Alice", &signal, false, max);
        assert!(width(&tiny) <= max, "{max}: {tiny:?}");
    }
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

#[test]
fn thread_line_fits_any_width_and_is_one_click_target() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let mut room = demo_rooms().remove(0);
    room.messages[1].thread = Some(ThreadSummary {
        replies: 12,
        latest: Some(("carol".into(), "a long answer\nover two lines".into())),
        latest_sender: None,
        unread: true,
        demo_replies: Vec::new(),
    });
    for max in [3, 4, 9, 14, 20, 31, 80] {
        let rows = build_rows(&room, max, &theme, None, &images);
        let lines: Vec<&Row> = rows
            .iter()
            .filter(|row| row.hits.iter().any(|hit| hit.2 == HitId::Thread(1)))
            .collect();
        assert_eq!(lines.len(), 1, "width {max}");
        let row = lines[0];
        assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
        assert_eq!(row.msg, Some(1));
        let (start, end, _) = row.hits[0];
        assert_eq!((start as usize, end as usize), (2, row.line.width()));
    }
    let rows = build_rows(&room, 80, &theme, None, &images);
    let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
    assert!(
        text.contains(&"  💬 12 replies · new · carol: a long answer over two lines".to_owned()),
        "{text:?}"
    );
}

/// What a received sticker takes in the timeline: the rows of a small picture and
/// no text; one line naming it when its picture cannot be read; and the line that
/// stands for it where pictures are off.
#[test]
fn a_sticker_is_a_small_picture_or_one_line_that_names_it() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    let mut sticker = room.messages[0].clone();
    sticker.id = "sticker".into();
    sticker.html = None;
    sticker.file = None;
    sticker.body = "[sticker] Waving crab".to_owned();
    let mut image = crate::images::testing::remote_image("mxc://example.org/crab", None);
    image.name = "Waving crab".to_owned();
    image.sticker = true;
    sticker.image = Some(image.clone());
    room.messages = vec![sticker];
    let rows_of = |images: &ImageStore| {
        let rows = build_rows(&room, 80, &theme, None, images);
        let pictures = rows.iter().filter(|row| row.image.is_some()).count();
        let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        (pictures, text)
    };
    let named = |text: &[String]| text.iter().any(|line| line.contains("Waving crab"));

    // Drawn, as coloured blocks or by the kitty protocol alike: the rows of a
    // sticker's box, a click on which opens it, and no line of text for it.
    for graphics in [Graphics::halfblocks(), crate::images::testing::kitty()] {
        let mut images = ImageStore::new(graphics);
        let (pictures, text) = rows_of(&images);
        assert_eq!(pictures, 7, "{text:?}");
        assert!(!named(&text), "{text:?}");
        // Once it is there, its own size is what counts.
        images.begin_frame();
        images.request(&image);
        images.on_loaded(
            &image.key,
            false,
            Ok(crate::images::testing::decoded(64, 64)),
        );
        let (pictures, text) = rows_of(&images);
        assert_eq!(pictures, 4, "{text:?}");
        assert!(!named(&text), "{text:?}");
    }

    // A picture that cannot be read: no rows are kept for it, one line says so.
    let mut images = ImageStore::new(Graphics::halfblocks());
    images.begin_frame();
    images.request(&image);
    images.on_loaded(
        &image.key,
        false,
        Err("not a picture this app can read".to_owned()),
    );
    let (pictures, text) = rows_of(&images);
    assert_eq!(pictures, 0);
    assert!(
        text.iter()
            .any(|line| line.contains("🖼  Waving crab — not a picture this app can read")),
        "{text:?}"
    );
    assert!(
        !text.iter().any(|line| line.contains("[sticker]")),
        "{text:?}"
    );

    // Pictures off: the line that stands for it.
    let (pictures, text) = rows_of(&ImageStore::new(Graphics::off()));
    assert_eq!(pictures, 0);
    assert!(
        text.iter()
            .any(|line| line.contains("[sticker] Waving crab")),
        "{text:?}"
    );
}

#[test]
fn playable_media_and_location_rows() {
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::mxc_uri;

    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let mut room = demo_rooms().remove(0);

    let mut voice = room.messages[0].clone();
    voice.body = "🎤 note.ogg · 0:12 · 2 kB\n▁▃▆█".to_owned();
    voice.file = Some(crate::model::Attachment {
        key: "mxc://example.org/v".into(),
        name: "note.ogg".into(),
        size: Some(2000),
        kind: crate::model::MediaKind::Voice,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/v").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });

    let mut video = room.messages[0].clone();
    video.id = "vid".into();
    video.body = "🎞  clip.mp4 · 1:05 · 4 MB".to_owned();
    video.file = Some(crate::model::Attachment {
        key: "mxc://example.org/vid".into(),
        name: "clip.mp4".into(),
        size: Some(4_000_000),
        kind: crate::model::MediaKind::Video,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/vid").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    let thumb_key = "mxc://example.org/vthumb";
    video.image = Some(crate::images::testing::remote_image(
        thumb_key,
        Some((320, 180)),
    ));

    let mut loc = room.messages[0].clone();
    loc.id = "loc".into();
    loc.body = "📍 Big Ben · geo:51.5074,-0.1278".to_owned();

    room.messages = vec![voice, video, loc];
    for max in [12, 24, 60] {
        let rows = build_rows(&room, max, &theme, None, &images);
        for row in &rows {
            assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
        }
    }
    let rows = build_rows(&room, 60, &theme, None, &images);
    let text: Vec<String> = rows.iter().map(|r| r.line.to_string()).collect();
    assert!(
        text.iter()
            .any(|l| l.contains("▶ 🎤 note.ogg · 0:12 · 2 kB")),
        "{text:?}"
    );
    assert!(text.iter().any(|l| l.contains("▁▃▆█")), "{text:?}");
    // Video with thumbnail keeps BOTH thumbnail rows and the summary row.
    assert!(rows.iter().any(|r| r.source == 1 && r.image.is_some()));
    assert!(
        text.iter()
            .any(|l| l.contains("▶ 🎞  clip.mp4 · 1:05 · 4 MB")),
        "{text:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::PlayMedia(0)))
    );
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::Link(2, 0)))
    );
}

#[test]
fn poll_rows_render_disclosed_undisclosed_and_ended_winners() {
    use crate::model::{PollAnswer, PollInfo};

    let open_undisclosed = Message {
        id: "$p1".into(),
        sender: "alice".into(),
        day: "Today".into(),
        time: "12:00".into(),
        body: "📊 Secret vote?".into(),
        poll: Some(PollInfo {
            question: "Secret vote?".into(),
            disclosed: false,
            max_selections: 2,
            answers: vec![
                PollAnswer {
                    id: "a1".into(),
                    text: "Option A".into(),
                    votes: 4,
                    own: true,
                },
                PollAnswer {
                    id: "a2".into(),
                    text: "Option B".into(),
                    votes: 2,
                    own: false,
                },
            ],
            total_voters: 5,
            ended: false,
            editable: false,
        }),
        ..Message::default()
    };
    let ended_disclosed = Message {
        id: "$p2".into(),
        sender: "bob".into(),
        day: "Today".into(),
        time: "12:05".into(),
        body: "📊 Best editor?".into(),
        poll: Some(PollInfo {
            question: "Best editor?".into(),
            disclosed: true,
            max_selections: 1,
            answers: vec![
                PollAnswer {
                    id: "b1".into(),
                    text: "Helix".into(),
                    votes: 3,
                    own: false,
                },
                PollAnswer {
                    id: "b2".into(),
                    text: "Neovim".into(),
                    votes: 1,
                    own: true,
                },
            ],
            total_voters: 4,
            ended: true,
            editable: false,
        }),
        ..Message::default()
    };
    let room = Room {
        messages: vec![open_undisclosed, ended_disclosed],
        ..Room::new("!r:example.org", "test", RoomKind::Room)
    };
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let images = ImageStore::new(crate::images::Graphics::off());
    let rows = build_rows(&room, 72, &theme, None, &images);

    let p1_text: Vec<String> = rows
        .iter()
        .filter(|r| r.source == 0)
        .map(|r| {
            r.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect();
    // Open undisclosed poll marks own vote (`[✓]`), states `undisclosed · up to 2`,
    // and NEVER leaks vote counts, percentages, bars, or voter counts.
    assert!(p1_text.iter().any(|l| l.contains("📊 Secret vote?")));
    assert!(p1_text.iter().any(|l| l.contains("[✓] Option A")));
    assert!(p1_text.iter().any(|l| l.contains("[ ] Option B")));
    assert!(
        p1_text
            .iter()
            .any(|l| l.contains("undisclosed · up to 2 · results hidden until ended"))
    );
    for line in &p1_text {
        assert!(!line.contains('%'), "leaked pct in {line}");
        assert!(!line.contains('█'), "leaked bar in {line}");
        assert!(!line.contains("voter"), "leaked voters in {line}");
    }
    // Open poll answers are clickable.
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::PollAnswer(0, 0)))
    );
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::PollAnswer(0, 1)))
    );

    let p2_text: Vec<String> = rows
        .iter()
        .filter(|r| r.source == 1)
        .map(|r| {
            r.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect();
    // Ended disclosed poll shows counts, bars, winner star (`★`), and is not clickable.
    assert!(
        p2_text
            .iter()
            .any(|l| l.contains("Helix") && l.contains("3 (75%) ★"))
    );
    assert!(
        p2_text
            .iter()
            .any(|l| l.contains("● Neovim") && l.contains("1 (25%)"))
    );
    assert!(
        p2_text
            .iter()
            .any(|l| l.contains("ended · disclosed · single choice · 4 voters"))
    );
    assert!(!rows.iter().any(|r| {
        r.hits
            .iter()
            .any(|h| matches!(h.2, HitId::PollAnswer(1, _)))
    }));
}

/// Whether `row` starts with the dot of a further message of a run.
fn dotted(row: &Row) -> bool {
    row.line
        .spans
        .first()
        .is_some_and(|span| span.content == DOT)
}

/// The rows of the message at `i`.
fn rows_of(rows: &[Row], i: usize) -> Vec<&Row> {
    rows.iter().filter(|row| row.source == i).collect()
}

/// The creation line of a room that continues an older one leads back to it, at the
/// top of the room, at any width; the creation line of any other room does not.
#[test]
fn a_room_that_continues_an_older_one_leads_back_at_its_top() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::off());
    let created = |continues: bool| Message {
        kind: MsgKind::System,
        continues,
        ..by("@alice:example.org", "alice", "alice created the room")
    };
    let room = Room {
        messages: vec![created(true), by("@alice:example.org", "alice", "hello")],
        lineage: crate::replaced::Lineage {
            predecessor: Some("!old:example.org".into()),
            ..crate::replaced::Lineage::default()
        },
        ..Room::new("!new:example.org", "test", RoomKind::Room)
    };
    for max in [12, 30, 80] {
        let rows = build_rows(&room, max, &theme, None, &images);
        let links: Vec<&Row> = rows
            .iter()
            .filter(|row| {
                row.hits
                    .iter()
                    .any(|hit| hit.2 == HitId::Do(Action::GoToOldRoom))
            })
            .collect();
        assert_eq!(links.len(), 1, "width {max}");
        let link = links[0];
        assert_eq!(link.source, 0);
        assert!(
            link.line.to_string().starts_with("  ↖ Go to"),
            "width {max}"
        );
        assert!(width(&link.line.to_string()) <= max, "width {max}");
        let (start, end, _) = link.hits[0];
        assert_eq!(start, 2);
        assert!(usize::from(end) <= max, "width {max}");
    }
    let room = Room {
        messages: vec![created(false)],
        ..Room::new("!r:example.org", "test", RoomKind::Room)
    };
    let rows = build_rows(&room, 80, &theme, None, &images);
    assert!(rows.iter().all(|row| row.hits.is_empty()));
    // A creation naming an old room that the room's lineage does not have (it named
    // the room itself, say): no way back to click.
    let room = Room {
        messages: vec![created(true)],
        ..Room::new("!r:example.org", "test", RoomKind::Room)
    };
    let rows = build_rows(&room, 80, &theme, None, &images);
    assert!(rows.iter().all(|row| row.hits.is_empty()));
}

/// The way back follows the room's lineage when it comes after the timeline was
/// laid out: the rows kept from before are not taken as they were.
#[test]
fn the_way_back_shows_once_the_room_is_known_to_continue_an_older_one() {
    let mut app = crate::app::App::demo();
    let open = app.open_index().expect("a room is open");
    app.rooms[open].messages.insert(
        0,
        Message {
            kind: MsgKind::System,
            continues: true,
            ..by("@alice:example.org", "alice", "alice created the room")
        },
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert!(app.row_cache.as_ref().is_some_and(|cache| {
        !cache.rows.iter().any(|row| {
            row.hits
                .iter()
                .any(|hit| hit.2 == HitId::Do(Action::GoToOldRoom))
        })
    }));
    app.rooms[open].lineage.predecessor = Some("!old:example.org".into());
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert!(app.row_cache.as_ref().is_some_and(|cache| {
        cache.rows.iter().any(|row| {
            row.hits
                .iter()
                .any(|hit| hit.2 == HitId::Do(Action::GoToOldRoom))
        })
    }));
}

/// The banner of a replaced room keeps its button at any width, the text where
/// there is room for it; with no room named, the text alone and nothing to click.
#[test]
fn the_banner_of_a_replaced_room_keeps_its_button_at_any_width() {
    use crate::ui::hit::HitMap;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let text = " This room continues in a new room";
    for (cols, text_shown) in [(80, true), (30, true), (20, false), (10, false)] {
        let mut terminal = Terminal::new(TestBackend::new(cols, 1)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| {
                let rect = Rect::new(0, 0, cols, 1);
                draw_replaced_banner(frame, &mut hits, &theme, rect, text, true);
            })
            .unwrap();
        let shown = format!("{}", terminal.backend());
        let button = hits
            .rect_of(HitId::Do(Action::GoToNewRoom))
            .unwrap_or_else(|| panic!("width {cols}: {shown}"));
        assert!(button.right() <= cols, "width {cols}");
        assert!(shown.contains(" Go to"), "width {cols}: {shown}");
        assert_eq!(
            shown.contains("This room"),
            text_shown,
            "width {cols}: {shown}"
        );
    }
    let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
    let mut hits = HitMap::default();
    terminal
        .draw(|frame| {
            let rect = Rect::new(0, 0, 40, 1);
            draw_replaced_banner(
                frame,
                &mut hits,
                &theme,
                rect,
                " This room was closed",
                false,
            );
        })
        .unwrap();
    assert!(format!("{}", terminal.backend()).contains("This room was closed"));
    assert!(hits.rect_of(HitId::Do(Action::GoToNewRoom)).is_none());
}

#[test]
fn the_dot_is_as_wide_as_the_indent() {
    // Nothing moves: what follows the dot starts where it starts after the indent.
    assert_eq!(width(DOT), INDENT.len());
    assert!(DOT.starts_with('·'));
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

/// A voice message that is a further one of a run: its first line is drawn over
/// while it loads or plays, and the dot stays.
#[test]
fn a_further_voice_message_keeps_its_dot_while_it_plays() {
    use crate::app::AudioView;
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::mxc_uri;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut images = ImageStore::new(Graphics::halfblocks());
    let alice = "@alice:example.org";
    let mut voice = by(alice, "alice", "🎤 note.ogg · 0:12 · 2 kB");
    voice.file = Some(crate::model::Attachment {
        key: "mxc://example.org/v".into(),
        name: "note.ogg".into(),
        size: Some(2000),
        kind: crate::model::MediaKind::Voice,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/v").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    let mut room = demo_rooms().remove(0);
    room.messages = vec![by(alice, "alice", "listen"), voice];
    let rows = build_rows(&room, 60, &theme, None, &images);
    let head = rows_of(&rows, 1)[0];
    assert!(dotted(head), "{:?}", head.line);
    let part = head.audio.expect("the first line of a sound");
    assert!(part.dot);
    for view in [
        AudioView::Loading,
        AudioView::Playing {
            position: std::time::Duration::from_secs(3),
            length: Some(std::time::Duration::from_secs(12)),
            paused: false,
        },
    ] {
        let (line, _) = sound_row(
            part,
            view,
            None,
            &room.messages[1],
            (58, 60),
            &theme,
            &mut images,
        )
        .expect("drawn over");
        assert!(line.to_string().starts_with("· ■ "), "{line:?}");
    }
    // The first message's rows have no part of a sound, and no dot.
    assert!(rows_of(&rows, 0).iter().all(|row| !dotted(row)));
}

#[test]
fn format_call_banner_uses_singular_and_plural() {
    assert_eq!(format_call_banner(1), "call in progress · 1 person");
    assert_eq!(format_call_banner(2), "call in progress · 2 people");
    assert_eq!(format_call_banner(5), "call in progress · 5 people");
}

/// The demo's open room, replaced by its "design" room (which it is in), where
/// Bob's identity changed too: a banner about the room and one about him.
fn replaced_and_warned() -> crate::app::App {
    let mut app = crate::app::App::demo();
    let open = app.open_index().expect("a room is open");
    assert_ne!(app.rooms[open].id, "design");
    app.rooms[open].lineage = crate::replaced::Lineage {
        tombstoned: true,
        successor: Some("design".into()),
        reason: Some("This room has been replaced".into()),
        ..crate::replaced::Lineage::default()
    };
    let watch = app.identities.watch(app.rooms[open].id.clone());
    app.identities.listed(
        watch,
        vec![crate::identity::ChangedPerson::new(
            "@bob:example.org".into(),
            Some("Bob"),
            false,
            crate::identity::Warning::Changed,
        )],
        1,
    );
    app
}

/// The button of the banner about them.
fn accepts(app: &crate::app::App) -> HitId {
    let number = app.identities.people[0].number;
    HitId::Do(Action::Identity(crate::identity::Click::Resolve(number)))
}

/// The text of row `y` of the buffer, columns `from..to`.
fn row_text(buffer: &ratatui::buffer::Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to)
        .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
        .collect()
}

/// A row's spans were drawn by ratatui's `Line`, which moves on by `Span::width`:
/// after "لا" (two cells drawn, one column by that count) a link began a column
/// early, over the space before it and left of where its clicks were taken (found
/// in review).
#[test]
fn a_link_after_arabic_text_is_drawn_where_it_is_clicked() {
    let mut app = crate::app::App::demo();
    let open = app.open_index().expect("a room is open");
    let messages = &mut app.rooms[open].messages;
    messages.push(by(
        "@alice:example.org",
        "alice",
        "لا لا https://example.com/x and on",
    ));
    let msg = messages.len() - 1;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let link = app
        .hits
        .rect_of(HitId::Link(msg, 0))
        .expect("the link's place");
    let buffer = terminal.backend().buffer().clone();
    assert_eq!(
        row_text(&buffer, link.y, link.x, link.x + link.width),
        "https://example.com/x"
    );
    let before = row_text(&buffer, link.y, 0, link.x);
    assert!(before.ends_with("لا لا "), "{before:?}");
    let after = row_text(&buffer, link.y, link.x + link.width, 80);
    assert!(after.starts_with(" and on"), "{after:?}");
}

/// Both banners at the top of the chat, the room's first, each on its own row and
/// each with its own button; the messages go on below them.
#[test]
fn an_old_room_where_an_identity_changed_shows_both_banners_80x24() {
    let mut app = replaced_and_warned();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let go = app
        .hits
        .rect_of(HitId::Do(Action::GoToNewRoom))
        .expect("the replaced room's button");
    let accept = app
        .hits
        .rect_of(accepts(&app))
        .expect("the identity banner's button");
    assert_eq!(accept.y, go.y + 1, "{go:?} {accept:?}");
    // Each button is on top where it is drawn: a click there is its own.
    assert_eq!(
        app.hits.at(go.x, go.y),
        Some(HitId::Do(Action::GoToNewRoom))
    );
    assert_eq!(app.hits.at(accept.x, accept.y), Some(accepts(&app)));
    let buffer = terminal.backend().buffer().clone();
    let room_row = row_text(&buffer, go.y, 0, 80);
    let person_row = row_text(&buffer, accept.y, 0, 80);
    assert!(
        room_row.contains("This room continues in design"),
        "{room_row}"
    );
    assert!(
        person_row.contains("⚠ Bob's identity changed"),
        "{person_row}"
    );
    // The identity banner's words list the people, below the room's banner.
    let words = app
        .hits
        .rect_of(HitId::Do(Action::IdentityChanges))
        .expect("the identity banner's words");
    assert_eq!(words.y, accept.y);
    // The newest message is still there, below both.
    let newest = (accept.y + 1..24)
        .find(|&y| row_text(&buffer, y, 0, 80).contains("Shipping a TUI client"))
        .expect("the messages are drawn below the banners");
    assert!(newest > accept.y);
    insta::assert_snapshot!(format!("{}", terminal.backend()));
}

/// A chat too low for everything: what fits is drawn, the room's banner first, the
/// identity banner on the next row (the last, where there is no more), a message
/// row after them where there is one; nothing panics.
#[test]
fn a_low_chat_with_both_banners_draws_what_fits() {
    // Chats of no rows up to five: one, two and three rows among them.
    for height in 1..=7u16 {
        let mut app = replaced_and_warned();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, height)).unwrap();
        terminal
            .draw(|f| draw(f, &mut app, f.area(), None))
            .unwrap();
        // The pane's border takes a row above and one below.
        let inner = height.saturating_sub(2);
        let go = app.hits.rect_of(HitId::Do(Action::GoToNewRoom));
        let accept = app.hits.rect_of(accepts(&app));
        assert_eq!(go.map(|rect| rect.y), (inner >= 1).then_some(1), "{height}");
        assert_eq!(
            accept.map(|rect| rect.y),
            (inner >= 2).then_some(2),
            "{height}"
        );
        if inner >= 3 {
            // The newest message's last line, on the last row (the scrollbar's
            // column aside).
            let buffer = terminal.backend().buffer();
            let below = row_text(buffer, height - 2, 1, 58);
            assert!(!below.trim().is_empty(), "{height}: {below:?}");
        }
    }
}

// ----- dates beside the times ---------------------------------------------------

/// Today in the tests of dates: a Wednesday.
const TODAY: jiff::civil::Date = jiff::civil::Date::constant(2026, 12, 16);

/// A message of `sender`'s at `time` on `date`; its day told apart as the worker
/// tells it, on `TODAY`.
fn dated(sender: &str, time: &str, date: jiff::civil::Date, body: &str) -> Message {
    Message {
        time: time.into(),
        day: crate::dates::day_line(date, TODAY),
        date: Some(date),
        ..by(&format!("@{sender}:example.org"), sender, body)
    }
}

/// The text of each row of `room`, laid out `width` wide with `dates`.
fn dated_rows(room: &Room, width: usize, dates: Dates) -> Vec<String> {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let emotes = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored: &BTreeSet::new(),
    };
    let lay = Lay::new(width, &theme, None, &images, None, &emotes).with_dates(dates);
    lay_all(room, &lay)
        .rows
        .iter()
        .map(|row| row.line.to_string())
        .collect()
}

fn on(today: jiff::civil::Date, style: crate::dates::DateStyle) -> Dates {
    Dates { style, today }
}

/// The four kinds of day: today, yesterday, this year, and a year ago or longer.
fn four_days() -> Room {
    let mut room = demo_rooms().remove(0);
    room.messages = vec![
        dated(
            "alice",
            "09:30",
            jiff::civil::date(2025, 12, 16),
            "a year ago",
        ),
        dated("bob", "18:05", jiff::civil::date(2026, 11, 3), "last month"),
        dated(
            "carol",
            "21:10",
            jiff::civil::date(2026, 12, 15),
            "yesterday",
        ),
        dated("dave", "08:00", TODAY, "this morning"),
    ];
    room
}

/// The header rows (`● name …`) among `rows`.
fn header_rows(rows: &[String]) -> Vec<&str> {
    rows.iter()
        .map(String::as_str)
        .filter(|row| row.starts_with("● "))
        .collect()
}

#[test]
fn headers_of_earlier_days_show_the_date_and_todays_the_time_only() {
    use crate::dates::DateStyle;
    let rows = dated_rows(&four_days(), 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(
        header_rows(&rows),
        [
            // Twelve months back: the year, in four digits.
            "● alice  09:30 - 16 Dec 2025",
            "● bob  18:05 - 3 Nov",
            // Yesterday is a date too, not "Yesterday".
            "● carol  21:10 - 15 Dec",
            "● dave  08:00",
        ],
        "{rows:#?}"
    );
    // The day lines are as they were.
    for day in [
        " Tue 16 Dec 2025 ",
        " Tue 3 Nov 2026 ",
        " Yesterday ",
        " Today ",
    ] {
        assert!(
            rows.iter()
                .any(|row| row.starts_with('─') && row.contains(day)),
            "{day}: {rows:#?}"
        );
    }
}

/// The worker names a message's day on its own day, and names it again only when
/// the room changes: after midnight its words can be a day behind, and two
/// messages can share words but not a day, or a day but not words. Days are told
/// apart by their dates.
#[test]
fn days_are_told_apart_by_their_dates_not_by_the_workers_words() {
    use crate::dates::DateStyle;
    let yesterday = TODAY.yesterday().unwrap();
    // Named before midnight: "Today", though it is yesterday's now.
    let mut evening = dated("alice", "23:50", yesterday, "good night");
    evening.day = "Today".into();
    let mut late = dated("alice", "23:55", yesterday, "really");
    late.day = "Yesterday".into();
    let morning = dated("alice", "00:10", TODAY, "good morning");
    assert_eq!(morning.day, "Today");
    let mut room = demo_rooms().remove(0);
    room.messages = vec![evening, late, morning];
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    let lines: Vec<&str> = rows
        .iter()
        .map(String::as_str)
        .filter(|row| row.starts_with('─'))
        .collect();
    assert_eq!(lines.len(), 2, "{rows:#?}");
    assert!(lines[0].contains(" Yesterday "), "{rows:#?}");
    assert!(lines[1].contains(" Today "), "{rows:#?}");
    // One header for the two of yesterday, one for this morning's.
    assert_eq!(
        header_rows(&rows),
        ["● alice  23:50 - 15 Dec", "● alice  00:10"],
        "{rows:#?}"
    );
}

/// Ours, waiting to go out (offline, say) since before midnight: the SDK dates it
/// when it was written, so it shows the time only that day, and the date once the
/// day is over; once sent, it is dated when it went out (see the reuse test).
#[test]
fn a_message_waiting_to_go_out_over_midnight_is_dated_when_it_was_written() {
    use crate::dates::DateStyle;
    use crate::model::ItemRef;
    let tomorrow = TODAY.tomorrow().unwrap();
    let mut echo = dated("alice", "23:59", TODAY, "sent offline");
    echo.state = SendState::Sending;
    echo.item = Some(ItemRef::Transaction("t1".into()));
    let mut room = demo_rooms().remove(0);
    room.messages = vec![echo];
    let line = |rows: &[String]| {
        rows.iter()
            .find(|row| row.starts_with('─'))
            .cloned()
            .unwrap_or_default()
    };
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  23:59"], "{rows:#?}");
    assert!(line(&rows).contains(" Today "), "{rows:#?}");
    let rows = dated_rows(&room, 60, on(tomorrow, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  23:59 - 16 Dec"], "{rows:#?}");
    assert!(line(&rows).contains(" Yesterday "), "{rows:#?}");
    // Sent at five past: the sent message takes its place.
    let mut sent = dated("alice", "00:05", tomorrow, "sent offline");
    sent.item = Some(ItemRef::Event("$sent".into()));
    room.messages = vec![sent];
    let rows = dated_rows(&room, 60, on(tomorrow, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  00:05"], "{rows:#?}");
    assert!(line(&rows).contains(" Today "), "{rows:#?}");
}

/// agy's L1: without a time, the date stands alone (no dash), and with neither
/// nothing follows the name.
#[test]
fn a_header_without_a_time_has_its_date_alone_or_nothing_after_the_name() {
    use crate::dates::DateStyle;
    let yesterday = TODAY.yesterday().unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![dated("alice", "", yesterday, "timeless")];
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  15 Dec"], "{rows:#?}");
    room.messages[0].date = None;
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice"], "{rows:#?}");
}

#[test]
fn each_date_style_writes_the_headers_its_own_way() {
    use crate::dates::DateStyle;
    let room = four_days();
    let headers = |style| {
        let rows = dated_rows(&room, 60, on(TODAY, style));
        header_rows(&rows)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        headers(DateStyle::Off),
        [
            "● alice  09:30",
            "● bob  18:05",
            "● carol  21:10",
            "● dave  08:00"
        ]
    );
    assert_eq!(
        headers(DateStyle::Dotted),
        [
            "● alice  09:30 - 16.12.25",
            "● bob  18:05 - 03.11.26",
            "● carol  21:10 - 15.12.26",
            "● dave  08:00"
        ]
    );
    assert_eq!(
        headers(DateStyle::Iso),
        [
            "● alice  09:30 - 2025-12-16",
            "● bob  18:05 - 2026-11-03",
            "● carol  21:10 - 2026-12-15",
            "● dave  08:00"
        ]
    );
    assert_eq!(
        headers(DateStyle::Us),
        [
            "● alice  09:30 - 12/16/25",
            "● bob  18:05 - 11/03/26",
            "● carol  21:10 - 12/15/26",
            "● dave  08:00"
        ]
    );
    // The day lines do not follow the style.
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::Iso));
    assert!(rows.iter().any(|row| row.contains(" Tue 3 Nov 2026 ")));
}

#[test]
fn a_narrow_row_drops_the_date_before_the_time() {
    use crate::dates::DateStyle;
    let mut room = demo_rooms().remove(0);
    room.messages = vec![dated(
        "alice",
        "09:30",
        jiff::civil::date(2025, 12, 16),
        "a year ago",
    )];
    // "● alice  09:30 - 16 Dec 2025" is 28 columns, "● alice  09:30" 14, and
    // "● alice" 7: the date goes first, then the time, never a part of either.
    for cols in 7..=40 {
        let rows = dated_rows(&room, cols, on(TODAY, DateStyle::DayMonth));
        let header = header_rows(&rows)[0];
        assert!(width(header) <= cols, "{cols}: {header:?}");
        let expected = match cols {
            28.. => "● alice  09:30 - 16 Dec 2025",
            14..28 => "● alice  09:30",
            _ => "● alice",
        };
        assert_eq!(header, expected, "{cols}");
    }
}

/// The text of the header row of `sender` on the screen, from its dot to the
/// chat's border.
fn header_on_screen(buffer: &ratatui::buffer::Buffer, sender: &str) -> String {
    let area = buffer.area;
    (0..area.height)
        .map(|y| row_text(buffer, y, 0, area.width))
        .find_map(|row| {
            let at = row.find(&format!("● {sender}"))?;
            let rest = &row[at..];
            let inside = rest.split(['│', '┃', '║']).next().unwrap_or(rest);
            Some(inside.trim_end().to_owned())
        })
        .unwrap_or_else(|| panic!("no header of {sender}"))
}

fn screen(app: &mut crate::app::App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

/// The demo with its open room holding `messages`, on a clock that says `today`.
fn dated_app(today: jiff::civil::Date, messages: Vec<Message>) -> crate::app::App {
    let mut app = crate::app::App::demo();
    app.date_clock = crate::dates::Clock::Fixed(today);
    app.on_tick();
    let open = app.open_index().expect("a room is open");
    app.rooms[open].messages = messages;
    app.timeline_rev += 1;
    app
}

/// agy's note on `matrix/rooms/reuse.rs`: a message of today's is one of yesterday's
/// at midnight, with no new message and no restart; its day line says so too,
/// whatever the worker labelled it with the day before.
#[test]
fn at_midnight_todays_messages_get_their_date_without_a_restart() {
    let mut app = dated_app(TODAY, vec![dated("alice", "23:50", TODAY, "good night")]);
    let before = screen(&mut app, 80, 24);
    assert_eq!(header_on_screen(&before, "alice"), "● alice  23:50");
    let rows: Vec<String> = (0..24).map(|y| row_text(&before, y, 0, 80)).collect();
    assert!(
        rows.iter().any(|row| row.contains("─ Today ─")),
        "{rows:#?}"
    );

    // The clock goes on; the tick sees the new day and asks for a frame.
    app.date_clock = crate::dates::Clock::Fixed(TODAY.tomorrow().unwrap());
    app.take_dirty();
    app.on_tick();
    assert!(app.take_dirty(), "a new day is drawn");
    app.on_tick();
    assert!(!app.take_dirty(), "only once");
    let after = screen(&mut app, 80, 24);
    assert_eq!(header_on_screen(&after, "alice"), "● alice  23:50 - 16 Dec");
    let rows: Vec<String> = (0..24).map(|y| row_text(&after, y, 0, 80)).collect();
    assert!(
        rows.iter().any(|row| row.contains("─ Yesterday ─")),
        "{rows:#?}"
    );
    assert!(!rows.iter().any(|row| row.contains(" Today ")), "{rows:#?}");
}

/// At 80x24 the date fits beside a long name; in a narrower window the date goes
/// and the time stays; narrower still, the name alone.
#[test]
fn the_date_goes_first_in_a_narrow_window() {
    let long = "Bartholomew Longname";
    let message = || {
        vec![Message {
            sender: long.into(),
            ..dated(
                "bart",
                "09:30",
                jiff::civil::date(2025, 12, 16),
                "a year ago",
            )
        }]
    };
    let mut app = dated_app(TODAY, message());
    let header = header_on_screen(&screen(&mut app, 80, 24), long);
    assert_eq!(header, format!("● {long}  09:30 - 16 Dec 2025"));
    let mut app = dated_app(TODAY, message());
    let header = header_on_screen(&screen(&mut app, 40, 12), long);
    assert_eq!(header, format!("● {long}  09:30"));
    let mut app = dated_app(TODAY, message());
    let header = header_on_screen(&screen(&mut app, 28, 12), long);
    assert!(
        !header.contains(':') && !header.contains("Dec"),
        "{header:?}"
    );
}

#[test]
fn the_date_style_setting_cycles_is_saved_and_redraws_the_headers() {
    use crate::modal::Setting;
    let dir = std::env::temp_dir().join(format!("matrix-rat-dates-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    let yesterday = jiff::civil::date(2026, 12, 15);
    let mut app = dated_app(TODAY, vec![dated("carol", "21:10", yesterday, "hi")]);
    app.set_config_file(&file);
    assert_eq!(app.setting_value(Setting::DateStyle), "16 Dec");
    assert_eq!(
        header_on_screen(&screen(&mut app, 80, 24), "carol"),
        "● carol  21:10 - 15 Dec"
    );
    for (label, saved, header) in [
        ("16.12.25", "dd.mm.yy", "● carol  21:10 - 15.12.26"),
        ("2025-12-16", "iso", "● carol  21:10 - 2026-12-15"),
        ("12/16/25", "us", "● carol  21:10 - 12/15/26"),
        ("off", "off", "● carol  21:10"),
        ("16 Dec", "day-month", "● carol  21:10 - 15 Dec"),
    ] {
        app.perform(Action::Setting(Setting::DateStyle));
        assert_eq!(app.setting_value(Setting::DateStyle), label);
        assert!(app.toast.as_ref().unwrap().0.contains(label));
        let config = crate::config::Config::load(&file).unwrap();
        assert_eq!(config.date_style.name(), saved);
        assert_eq!(header_on_screen(&screen(&mut app, 80, 24), "carol"), header);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
