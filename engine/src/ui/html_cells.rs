//! In the browser, ratzilla writes each cell of the grid with `innerHTML`
//! (`docs/WEB-PHASE-2.md` §2). That is safe while a cell holds one grapheme at most and
//! never the start of markup: `<` followed by an ASCII letter, `/`, `!` or `?`. These
//! tests draw messages full of markup on every screen that shows message text and look
//! at every cell.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_segmentation::UnicodeSegmentation;

use crate::action::Action;
use crate::app::App;
use crate::details::{DetailsView, SourceState};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{EventSource, SearchHit, SourceKind};
use crate::modal::Modal;
use crate::model::{Attachment, ItemRef, MediaKind, Message, Reaction, SendState, ThreadSummary};

/// Markup of every kind: tags, closing tags, comments and declarations, processing
/// instructions, entities, and `<` before a combining mark, a joiner and an emoji.
const MARKUP: [&str; 10] = [
    "<script>alert(1)</script>",
    "<img src=x onerror=alert(1)>",
    "</div></span><b>bold</b>",
    "<!-- a comment --> <!DOCTYPE html> <![CDATA[x]]>",
    "<?xml version=\"1.0\"?>",
    "&lt;b&gt; &amp;amp; &#60;i&#62; &#x3C;u&#x3E; &nbsp; &quot;",
    "<a href=\"javascript:alert(1)\">a link</a>",
    "<<script>> <</b>>",
    "a<b c</d e<!f g<?h",
    "<\u{301}b <\u{200d}i <\u{1F600}s",
];

/// A formatted body whose entities become markup once read.
const HTML: &str = "<p>&lt;script&gt;alert(1)&lt;/script&gt; <b>&lt;b&gt;</b> &#60;i&#62; \
    <code>&lt;/div&gt;</code></p><blockquote>&lt;!-- x --&gt;</blockquote>\
    <pre><code>&lt;?php echo 1; ?&gt;\n&lt;/pre&gt;</code></pre>\
    <ul><li>&lt;li&gt;</li></ul><a href=\"https://example.org\">&lt;a&gt;</a>";

const SENDER: &str = "<b>mallory</b>";
/// The message that starts a thread.
const THREAD_ROOT: usize = 4;

fn message(index: usize, body: &str) -> Message {
    Message {
        id: format!("m{index}"),
        item: Some(ItemRef::Event(format!("$m{index}:example.org"))),
        state: SendState::Sent,
        sender: SENDER.into(),
        sender_id: Some("@mallory:example.org".into()),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        pinned: true,
        ..Message::default()
    }
}

/// The demo, its open room full of markup, and the room list showing previews of it.
fn markup_app() -> App {
    let mut app = App::demo();
    app.room_previews = true;
    for (index, room) in app.rooms.iter_mut().enumerate() {
        room.preview = Some(format!("{SENDER}: {}", MARKUP[index % MARKUP.len()]));
    }
    let mut messages = vec![
        Message {
            reactions: vec![
                Reaction {
                    key: "<i>".into(),
                    count: 2,
                    own: false,
                    failed: false,
                },
                Reaction {
                    key: "&lt;".into(),
                    count: 1,
                    own: true,
                    failed: false,
                },
            ],
            ..message(0, &MARKUP.join("\n"))
        },
        Message {
            html: Some(HTML.into()),
            ..message(1, "<script>alert(1)</script> as plain text")
        },
        Message {
            reply_to: Some((SENDER.into(), MARKUP[0].into())),
            reply_sender: Some("@mallory:example.org".into()),
            ..message(2, "</div> an answer <!-- -->")
        },
        Message {
            file: Some(Attachment {
                key: "mxc://example.org/file".into(),
                name: "<img src=x onerror=alert(1)>.txt".into(),
                size: Some(1234),
                kind: MediaKind::File,
                source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                    "mxc://example.org/file".into(),
                )),
                audio: None,
            }),
            ..message(3, "<img src=x onerror=alert(1)>.txt")
        },
        Message {
            thread: ThreadSummary::of(
                MARKUP
                    .iter()
                    .enumerate()
                    .map(|(index, body)| message(100 + index, body))
                    .collect(),
            ),
            ..message(THREAD_ROOT, "<!-- a thread --> <?start?>")
        },
    ];
    messages.extend(
        MARKUP
            .iter()
            .enumerate()
            .map(|(index, body)| message(5 + index, body)),
    );
    let room = &mut app.rooms[0];
    room.typing = None;
    room.messages = messages;
    app
}

