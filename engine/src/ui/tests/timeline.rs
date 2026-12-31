//! The messages of a chat: the kinds there are, several of one person in a row, text with formats
//! and tables, what is said of a deleted one and of a change that failed, and the line that leads
//! back to the newest. At the end: which messages stay in sight when the window becomes higher or
//! lower.

use super::*;

#[test]
fn detached_banner() {
    let mut app = App::demo();
    render(&mut app, 100, 30);
    app.timeline.detached = true;
    app.timeline.reached_end = false;
    app.perform(Action::SelectOlder);
    app.perform(Action::SelectOlder);
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn message_kinds() {
    use crate::model::{Message, MsgKind, SendState};
    let mut app = App::demo();
    let base = |sender: &str, body: &str| Message {
        sender: sender.into(),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };
    let room = &mut app.rooms[0];
    room.typing = None;
    room.messages = vec![
        Message {
            kind: MsgKind::System,
            ..base("", "alice created the room")
        },
        base("alice", "A normal message."),
        Message {
            kind: MsgKind::Emote,
            ..base("bob", "waves")
        },
        Message {
            kind: MsgKind::Redacted,
            ..base("bob", "Message deleted")
        },
        Message {
            kind: MsgKind::Undecryptable,
            ..base("bob", "Unable to decrypt (waiting for keys)")
        },
        Message {
            kind: MsgKind::ReadMarker,
            ..Message::default()
        },
        Message {
            reply_to: Some((String::new(), "an earlier message".into())),
            ..base("alice", "A reply.")
        },
        Message {
            state: SendState::Sending,
            own: true,
            ..base("you", "On its way")
        },
        Message {
            state: SendState::Failed,
            own: true,
            ..base("you", "Did not make it")
        },
    ];
    insta::assert_snapshot!(render(&mut app, 70, 26));
}

#[test]
fn notice_messages_and_themes() {
    use crate::model::{Message, MsgKind};

    // Demo bridged room (`carol`, bridged via Signal) includes a bridge notice.
    let mut app = App::demo();
    let carol_idx = app
        .rooms
        .iter()
        .position(|r| r.name == "carol")
        .expect("demo carol room");
    // The bridge's notice after carol's message, just before the ones added here.
    app.rooms[carol_idx].messages.swap(0, 1);
    app.rooms[carol_idx].messages[1].day = "Today".into();
    app.rooms[carol_idx].messages[1].time = "09:05".into();
    app.show_room(carol_idx);
    // Add a second consecutive bridge notice (grouped) and a user message followed by
    // a `/notice` from the same sender (breaks grouping) and another normal message.
    app.rooms[carol_idx].messages.extend([
        Message {
            sender: "Signal bridge".into(),
            sender_id: Some("@signalbot:example.org".into()),
            time: "09:06".into(),
            day: "Today".into(),
            body: "Reconnected to Signal.".into(),
            kind: MsgKind::Notice,
            ..Message::default()
        },
        Message {
            sender: "you".into(),
            sender_id: Some("@you:example.org".into()),
            time: "09:10".into(),
            day: "Today".into(),
            body: "Checking the bridge now.".into(),
            own: true,
            ..Message::default()
        },
        Message {
            sender: "you".into(),
            sender_id: Some("@you:example.org".into()),
            time: "09:11".into(),
            day: "Today".into(),
            body: "Maintenance complete.".into(),
            kind: MsgKind::Notice,
            own: true,
            ..Message::default()
        },
        Message {
            sender: "you".into(),
            sender_id: Some("@you:example.org".into()),
            time: "09:12".into(),
            day: "Today".into(),
            body: "Back to normal chat.".into(),
            own: true,
            ..Message::default()
        },
    ]);
    // Normalize sender_id on the demo bridge notice so the two bridge notices group.
    app.rooms[carol_idx].messages[1].sender_id = Some("@signalbot:example.org".into());

    insta::assert_snapshot!("notices_bridged_80x24", render(&mut app, 80, 24));
    insta::assert_snapshot!("notices_bridged_40", render(&mut app, 40, 24));

    // Across every built-in theme (including high-contrast and terminal) and NO_COLOR:
    // the `· notice` mark is always rendered (italic) and the notice body uses Role::Muted.
    use crate::theme::{Role, Theme};
    use ratatui::style::{Color, Modifier};
    let mut themes: Vec<(String, Theme)> = Theme::builtin_names()
        .into_iter()
        .map(|name| {
            let theme = Theme::builtin(&name).unwrap();
            (name, theme)
        })
        .collect();
    let mut no_color = Theme::builtin("rat-dark").unwrap();
    no_color.strip_colors();
    themes.push(("no-color".to_owned(), no_color));

    for (name, theme) in themes {
        let mut themed = App::demo();
        themed.theme = theme.clone();
        themed.show_room(carol_idx);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| super::draw(f, &mut themed)).unwrap();
        let buf = terminal.backend().buffer();
        let screen = format!("{}", terminal.backend());
        assert!(
            screen.contains("· notice"),
            "theme {name} missing notice mark:\n{screen}"
        );
        // Locate the notice body cell ("Warning:") and verify it uses Role::Muted.
        let mut found_body = false;
        let mut found_mark = false;
        for y in 0..buf.area.height {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(byte) = row.find("Warning:") {
                let col = crate::text::width(&row[..byte]) as u16;
                let cell = &buf[(col, y)];
                assert_eq!(
                    cell.fg,
                    theme.style(Role::Muted).fg.unwrap_or(Color::Reset),
                    "theme {name} notice body fg mismatch"
                );
                if name != "no-color" {
                    assert_ne!(
                        cell.fg,
                        theme.style(Role::Text).fg.unwrap_or(Color::Reset),
                        "theme {name} notice body should differ from normal text"
                    );
                }
                found_body = true;
            }
            if let Some(byte) = row.find("· notice") {
                let col = crate::text::width(&row[..byte]) as u16;
                let cell = &buf[(col, y)];
                assert!(
                    cell.modifier.contains(Modifier::ITALIC),
                    "theme {name} notice mark should stay italic (incl. NO_COLOR)"
                );
                found_mark = true;
            }
        }
        assert!(
            found_body && found_mark,
            "theme {name}: body={found_body} mark={found_mark}"
        );
    }

    // Very narrow pane: drops the timestamp before dropping `· notice`.
    let mut narrow = App::demo();
    narrow.show_room(carol_idx);
    let text = render(&mut narrow, 28, 24);
    assert!(text.contains("· notice"), "{text}");
}

