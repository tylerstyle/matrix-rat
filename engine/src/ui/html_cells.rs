//! In the browser, ratzilla as published writes each cell of the grid with `innerHTML`, our
//! copy with text (`docs/developers/WEB-PHASE-2.md` §2). Either is safe while a cell holds one
//! grapheme at most and never the start of markup: `<` followed by an ASCII letter, `/`,
//! `!` or `?`. These tests draw messages full of markup on every screen that shows message
//! text and look at every cell.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_segmentation::UnicodeSegmentation;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::config::LinkPreviews;
use crate::details::{DetailsView, SourceState};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{
    DirectoryPage, EmoteCatalog, EmotePack, EventSource, MatrixCmd, MatrixEvent, MatrixHandle,
    PublicRoom, SearchHit, SourceKind, StickerItem, UserMatch, UserProfile, UserSharedRoom,
};
use crate::menu::{Anchor, Menu, Target};
use crate::modal::Modal;
use crate::model::{
    Attachment, DeletedBy, Deletion, ItemRef, MediaKind, Message, MsgKind, PollAnswer, PollInfo,
    Reaction, ReadBy, Reader, Room, RoomKind, SendState, ThreadSummary,
};
use crate::previews::Raw;
use crate::ui::hit::HitId;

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
    <pre><code class=\"language-xml\">&lt;b&gt;second&lt;/b&gt;</code></pre>\
    <ul><li>&lt;li&gt;</li></ul><a href=\"https://example.org\">&lt;a&gt;</a>";

const SENDER: &str = "<b>mallory</b>";
/// The message that starts a thread.
const THREAD_ROOT: usize = 4;
/// After the markup's own messages: a topic change, an emote, a deletion with a
/// reason, someone's poll, an own poll, an own message and a link.
const SYSTEM: usize = 5 + MARKUP.len();
const EMOTE: usize = SYSTEM + 1;
const DELETED: usize = SYSTEM + 2;
const POLL: usize = SYSTEM + 3;
const OWN_POLL: usize = SYSTEM + 4;
const OWN: usize = SYSTEM + 5;
const LINK: usize = SYSTEM + 6;
const LINK_ADDRESS: &str = "https://example.org/page";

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
                mime: None,
                gif_loop: false,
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
    let poll = |own: bool| PollInfo {
        question: "<b>which</b> <!-- tag --> is it?".into(),
        disclosed: true,
        max_selections: 1,
        answers: ["<script>", "</div> &lt;i&gt;", "<?php ?>", "<!x"]
            .iter()
            .enumerate()
            .map(|(index, text)| PollAnswer {
                id: format!("a{index}"),
                text: (*text).into(),
                votes: 1,
                own: false,
            })
            .collect(),
        total_voters: 4,
        ended: false,
        editable: own,
    };
    messages.extend([
        Message {
            kind: MsgKind::System,
            ..message(
                SYSTEM,
                "<b>mallory</b> changed the topic to <script>alert(1)</script>",
            )
        },
        Message {
            kind: MsgKind::Emote,
            ..message(EMOTE, "<i>waves</i> &lt;b&gt;")
        },
        Message {
            kind: MsgKind::Redacted,
            deleted: Some(Deletion {
                reason: Some("<script>spam</script> &amp; </p>".into()),
                by: DeletedBy::Other {
                    user_id: "@mod:example.org".into(),
                    name: "<i>mod</i>".into(),
                },
            }),
            ..message(DELETED, "")
        },
        Message {
            poll: Some(poll(false)),
            ..message(POLL, "<b>which</b> <!-- tag --> is it?")
        },
        Message {
            own: true,
            poll: Some(poll(true)),
            ..message(OWN_POLL, "<b>which</b> <!-- tag --> is it?")
        },
        Message {
            own: true,
            ..message(OWN, "<b>mine</b> </p> <!x <?y")
        },
        message(LINK, &format!("<a> link: {LINK_ADDRESS}")),
    ]);
    let room = &mut app.rooms[0];
    room.typing = Some(format!("{SENDER}, <i>eve</i>"));
    room.messages = messages;
    app
}

/// [`markup_app`] with a worker to talk to (one that never answers): what only an
/// account offers, reporting and link previews.
fn connected_app() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
    let mut app = markup_app();
    let (handle, commands) = MatrixHandle::for_test();
    app.connect_for_test(handle);
    (app, commands)
}

