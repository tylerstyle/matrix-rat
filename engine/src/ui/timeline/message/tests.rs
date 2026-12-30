use std::collections::BTreeSet;

use ratatui::style::Modifier;

use crate::action::Action;
use crate::config::LinkPreviews;
use crate::images::{Graphics, ImageStore};
use crate::matrix::EmoteCatalog;
use crate::model::{Message, MsgKind, Room, RoomKind, ThreadSummary, demo_rooms};
use crate::previews::PreviewStore;
use crate::text::width;
use crate::theme::{DEFAULT_THEME, Role, Theme};
use crate::ui::hit::HitId;
use crate::ui::timeline::lay::{EmoteView, PreviewView, build_layout, build_rows};
use crate::ui::timeline::row::Row;
use crate::ui::timeline::tests::by;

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