/// Changes of ours that could not be sent: an edit, a deletion, a reaction; and a
/// message held up behind them.
#[test]
fn failed_changes() {
    use crate::model::{DeletedBy, Deletion, Message, MsgKind, Reaction, SendState};
    let mut app = App::demo();
    let mine = |body: &str| Message {
        sender: "you".into(),
        own: true,
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };
    let room = &mut app.rooms[0];
    room.typing = None;
    room.messages = vec![
        Message {
            edited: true,
            edit_error: Some("not allowed in this room".into()),
            ..mine("Fixed the typo")
        },
        Message {
            kind: MsgKind::Redacted,
            deleted: Some(Deletion {
                reason: None,
                by: DeletedBy::Sender,
            }),
            delete_error: Some(String::new()),
            ..mine("Message deleted")
        },
        Message {
            reactions: vec![Reaction {
                key: "👍".into(),
                count: 1,
                own: true,
                failed: true,
            }],
            ..mine("Ship it")
        },
        Message {
            state: SendState::Sending,
            held: true,
            ..mine("And one more")
        },
    ];
    insta::assert_snapshot!(render(&mut app, 110, 16));
}

/// Deleted messages say why, and who deleted them when it was not the sender: by the
/// sender, by a moderator with a reason, by a moderator without one, and by us.
#[test]
fn deleted_reasons() {
    use crate::model::{DeletedBy, Deletion, Message, MsgKind};
    let mut app = App::demo();
    let carol = || DeletedBy::Other {
        user_id: "@carol:example.org".into(),
        name: "carol".into(),
    };
    let deleted = |time: &str, reason: Option<&str>, by: DeletedBy| Message {
        sender: "bob".into(),
        sender_id: Some("@bob:example.org".into()),
        time: time.into(),
        day: "Today".into(),
        body: "Message deleted".into(),
        kind: MsgKind::Redacted,
        deleted: Some(Deletion {
            reason: reason.map(Into::into),
            by,
        }),
        ..Message::default()
    };
    let room = &mut app.rooms[0];
    room.typing = None;
    room.messages = vec![
        deleted("12:00", Some("sent to the wrong room"), DeletedBy::Sender),
        deleted("12:01", Some("spam link"), carol()),
        deleted("12:02", None, carol()),
        deleted("12:03", Some("off topic"), DeletedBy::Us),
    ];
    insta::assert_snapshot!(render(&mut app, 70, 20));
}