/// Opens the selected message's menu and runs the entry that starts with `label`.
fn choose(app: &mut App, label: &str) {
    app.focus = Pane::Timeline;
    app.perform(Action::ContextMenu);
    let Some(Modal::Menu(menu)) = &mut app.modal else {
        panic!("the message's menu did not open");
    };
    let index = menu
        .items
        .iter()
        .position(|item| item.label.starts_with(label))
        .unwrap_or_else(|| panic!("{label:?} is not in the menu"));
    menu.select(index);
    key(app, KeyCode::Enter);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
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
        let buffer = terminal.backend().buffer();
        let at = format!("{scene} at {width}x{height}");
        seen += check(buffer, &at);
        // A popup (or the completions) must show markup of its own: the messages
        // behind it do not count.
        let overlay = app.hits.last_rect_of(HitId::Overlay);
        if app.modal.is_some() {
            assert!(
                overlay.is_some(),
                "{at}: a popup is open but none was drawn"
            );
        }
        if let Some(rect) = overlay {
            let mut inside = Buffer::empty(rect);
            for y in rect.top()..rect.bottom() {
                for x in rect.left()..rect.right() {
                    inside[(x, y)] = buffer[(x, y)].clone();
                }
            }
            assert!(
                check(&inside, &at) > 0,
                "{at}: no markup in the popup:\n{}",
                terminal.backend()
            );
        }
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
#[should_panic(expected = "no markup in the popup")]
fn the_check_wants_markup_in_the_popup_itself() {
    // Only words of the app's own, over a timeline full of markup.
    let mut app = markup_app();
    let target = Target::Room {
        id: app.rooms[0].id.clone(),
        kind: app.rooms[0].kind,
    };
    let menu = Menu::new(target, "", crate::menu::link_items(), Anchor::at(0, 0));
    app.modal = Some(Modal::Menu(menu.expect("a menu")));
    draw_and_check(&mut app, "a menu of plain words");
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
    search.place.selected = 0;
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
            reactions: Vec::new(),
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

#[test]
fn polls_the_menu_deleting_replying_editing_and_forwarding() {
    let mut app = markup_app();
    select(&mut app, POLL);
    choose(&mut app, "Vote in poll");
    assert!(matches!(app.modal, Some(Modal::PollVote(_))));
    draw_and_check(&mut app, "voting in a poll");

    let mut app = markup_app();
    select(&mut app, OWN_POLL);
    app.perform(Action::Edit);
    assert!(matches!(app.modal, Some(Modal::PollForm(_))));
    draw_and_check(&mut app, "editing a poll");

    // A message's own menu shows nothing of others (it has no title). These menus do:
    // who read it, which of its code blocks to copy, and a room's menu.
    let mut app = markup_app();
    app.rooms[0].messages[0].read_by = ReadBy {
        readers: vec![
            Reader {
                name: SENDER.into(),
                time: "<i>12:00</i>".into(),
                ..Reader::default()
            },
            Reader {
                name: "</div> &lt;eve&gt;".into(),
                ..Reader::default()
            },
        ],
        total: 5,
    };
    select(&mut app, 0);
    choose(&mut app, "Read by");
    assert!(matches!(&app.modal, Some(Modal::Menu(menu)) if menu.title == "Read by"));
    draw_and_check(&mut app, "who read a message");

    let mut app = markup_app();
    select(&mut app, 1);
    app.perform(Action::CopyCode);
    assert!(
        matches!(&app.modal, Some(Modal::Menu(menu)) if menu.title == "Copy which code block?")
    );
    draw_and_check(&mut app, "choosing a code block");

    let mut app = markup_app();
    let index = add_markup_room(&mut app);
    app.sidebar.cursor = app
        .visible_rooms()
        .iter()
        .position(|&room| room == index)
        .expect("the room is listed");
    app.focus = Pane::Sidebar;
    app.perform(Action::ContextMenu);
    assert!(matches!(&app.modal, Some(Modal::Menu(menu)) if menu.title == ROOM_NAME));
    draw_and_check(&mut app, "a room's menu");

    let mut app = markup_app();
    select(&mut app, OWN);
    app.perform(Action::DeleteWithReason);
    assert!(matches!(app.modal, Some(Modal::ReasonConfirm(_))));
    type_text(&mut app, "<b>why</b> &lt;");
    draw_and_check(&mut app, "deleting with a reason");

    let mut app = markup_app();
    select(&mut app, 0);
    app.perform(Action::Reply);
    draw_and_check(&mut app, "replying");

    let mut app = markup_app();
    select(&mut app, OWN);
    app.perform(Action::Edit);
    assert_eq!(app.composer.text(), "<b>mine</b> </p> <!x <?y");
    draw_and_check(&mut app, "editing");

    let mut app = markup_app();
    select(&mut app, 0);
    app.perform(Action::ForwardMessage);
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    draw_and_check(&mut app, "forwarding");
}

#[test]
fn room_info_with_its_topic_and_members() {
    let mut app = markup_app();
    app.perform(Action::RoomInfo);
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        panic!("the room info did not open");
    };
    let details = info.details.as_mut().expect("the demo's details");
    details.topic = format!("{} {}", MARKUP[0], MARKUP[3]);
    draw_and_check(&mut app, "the room info");
}

#[test]
fn reporting_a_link_preview_and_a_toast() {
    let (mut app, _commands) = connected_app();
    select(&mut app, 0);
    choose(&mut app, "Report");
    assert!(matches!(app.modal, Some(Modal::Report(_))));
    type_text(&mut app, "<script>spam</script> &lt;");
    draw_and_check(&mut app, "reporting a message");

    // The link's preview: what the linked page says of itself.
    let (mut app, _commands) = connected_app();
    app.link_previews = LinkPreviews::All;
    select(&mut app, LINK);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    let asked = app.previews.take_requests();
    assert_eq!(asked, vec![LINK_ADDRESS.to_owned()]);
    app.previews.on_loaded(
        LINK_ADDRESS,
        Some(Raw {
            title: Some("<title>preview-title</title>".into()),
            site: Some("<b>site</b>".into()),
            description: Some(MARKUP.join(" ")),
        }),
    );
    terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    assert!(
        format!("{}", terminal.backend()).contains("preview-title"),
        "the preview is not drawn"
    );
    draw_and_check(&mut app, "a link preview");

    // A toast that names the file being saved.
    let (mut app, _commands) = connected_app();
    select(&mut app, 3);
    app.perform(Action::Save);
    draw_and_check(&mut app, "saving a file");
}

/// A room's name, alias and topic: whoever may rename the room writes them, and the
/// name shows on almost every screen.
const ROOM_NAME: &str = "<b>ops</b> <!-- & --> </div><?x";

/// Adds a room named in markup, with news, to the room list (the demo's rooms keep
/// their names). Returns where it is.
fn add_markup_room(app: &mut App) -> usize {
    let mut room = Room::new("!markup:example.org", ROOM_NAME, RoomKind::Room);
    room.alias = Some("#<i>ops</i>:example.org".into());
    room.unread = 3;
    room.mention = true;
    room.preview = Some(format!("{SENDER}: {}", MARKUP[0]));
    room.messages = app.rooms[0].messages.clone();
    app.rooms.push(room);
    app.rooms.len() - 1
}

/// The screen as text, drawn once at `width` x `height`.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| super::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

#[test]
fn a_room_named_in_markup() {
    // In the room list, and as a tile in the rooms bar of a narrow window.
    let mut app = markup_app();
    add_markup_room(&mut app);
    assert!(
        screen(&mut app, 120, 40).contains("<b>ops</b>"),
        "the room list does not show the room"
    );
    app.focus = Pane::Composer;
    let narrow = screen(&mut app, 46, 30);
    assert!(
        narrow
            .lines()
            .next()
            .is_some_and(|bar| bar.contains("Rooms")),
        "no rooms bar in the narrow window:\n{narrow}"
    );
    draw_and_check(
        &mut app,
        "a room named in markup, in the room list and the rooms bar",
    );

    // Open: the chat's title bar, and the name, address and topic in its room info.
    let mut app = markup_app();
    app.active = add_markup_room(&mut app);
    assert!(
        screen(&mut app, 120, 40).contains("<b>ops</b>"),
        "the chat's title does not name the room"
    );
    draw_and_check(&mut app, "the open room's title");
    app.perform(Action::RoomInfo);
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        panic!("the room info did not open");
    };
    let details = info.details.as_mut().expect("the demo's details");
    assert_eq!(details.name, ROOM_NAME);
    details.alias = Some("#<i>ops</i>:example.org".into());
    details.topic = format!("{} {}", MARKUP[2], MARKUP[4]);
    let shown = screen(&mut app, 120, 40);
    assert!(
        shown.contains("<b>ops</b>") && shown.contains("#<i>ops</i>"),
        "the room info does not show the name and the address:\n{shown}"
    );
    draw_and_check(&mut app, "the room info of a room named in markup");
}