fn key(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn select(app: &mut App, index: usize) {
    app.timeline.selected = Some(index);
    app.timeline.reveal_selected = true;
}

/// Draws `app` at a few sizes, wide to phone-narrow, and checks every cell; the markup
/// must have reached the screen.
fn draw_and_check(app: &mut App, scene: &str) {
    let mut seen = 0;
    for (width, height) in [(120, 40), (80, 24), (46, 30)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
        seen += check(
            terminal.backend().buffer(),
            &format!("{scene} at {width}x{height}"),
        );
    }
    assert!(seen > 0, "{scene}: no markup on the screen");
}

/// Checks every cell of `buffer`: never the start of markup, at most one grapheme.
/// Returns how many cells held a `<`.
fn check(buffer: &Buffer, scene: &str) -> usize {
    let mut seen = 0;
    for y in buffer.area.top()..buffer.area.bottom() {
        for x in buffer.area.left()..buffer.area.right() {
            let symbol = buffer[(x, y)].symbol();
            let bytes = symbol.as_bytes();
            for (at, byte) in bytes.iter().enumerate() {
                if *byte != b'<' {
                    continue;
                }
                seen += 1;
                let next = bytes.get(at + 1).copied().unwrap_or(b' ');
                assert!(
                    !(next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?')),
                    "{scene}: the cell at {x},{y} starts markup: {symbol:?}"
                );
            }
            assert!(
                symbol.graphemes(true).count() <= 1,
                "{scene}: the cell at {x},{y} holds {symbol:?}"
            );
        }
    }
    seen
}

/// The check finds what it looks for.
#[test]
#[should_panic(expected = "starts markup")]
fn the_check_finds_the_start_of_markup() {
    let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
    buffer[(1, 0)].set_symbol("</");
    check(&buffer, "a cell made up");
}

#[test]
#[should_panic(expected = "holds")]
fn the_check_finds_two_graphemes() {
    let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
    buffer[(0, 0)].set_symbol("ab");
    check(&buffer, "a cell made up");
}

#[test]
fn the_timeline_and_the_room_list() {
    let mut app = markup_app();
    draw_and_check(&mut app, "the timeline");
    // Selected, a message shows all of itself (and its reply's quote).
    select(&mut app, 2);
    draw_and_check(&mut app, "a selected reply");
    select(&mut app, 1);
    draw_and_check(&mut app, "a selected formatted message");
    // The composer holds markup too, as typed.
    app.composer.set_text("<script>&lt;b&gt;</script>");
    draw_and_check(&mut app, "the composer");
}

#[test]
fn a_thread_and_the_threads_list() {
    let mut app = markup_app();
    app.perform(Action::OpenThreads);
    assert!(matches!(app.modal, Some(Modal::Threads(_))));
    draw_and_check(&mut app, "the threads list");
    key(&mut app, KeyCode::Esc);

    select(&mut app, THREAD_ROOT);
    app.perform(Action::OpenThread);
    assert!(app.thread_open(), "the thread did not open");
    draw_and_check(&mut app, "a thread");
}

#[test]
fn search_in_the_room_and_everywhere() {
    let mut app = markup_app();
    app.perform(Action::Search);
    for c in "<b".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    draw_and_check(&mut app, "search in the room");

    let mut app = markup_app();
    app.perform(Action::SearchEverywhere);
    let Some(Modal::GlobalSearch(search)) = &mut app.modal else {
        panic!("search everywhere did not open");
    };
    search.query.set("<script");
    search.active_query = "<script".into();
    search.hits = MARKUP
        .iter()
        .enumerate()
        .map(|(index, snippet)| SearchHit {
            room_id: "!ops:example.org".into(),
            event_id: format!("$h{index}:example.org"),
            thread_root: None,
            room_name: "<b>ops</b> &amp; <!-- releases -->".into(),
            sender: SENDER.into(),
            date: "Today".into(),
            snippet: (*snippet).into(),
        })
        .collect();
    search.selected = 0;
    draw_and_check(&mut app, "search everywhere");
}

#[test]
fn pinned_and_saved_messages() {
    let mut app = markup_app();
    app.perform(Action::OpenPinned);
    assert!(matches!(app.modal, Some(Modal::Pinned(_))));
    draw_and_check(&mut app, "the pinned messages");
    key(&mut app, KeyCode::Esc);

    for index in [0, 1, 2, 5, 8] {
        select(&mut app, index);
        app.perform(Action::SaveForLater);
    }
    app.perform(Action::OpenSaved);
    assert!(matches!(app.modal, Some(Modal::Saved(_))));
    draw_and_check(&mut app, "the saved messages");
}

#[test]
fn message_details_and_the_source() {
    for index in [0, 1, 2] {
        let mut app = markup_app();
        select(&mut app, index);
        app.perform(Action::MessageDetails);
        let Some(Modal::Details(details)) = &mut app.modal else {
            panic!("the details did not open");
        };
        let event = serde_json::json!({
            "type": "m.room.message",
            "sender": "@mallory:example.org",
            "content": {
                "msgtype": "m.text",
                "body": MARKUP.join("\n"),
                "format": "org.matrix.custom.html",
                "formatted_body": HTML,
            },
        });
        details.set_source(Ok(Box::new(EventSource {
            kind: SourceKind::Plain,
            json: crate::text::sanitize(&serde_json::to_string_pretty(&event).unwrap()),
            edit_json: Some(crate::text::sanitize(
                &serde_json::to_string_pretty(&serde_json::json!({ "body": MARKUP[2] })).unwrap(),
            )),
            edited_at: None,
            cut: false,
        })));
        assert!(matches!(details.source, SourceState::Ready(_)));
        draw_and_check(&mut app, "the message details");
        key(&mut app, KeyCode::Tab);
        assert!(matches!(
            &app.modal,
            Some(Modal::Details(details)) if details.view == DetailsView::Source
        ));
        draw_and_check(&mut app, "the message's source");
        // Further down the source.
        key(&mut app, KeyCode::PageDown);
        draw_and_check(&mut app, "the message's source, further down");
    }
}