/// Several messages of one person in a row: each further one starts with
/// a muted dot under the header's `●`, on its first line only. A reaction row between
/// two of them changes nothing, a reply in a run has the dot in front of its quote,
/// and after the "new" line the sender's header comes again. Without colours
/// (`NO_COLOR`) and in 256 colours the dot is there all the same, and a selected
/// message keeps it on its highlight.
#[test]
fn several_messages_in_a_row() {
    use crate::model::{Message, MsgKind, Reaction};
    use crate::theme::{Role, Theme};
    use ratatui::buffer::Cell;
    use ratatui::style::{Color, Modifier};
    let said = |sender: &str, body: &str| Message {
        id: body.into(),
        sender: sender.into(),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };
    let messages = vec![
        said("alice", "Three in a row: the first,"),
        said("alice", "the second,"),
        said(
            "alice",
            "and the third, long enough to be wrapped onto a second row.",
        ),
        Message {
            reactions: vec![Reaction {
                key: "👍".into(),
                count: 2,
                own: false,
                failed: false,
            }],
            ..said("bob", "A reaction under this one.")
        },
        said("bob", "The next one is still bob's."),
        Message {
            reply_to: Some(("alice".into(), "the second,".into())),
            ..said("bob", "A reply in the run.")
        },
        Message {
            kind: MsgKind::ReadMarker,
            ..Message::default()
        },
        said("bob", "After the new line, his header again."),
        said("bob", "And a dot."),
    ];
    // `colours`: what is done to the theme's colours at the start (as for
    // `NO_COLOR`, or a terminal with 256 colours).
    let app_with = |colours: fn(&mut Theme)| {
        let mut app = App::demo();
        colours(&mut app.theme);
        let room = &mut app.rooms[0];
        room.typing = None;
        room.messages = messages.clone();
        app
    };
    // The cell of the dot in front of `text`, as drawn.
    let dot_cell = |app: &mut App, text: &str| -> Cell {
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let want: Vec<String> = format!("· {text}").chars().map(String::from).collect();
        for y in 0..buffer.area.height {
            let cells: Vec<&str> = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            for x in 0..cells.len().saturating_sub(want.len()) {
                if want
                    .iter()
                    .zip(&cells[x..])
                    .all(|(want, cell)| want == cell)
                {
                    return buffer[(x as u16, y)].clone();
                }
            }
        }
        panic!("no dot in front of {text:?}");
    };
    let select = |app: &mut App, at: usize| {
        for _ in 0..messages.len() {
            if app.timeline.selected == Some(at) {
                return;
            }
            app.perform(Action::SelectOlder);
        }
        assert_eq!(app.timeline.selected, Some(at));
    };

    let mut app = app_with(|_| {});
    let wide = render(&mut app, 80, 30);
    insta::assert_snapshot!("several_messages_in_a_row", wide);
    insta::assert_snapshot!("several_messages_in_a_row_narrow", render(&mut app, 40, 30));
    // Muted: the colour of the header's time.
    let timestamp = app.theme.style(Role::Timestamp).fg.unwrap();
    let dot = dot_cell(&mut app, "the second,");
    assert_eq!(dot.fg, timestamp);
    // Selected: on the highlight, still muted.
    select(&mut app, 1);
    let dot = dot_cell(&mut app, "the second,");
    assert_eq!(dot.fg, timestamp);
    assert_eq!(Some(dot.bg), app.theme.style(Role::MessageSelected).bg);

    // Without colours: the same screen, the dot in it.
    let mut app = app_with(Theme::strip_colors);
    assert_eq!(render(&mut app, 80, 30), wide);
    let dot = dot_cell(&mut app, "the second,");
    assert_eq!((dot.fg, dot.bg), (Color::Reset, Color::Reset));
    assert!(!dot.modifier.contains(Modifier::REVERSED));
    // A selected message is reversed, the dot with it.
    select(&mut app, 1);
    let dot = dot_cell(&mut app, "the second,");
    assert!(dot.modifier.contains(Modifier::REVERSED), "{dot:?}");

    // In 256 colours: the nearest of them.
    let mut app = app_with(Theme::downgrade_to_256);
    assert_eq!(render(&mut app, 80, 30), wide);
    let dot = dot_cell(&mut app, "the second,");
    assert!(matches!(dot.fg, Color::Indexed(_)), "{dot:?}");
}