#[test]
fn a_person_and_their_rooms() {
    // Old user IDs may hold any printable ASCII but ':'.
    const USER_ID: &str = "@<b>mallory</b>:example.org";
    let (mut app, _commands) = connected_app();
    add_markup_room(&mut app);
    app.rooms[0].messages[0].sender_id = Some(USER_ID.into());
    select(&mut app, 0);
    app.perform(Action::UserInfo);
    let Some(Modal::UserInfo(popup)) = &app.modal else {
        panic!("the user info did not open");
    };
    assert_eq!(popup.user_id, USER_ID);
    let request = popup.request;
    app.on_matrix(MatrixEvent::UserProfile {
        request,
        result: Ok(Box::new(UserProfile {
            user_id: USER_ID.into(),
            display_name: Some(SENDER.into()),
            shared_rooms: vec![
                UserSharedRoom {
                    room_id: "!markup:example.org".into(),
                    name: ROOM_NAME.into(),
                    direct: false,
                    invited: false,
                },
                UserSharedRoom {
                    room_id: "!dm:example.org".into(),
                    name: "<i>just us</i> &amp;".into(),
                    direct: true,
                    invited: false,
                },
            ],
            room_name: Some(ROOM_NAME.into()),
            ..UserProfile::default()
        })),
    });
    let shown = screen(&mut app, 120, 40);
    assert!(
        shown.contains(USER_ID) && shown.contains("<i>just us</i>"),
        "the user ID or the shared rooms are not shown:\n{shown}"
    );
    draw_and_check(&mut app, "a person's info");
}