#[test]
fn formatted_messages() {
    use crate::model::Message;
    let mut app = App::demo();
    let html = |html: &str| Message {
        sender: "alice".into(),
        time: "12:00".into(),
        day: "Today".into(),
        body: "plain fallback".into(),
        html: Some(html.into()),
        ..Message::default()
    };
    let room = &mut app.rooms[0];
    room.typing = None;
    room.messages = vec![
        html(
            "Some <strong>bold</strong>, <em>italic</em>, <del>struck</del> and <code>code</code>.",
        ),
        html(
            "<blockquote><p>A quote that is long enough to need wrapping onto a second row here.</p></blockquote><p>And the answer.</p>",
        ),
        html("<ul><li>first</li><li>second</li></ul><ol><li>one</li><li>two</li></ol>"),
        html(
            "<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre>",
        ),
        html(
            "A <a href=\"https://example.org\">link</a> and a <span data-mx-spoiler>secret</span>.",
        ),
    ];
    insta::assert_snapshot!("formatted_covered", render(&mut app, 64, 30));
    // Selecting the message uncovers its spoiler.
    app.perform(Action::SelectOlder);
    insta::assert_snapshot!("formatted_revealed", render(&mut app, 64, 30));
}

#[test]
fn table_messages() {
    use crate::model::Message;
    let msg = |html: &str| Message {
        sender: "alice".into(),
        time: "12:00".into(),
        day: "Today".into(),
        body: "plain table fallback".into(),
        html: Some(html.into()),
        ..Message::default()
    };

    // 80x24: aligned table with right-aligned numbers & inline formatting + wrapped multi-line table.
    let mut app = App::demo();
    app.rooms[0].typing = None;
    app.rooms[0].messages = vec![
        msg("<table>\
                <thead><tr>\
                    <th>Client</th>\
                    <th align=\"center\">Status</th>\
                    <th align=\"right\">Ms</th>\
                </tr></thead>\
                <tbody>\
                    <tr><td><strong>Terminal</strong></td><td align=\"center\"><code>ok</code></td><td align=\"right\">12</td></tr>\
                    <tr><td><a href=\"https://example.org\">Browser</a></td><td align=\"center\"><em>ready</em></td><td align=\"right\">108</td></tr>\
                </tbody>\
            </table>"),
        msg("<table>\
                <thead><tr><th>ID</th><th>Notes</th></tr></thead>\
                <tbody>\
                    <tr><td>1</td><td>Cells wrap cleanly inside their column when a note is longer than the pane</td></tr>\
                    <tr><td>2</td><td>Short</td></tr>\
                </tbody>\
            </table>"),
    ];
    insta::assert_snapshot!("tables_80x24", render(&mut app, 80, 24));

    // 40-col phone width: compact 2-column table with CJK/emoji and empty cell still fits as a grid.
    let mut narrow_fit = App::demo();
    narrow_fit.rooms[0].typing = None;
    narrow_fit.rooms[0].messages = vec![msg("<table>\
            <thead><tr><th>項目</th><th>値</th></tr></thead>\
            <tbody>\
                <tr><td>日本語</td><td>確認 🦀</td></tr>\
                <tr><td>Empty</td><td></td></tr>\
            </tbody>\
        </table>")];
    insta::assert_snapshot!("tables_narrow_fits_40", render(&mut narrow_fit, 40, 24));

    // 40-col phone width: wide 4-column table with ragged row flips to "Header: value" blocks.
    let mut narrow_fallback = App::demo();
    narrow_fallback.rooms[0].typing = None;
    narrow_fallback.rooms[0].messages = vec![msg("<table>\
            <thead><tr><th>Server</th><th>Version</th><th>Memory</th><th>Notes</th></tr></thead>\
            <tbody>\
                <tr><td><strong>Tuwunel</strong></td><td>2.1.0</td><td>640 MB</td><td>Live homeserver with Matrix v1.19</td></tr>\
                <tr><td>Continuwuity</td><td>26.11</td></tr>\
            </tbody>\
        </table>")];
    insta::assert_snapshot!(
        "tables_narrow_fallback_40",
        render(&mut narrow_fallback, 40, 24)
    );

    // Huge table hitting column cap shows the truncation note cleanly at 80x24.
    let huge_cols = format!(
        "<table><thead><tr>{}</tr></thead><tbody><tr>{}</tr></tbody></table>",
        (1..=40)
            .map(|i| format!("<th>C{i}</th>"))
            .collect::<String>(),
        (1..=40)
            .map(|i| format!("<td>{i}</td>"))
            .collect::<String>(),
    );
    let mut huge_app = App::demo();
    huge_app.rooms[0].typing = None;
    huge_app.rooms[0].messages = vec![msg(&huge_cols)];
    let huge_text = render(&mut huge_app, 80, 24);
    assert!(huge_text.contains("8 more columns omitted"), "{huge_text}");
}

/// Demo app with 24 numbered messages in the open room, enough to overflow both
/// tall (30-row) and short (14-row) viewports deterministically.
fn refit_app() -> App {
    use crate::model::{Message, MsgKind, SendState};
    let mut app = App::demo();
    let messages: Vec<Message> = (1..=24)
        .map(|n| Message {
            id: format!("m{n:02}"),
            sender: if n % 2 == 1 { "alice" } else { "bob" }.into(),
            time: format!("10:{n:02}"),
            day: "Today".into(),
            body: format!("Message {n:02}"),
            kind: MsgKind::Text,
            state: SendState::Sent,
            ..Message::default()
        })
        .collect();
    app.rooms[app.active].messages = messages;
    app.timeline_rev += 1;
    app
}

#[test]
fn timeline_height_refit_keeps_selected_message() {
    use crate::input::InputEvent;
    use crate::ui::hit::HitId;

    let mut app = refit_app();
    // Draw tall first so `page` is recorded.
    let _ = render(&mut app, 100, 30);
    // Move up into the timeline to select a message near the top of the tall view.
    for _ in 0..13 {
        app.perform(Action::SelectOlder);
    }
    let selected = app.timeline.selected.expect("message selected");
    let label = app.rooms[app.active].messages[selected].body.clone();
    let tall = render(&mut app, 100, 30);
    assert!(tall.contains(&label), "{label} not on tall screen:\n{tall}");
    assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
    insta::assert_snapshot!("timeline_height_refit_tall", tall);

    // Shrink the window (terminal resize or phone keyboard): the selected message
    // stays in view instead of scrolling off the top.
    app.on_event(InputEvent::Resize(100, 14));
    let short = render(&mut app, 100, 14);
    assert!(
        short.contains(&label),
        "{label} lost after shrinking:\n{short}"
    );
    assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
    insta::assert_snapshot!("timeline_height_refit_short", short);

    // Grow tall again: the selected message remains visible and scroll is fitted.
    app.on_event(InputEvent::Resize(100, 30));
    let tall_again = render(&mut app, 100, 30);
    assert!(
        tall_again.contains(&label),
        "{label} lost after growing tall again:\n{tall_again}"
    );
    assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
    insta::assert_snapshot!("timeline_height_refit_tall_again", tall_again);
}