#[test]
fn completing_names_of_people_and_rooms() {
    let mut app = markup_app();
    add_markup_room(&mut app);
    app.focus = Pane::Composer;
    type_text(&mut app, "@");
    draw_and_check(&mut app, "completing a person's name");
    // Not a popup: that the completions were drawn at all is checked here.
    assert!(app.hits.last_rect_of(HitId::Overlay).is_some());

    let mut app = markup_app();
    add_markup_room(&mut app);
    app.focus = Pane::Composer;
    type_text(&mut app, "#");
    draw_and_check(&mut app, "completing a room's name");
    assert!(app.hits.last_rect_of(HitId::Overlay).is_some());
}

#[test]
fn the_room_directory_and_people_found() {
    // A new chat: the people the server finds.
    let (mut app, _commands) = connected_app();
    app.perform(Action::NewRoom);
    key(&mut app, KeyCode::Char('2'));
    type_text(&mut app, "mal");
    let Some(Modal::New(popup)) = &app.modal else {
        panic!("the new chat form did not open");
    };
    let generation = popup.user_search_gen.expect("a search for people");
    app.on_matrix(MatrixEvent::UserSearchResults {
        generation,
        results: vec![
            UserMatch {
                user_id: "@<b>mallory</b>:example.org".into(),
                display_name: Some(SENDER.into()),
                avatar: None,
            },
            UserMatch {
                user_id: "@eve:example.org".into(),
                display_name: Some("<script>eve</script> &lt;".into()),
                avatar: None,
            },
        ],
        more: false,
    });
    draw_and_check(&mut app, "people found");

    // The room directory: names, addresses and topics of public rooms.
    let (mut app, _commands) = connected_app();
    app.perform(Action::NewRoom);
    key(&mut app, KeyCode::Char('1'));
    key(&mut app, KeyCode::Enter);
    let Some(Modal::New(popup)) = &app.modal else {
        panic!("the room directory did not open");
    };
    let generation = popup.dir_search_gen.expect("a directory search");
    app.on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
        generation,
        append: false,
        rooms: MARKUP
            .iter()
            .enumerate()
            .map(|(index, topic)| PublicRoom {
                room_id: format!("!public{index}:example.org"),
                name: Some(format!("{ROOM_NAME} {index}")),
                alias: Some(format!("#<i>public</i>{index}:example.org")),
                topic: Some((*topic).into()),
                avatar: None,
                joined_members: 3,
                world_readable: true,
                knock: false,
                joined: false,
            })
            .collect(),
        has_more: false,
    }));
    draw_and_check(&mut app, "the room directory");
}