#[test]
fn height_change_keeps_newest_at_bottom_when_following() {
    let mut app = refit_app();
    let tall = render(&mut app, 100, 30);
    assert_eq!(app.timeline.scroll, 0);
    assert!(tall.contains("Message 24"), "{tall}");

    let short = render(&mut app, 100, 14);
    assert_eq!(app.timeline.scroll, 0);
    assert!(short.contains("Message 24"), "{short}");

    let tall_again = render(&mut app, 100, 30);
    assert_eq!(app.timeline.scroll, 0);
    assert!(tall_again.contains("Message 24"), "{tall_again}");
}

#[test]
fn height_change_clamps_scroll_to_new_range() {
    let mut app = refit_app();
    // Draw short and scroll all the way to the oldest message.
    let _ = render(&mut app, 100, 12);
    app.perform(Action::JumpToOldest);
    let _ = render(&mut app, 100, 12);
    let scroll_short = app.timeline.scroll;
    assert!(scroll_short > 0);

    // Grow taller: max_scroll shrinks, so scroll is clamped to the new range and
    // the oldest message stays at the top.
    let tall = render(&mut app, 100, 30);
    assert!(
        app.timeline.scroll < scroll_short,
        "expected scroll {} < {scroll_short}",
        app.timeline.scroll
    );
    assert!(tall.contains("Message 01"), "{tall}");

    // Grow tall enough to hold every message: scroll clamps all the way to 0.
    let huge = render(&mut app, 100, 80);
    assert_eq!(app.timeline.scroll, 0);
    assert!(
        huge.contains("Message 01") && huge.contains("Message 24"),
        "{huge}"
    );
}

#[test]
fn same_height_does_not_refit_scroll() {
    use crate::ui::hit::HitId;

    let mut app = refit_app();
    let _ = render(&mut app, 100, 30);
    // Select an older message near the top of the tall view.
    for _ in 0..13 {
        app.perform(Action::SelectOlder);
    }
    let selected = app.timeline.selected.expect("selected");
    let _ = render(&mut app, 100, 30);
    assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
    assert!(!app.timeline.reveal_selected);

    // Changing height refits once to keep `selected` in view...
    let _ = render(&mut app, 100, 14);
    assert!(app.hits.rect_of(HitId::Message(selected)).is_some());

    // ...then scrolling away at the same height is left alone on subsequent frames.
    app.perform(Action::PageDown);
    app.perform(Action::PageDown);
    let _ = render(&mut app, 100, 14);
    assert!(
        app.hits.rect_of(HitId::Message(selected)).is_none(),
        "selected message should be scrolled off screen"
    );
    let scrolled = app.timeline.scroll;
    let _ = render(&mut app, 100, 14);
    assert_eq!(app.timeline.scroll, scrolled);
    assert!(app.hits.rect_of(HitId::Message(selected)).is_none());

    // And once scrolled away from selection, another height change does not yank
    // back to the off-screen selection.
    let _ = render(&mut app, 100, 10);
    assert!(app.hits.rect_of(HitId::Message(selected)).is_none());
}