#[test]
fn the_sticker_picker() {
    let (mut app, _commands) = connected_app();
    app.perform(Action::OpenStickers);
    assert!(matches!(app.modal, Some(Modal::Stickers(_))));
    let room_id = app.rooms[app.active].id.clone();
    let sticker = |code: &str, name: &str, pack: &str| StickerItem {
        shortcode: code.into(),
        name: name.into(),
        url: format!("mxc://example.org/{code}"),
        pack_name: pack.into(),
        dimensions: Some((128, 96)),
        size: Some(4096),
        mime: Some("image/png".into()),
    };
    app.on_matrix(MatrixEvent::EmotePacks {
        room_id: Some(room_id),
        catalog: EmoteCatalog {
            packs: vec![EmotePack {
                id: "room".into(),
                name: "<b>pack</b>".into(),
                emojis: Vec::new(),
                stickers: vec![
                    sticker("rat", "<script>rat</script>", "<b>pack</b>"),
                    sticker("sad", "</div> &lt;sad&gt;", "<b>pack</b>"),
                    sticker("happy", "<!-- happy -->", "<?pack?>"),
                ],
                ..EmotePack::default()
            }],
        },
    });
    let Some(Modal::Stickers(picker)) = &app.modal else {
        panic!("the sticker picker closed");
    };
    assert_eq!(picker.filtered.len(), 3);
    draw_and_check(&mut app, "the sticker picker");
}

#[test]
fn a_half_block_picture_and_its_viewer() {
    use crate::images::halfblocks::HalfblockGrid;
    use crate::images::testing::decoded;
    use crate::model::{ImageInfo, ImageSource, MediaRef};
    use crate::platform::Platform;
    use image::{DynamicImage, Rgba, RgbaImage};
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::MediaSource;

    let mut app = markup_app();
    app.set_platform(Platform::Browser);

    let key = "mxc://example.org/markup-pic";
    let info = ImageInfo {
        key: key.to_owned(),
        source: ImageSource::Matrix(Box::new(MediaRef {
            full: MediaSource::Plain(OwnedMxcUri::from(key)),
            thumbnail: None,
        })),
        name: "<script>pic</script>.png".to_owned(),
        caption: Some("<b>caption</b> <!-- comment --> <?pi?>".to_owned()),
        dimensions: Some((160, 100)),
        size: Some(4096),
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    };
    let mut pic_msg = message(200, "🖼  <script>pic</script>.png");
    pic_msg.image = Some(info.clone());
    app.rooms[0].messages.push(pic_msg);
    let pic_index = app.rooms[0].messages.len() - 1;
    select(&mut app, pic_index);

    // Draw placeholder first (name contains markup), then deliver decoded pixels and draw
    // the rendered half-block picture in the timeline.
    draw_and_check(&mut app, "half-block picture placeholder");
    app.images.on_loaded(key, false, Ok(decoded(160, 100)));
    draw_and_check(&mut app, "half-block picture in timeline");

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    let halfblocks = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| matches!(cell.symbol(), "▀" | "▄"))
        .count();
    assert!(
        halfblocks > 0,
        "expected rendered half-block cells in the timeline"
    );

    // Open the full-window picture viewer and verify every cell (title has markup,
    // interior holds half-block cells).
    app.images.open_viewer(&info);
    app.images.on_loaded(key, true, Ok(decoded(480, 300)));
    draw_and_check(&mut app, "half-block picture viewer");
    terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    let viewer_halfblocks = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| matches!(cell.symbol(), "▀" | "▄"))
        .count();
    assert!(
        viewer_halfblocks > halfblocks,
        "expected larger half-block picture in viewer ({viewer_halfblocks} vs {halfblocks})"
    );

    // Also verify our pure browser HalfblockGrid renderer directly with opaque,
    // transparent, top-only, and bottom-only pixels, including vertical cropping.
    let mut rgba = RgbaImage::new(8, 8);
    for y in 0..8u32 {
        for x in 0..8u32 {
            let alpha = if (x + y) % 3 == 0 { 0 } else { 255 };
            rgba.put_pixel(x, y, Rgba([(x * 30) as u8, (y * 30) as u8, 180, alpha]));
        }
    }
    let grid = HalfblockGrid::encode(&DynamicImage::ImageRgba8(rgba), (8, 4)).unwrap();
    for skip in [0u16, 1, 2] {
        let area = Rect::new(0, 0, 8, 4 - skip);
        let mut buf = Buffer::empty(area);
        grid.render(area, skip, &mut buf, &app.theme);
        assert_eq!(check(&buf, "pure HalfblockGrid"), 0);
        assert!(
            buf.content()
                .iter()
                .any(|cell| matches!(cell.symbol(), "▀" | "▄")),
            "expected half-block glyphs from HalfblockGrid at skip={skip}"
        );
    }
}
