use ratatui::Terminal;
use ratatui::backend::{Backend, TestBackend};
use ratatui::style::{Color, Stylize};
use ratatui::text::Span;

use super::*;
use crate::action::Action;
use crate::images::testing::{decoded, kitty, remote_image};
use crate::images::{Graphics, ImageStore};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::model::{Attachment, MediaKind, Reaction, SendState};
use crate::platform::Platform;
use crate::shell::terminal::backend::TermBackend;
use crate::ui::hit::HitId;

const FAMILY: &str = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
const BLOB: &str = "mxc://example.org/blob";
const PARTY: &str = "mxc://example.org/party";

fn said(sender: &str, body: &str) -> Message {
    Message {
        id: format!("{sender}: {body}"),
        sender: sender.into(),
        sender_id: Some(format!("@{sender}:example.org")),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    }
}

/// A custom emoji as a client sends it.
fn custom(url: &str) -> String {
    format!("<img data-mx-emoticon src=\"{url}\" alt=\":e:\">")
}

fn formatted(body: &str, html: &str) -> Message {
    Message {
        html: Some(html.into()),
        ..said("alice", body)
    }
}

/// The block of a message in 80 columns, its custom emoji with their pictures or not.
fn block(message: &Message, pictures: bool, support: Support) -> Option<Block> {
    let mut rich = Rich::of(message.html.as_deref(), &message.body);
    for emote in &mut rich.emotes {
        emote.picture = pictures;
    }
    Block::of(message, &rich, support, 80)
}

/// Rows and emoji of a message's block.
fn size(message: &Message) -> Option<(u16, usize)> {
    block(message, true, Support::all()).map(|block| (block.rows(), block.emoji.len()))
}

#[test]
fn a_message_of_one_to_five_emoji_and_nothing_else_is_drawn_big() {
    let table: &[(&str, Option<(u16, usize)>)] = &[
        // One or two are the largest.
        ("🎉", Some((3, 1))),
        ("🎉🎉", Some((3, 2))),
        ("🎉🎉🎉", Some((2, 3))),
        ("🎉🎉🎉🎉", Some((2, 4))),
        ("🎉🎉🎉🎉🎉", Some((2, 5))),
        ("🎉🎉🎉🎉🎉🎉", None),
        // Spaces between and around them do not count.
        (" 🎉  🎉 ", Some((3, 2))),
        ("🎉\u{3000}🎉\u{a0}🎉", Some((2, 3))),
        ("🎉 🎉 🎉 🎉 🎉 🎉", None),
        // One each: a family, a flag, a keycap, a skin tone, a joined one.
        (FAMILY, Some((3, 1))),
        ("🇩🇪", Some((3, 1))),
        ("🇩🇪🇫🇷", Some((3, 2))),
        (
            "🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
            Some((3, 1)),
        ),
        ("1\u{fe0f}\u{20e3}", Some((3, 1))),
        ("👍🏽", Some((3, 1))),
        ("👍👍🏻👍🏽👍🏿", Some((2, 4))),
        ("🧛\u{200d}♂\u{fe0f}💋🦄", Some((2, 3))),
        // Written as an emoji, or with nothing said; not where text is asked for.
        ("❤\u{fe0f}", Some((3, 1))),
        ("❤", Some((3, 1))),
        ("❤\u{fe0e}", None),
        ("🎉❤\u{fe0e}", None),
        // Anything else beside them.
        ("🎉!", None),
        ("nice 🎉", None),
        ("🎉 :)", None),
        ("1", None),
        ("123", None),
        ("#", None),
        ("🇩", None),
        ("\u{200d}", None),
        ("\u{fe0f}", None),
        ("", None),
        ("   ", None),
        // Two lines.
        ("🎉\n🎉", None),
        ("🎉\n\n", None),
    ];
    for (body, wanted) in table {
        assert_eq!(size(&said("alice", body)), *wanted, "{body:?}");
    }
}

#[test]
fn only_plain_text_messages_are_drawn_big() {
    let party = || said("alice", "🎉");
    for kind in [
        MsgKind::Emote,
        MsgKind::Notice,
        MsgKind::System,
        MsgKind::Redacted,
        MsgKind::Undecryptable,
        MsgKind::ReadMarker,
    ] {
        let message = Message { kind, ..party() };
        assert_eq!(size(&message), None, "{kind:?}");
    }
    // The caption of a picture or a file.
    let picture = Message {
        image: Some(remote_image("mxc://example.org/cat", None)),
        ..party()
    };
    assert_eq!(size(&picture), None);
    let file = Message {
        file: Some(Attachment {
            key: "mxc://example.org/file".into(),
            name: "🎉".into(),
            size: None,
            kind: MediaKind::File,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                "mxc://example.org/file".into(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        }),
        ..party()
    };
    assert_eq!(size(&file), None);
}

#[test]
fn formatting_links_mentions_and_spoilers_are_left_as_they_are() {
    let html = |html: &str| size(&formatted("🎉", html));
    // What some clients put around every message is no formatting.
    assert_eq!(html("🎉"), Some((3, 1)));
    assert_eq!(html("<p>🎉</p>"), Some((3, 1)));
    for other in [
        "<b>🎉</b>",
        "<em>🎉</em>",
        "<del>🎉</del>",
        "<code>🎉</code>",
        "<span data-mx-color=\"#ff0000\">🎉</span>",
        "<span data-mx-spoiler>🎉</span>",
        "<a href=\"https://example.org\">🎉</a>",
        "<a href=\"https://matrix.to/#/@bob:example.org\">🎉</a>",
        "🎉<a href=\"https://example.org\">🎉</a>",
        "<h1>🎉</h1>",
        "<ul><li>🎉</li></ul>",
        "<blockquote>🎉</blockquote>",
        "<pre><code>🎉</code></pre>",
        "<table><tr><td>🎉</td></tr></table>",
        "🎉<br>🎉",
        "<p>🎉</p><p>🎉</p>",
        "🎉 <b>and</b>",
    ] {
        assert_eq!(html(other), None, "{other}");
    }
    // A link as text is no emoji.
    assert_eq!(size(&said("alice", "https://example.org/🎉")), None);
}

#[test]
fn a_custom_emoji_counts_as_one_where_its_picture_is_shown() {
    let (blob, party) = (custom(BLOB), custom(PARTY));
    let one = formatted(":e:", &blob);
    let mixed = formatted(":e: 🎉 :e:", &format!("{blob} 🎉 {party}"));
    let six = formatted(":e:", &blob.repeat(6));
    let beside = formatted(":e: hi", &format!("{blob} hi"));
    let bold = formatted(":e:", &format!("<b>{blob}</b>"));
    let rows = |message: &Message, pictures, support| {
        block(message, pictures, support).map(|block| (block.rows(), block.emoji.len()))
    };
    for (message, wanted) in [
        (&one, Some((3, 1))),
        (&mixed, Some((2, 3))),
        (&six, None),
        (&beside, None),
        (&bold, None),
    ] {
        assert_eq!(rows(message, true, Support::all()), wanted);
        // Its name is shown instead.
        assert_eq!(rows(message, false, Support::all()), None);
    }
    // A terminal with pictures that draws no larger text: custom emoji alone.
    assert_eq!(rows(&one, true, Support::pictures_only()), Some((3, 1)));
    assert_eq!(rows(&mixed, true, Support::pictures_only()), None);
    let unicode = said("alice", "🎉");
    assert_eq!(rows(&unicode, true, Support::pictures_only()), None);
    // The setting is off, or nothing can draw them.
    assert_eq!(rows(&one, true, Support::default()), None);
    let off = Support {
        on: false,
        ..Support::all()
    };
    assert_eq!(rows(&unicode, true, off), None);
}

/// However long the text, only its start is looked at.
#[test]
fn a_very_long_text_is_not_looked_at() {
    for body in [
        "🎉".repeat(100_000),
        format!("🎉{}", " ".repeat(MAX_BYTES)),
        // One "character" of joined emoji without end.
        ["🎉"; 10_000].join("\u{200d}"),
        format!("🎉{}", "\u{301}".repeat(100_000)),
    ] {
        assert_eq!(size(&said("alice", &body)), None);
    }
    // Five of the longest there are fit, with spaces.
    let longest = emojis::iter()
        .map(|emoji| emoji.as_str())
        .max_by_key(|emoji| emoji.len())
        .unwrap();
    let five = [longest; 5].join("  ");
    assert!(five.len() <= MAX_BYTES, "{}", five.len());
    assert_eq!(size(&said("alice", &five)), Some((2, 5)));
}

#[test]
fn where_there_is_little_room_they_are_a_step_smaller_and_then_as_ever() {
    let rows = |emoji: usize, room: usize| {
        let message = said("alice", &"🎉".repeat(emoji));
        let rich = Rich::of(None, &message.body);
        Block::of(&message, &rich, Support::all(), room).map(|block| {
            assert!(usize::from(block.cols()) <= room);
            block.rows()
        })
    };
    assert_eq!(
        [rows(1, 6), rows(1, 5), rows(1, 3)],
        [Some(3), Some(2), None]
    );
    assert_eq!(
        [rows(2, 12), rows(2, 11), rows(2, 7)],
        [Some(3), Some(2), None]
    );
    assert_eq!([rows(3, 12), rows(3, 11)], [Some(2), None]);
    assert_eq!(
        [rows(5, 20), rows(5, 19), rows(5, 0)],
        [Some(2), None, None]
    );
}

/// What goes to the terminal is the `emojis` crate's own text, never the sender's.
#[test]
fn nothing_the_sender_wrote_is_sent_between_the_escapes() {
    for emoji in emojis::iter()
        .flat_map(|emoji| std::iter::once(emoji).chain(emoji.skin_tones().into_iter().flatten()))
    {
        assert!(!emoji.as_str().chars().any(char::is_control));
        // The protocol takes no more in one sequence.
        assert!(emoji.as_str().len() < 4096);
    }
    for body in [
        "🎉\x07",
        "🎉\x1b]0;x\x07",
        "\u{1}",
        "🎉\u{202e}",
        "🎉\u{9c}",
    ] {
        let message = said("alice", body);
        if let Some(block) = block(&message, true, Support::all()) {
            assert!(block.emoji == [Emoji::Unicode("🎉")], "{body:?}");
        }
    }
}

// ---------------------------------------------------------------------------------------
// What the terminal shows.

/// A terminal that draws text larger, as kitty does: an emoji over several cells is one
/// thing. What is written to its first row, or over it as another large one, removes all
/// of it and leaves blanks; text for its lower rows would be pushed beside it, which must
/// not come to pass.
#[derive(Clone)]
struct Screen {
    width: usize,
    cells: Vec<Vec<Shown>>,
    at: (usize, usize),
    background: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Shown {
    glyph: Glyph,
    background: String,
}

#[derive(Clone, Debug, PartialEq)]
enum Glyph {
    Symbol(String),
    /// The second column of the wide symbol to the left.
    Tail,
    /// Column and row in a large emoji, and how many it has of each.
    Large {
        emoji: String,
        x: usize,
        y: usize,
        cols: usize,
        rows: usize,
    },
}

impl Screen {
    fn new(width: u16, height: u16) -> Self {
        let blank = Shown {
            glyph: Glyph::Symbol(" ".into()),
            background: String::new(),
        };
        Self {
            width: width.into(),
            cells: vec![vec![blank; width.into()]; height.into()],
            at: (0, 0),
            background: String::new(),
        }
    }

    /// Removes what has the cell at `x`, `y`: blanks are left, in their old colours.
    fn erase(&mut self, x: usize, y: usize) {
        let blank = || Glyph::Symbol(" ".into());
        match self.cells[y][x].glyph.clone() {
            Glyph::Symbol(_) => {
                if let Some(next) = self.cells[y].get_mut(x + 1)
                    && next.glyph == Glyph::Tail
                {
                    next.glyph = blank();
                }
            }
            Glyph::Tail => self.cells[y][x - 1].glyph = blank(),
            Glyph::Large {
                x: dx,
                y: dy,
                cols,
                rows,
                ..
            } => {
                for row in &mut self.cells[y - dy..y - dy + rows] {
                    for cell in &mut row[x - dx..x - dx + cols] {
                        cell.glyph = blank();
                    }
                }
            }
        }
        self.cells[y][x].glyph = blank();
    }

    fn set(&mut self, x: usize, y: usize, glyph: Glyph) {
        self.cells[y][x] = Shown {
            glyph,
            background: self.background.clone(),
        };
    }

    fn print(&mut self, text: &str) {
        for symbol in text.graphemes(true) {
            let (x, y) = self.at;
            let cols = width(symbol);
            assert!(cols == 1 || cols == 2, "{symbol:?} has {cols} columns");
            assert!(
                x + cols <= self.width,
                "{symbol:?} is past the end of row {y}"
            );
            for shown in &self.cells[y][x..x + cols] {
                if let Glyph::Large { y: down, .. } = shown.glyph {
                    assert_eq!(down, 0, "{symbol:?} is written under a large emoji");
                }
            }
            for x in x..x + cols {
                self.erase(x, y);
            }
            self.set(x, y, Glyph::Symbol(symbol.to_owned()));
            if cols == 2 {
                self.set(x + 1, y, Glyph::Tail);
            }
            self.at.0 += cols;
        }
    }

    fn print_large(&mut self, sequence: &str) {
        let (meta, emoji) = sequence.split_once(';').unwrap();
        let value = |key: &str| -> usize {
            meta.split(':')
                .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
                .map_or(1, |value| value.parse().unwrap())
        };
        let (rows, cols) = (value("s"), value("s") * value("w"));
        let (left, top) = self.at;
        assert!(left + cols <= self.width, "past the end of the row");
        assert!(top + rows <= self.cells.len(), "the screen would scroll");
        for y in 0..rows {
            for x in 0..cols {
                self.erase(left + x, top + y);
            }
        }
        for y in 0..rows {
            for x in 0..cols {
                let glyph = Glyph::Large {
                    emoji: emoji.to_owned(),
                    x,
                    y,
                    cols,
                    rows,
                };
                self.set(left + x, top + y, glyph);
            }
        }
        self.at.0 += cols;
    }

    fn colours(&mut self, numbers: &str) {
        let mut numbers = numbers.split(';');
        while let Some(number) = numbers.next() {
            match number {
                "" | "0" | "49" => self.background.clear(),
                "38" | "48" | "58" => {
                    let count = match numbers.next() {
                        Some("5") => 1,
                        Some("2") => 3,
                        other => panic!("unexpected colour {other:?}"),
                    };
                    let colour: Vec<&str> = numbers.by_ref().take(count).collect();
                    if number == "48" {
                        self.background = colour.join(",");
                    }
                }
                _ => {}
            }
        }
    }

    /// Takes what the backend wrote.
    fn take(&mut self, bytes: &[u8]) {
        let mut rest = std::str::from_utf8(bytes).unwrap();
        while let Some(escape) = rest.find('\x1b') {
            self.print(&rest[..escape]);
            rest = &rest[escape..];
            if let Some(large) = rest.strip_prefix("\x1b]66;") {
                let (sequence, after) = large.split_once('\x07').unwrap();
                self.print_large(sequence);
                rest = after;
                continue;
            }
            let sequence = rest.strip_prefix("\x1b[").unwrap();
            let end = sequence.find(|c: char| c.is_ascii_alphabetic()).unwrap();
            match &sequence[end..=end] {
                "H" => {
                    let (row, column) = sequence[..end].split_once(';').unwrap();
                    self.at = (
                        column.parse::<usize>().unwrap() - 1,
                        row.parse::<usize>().unwrap() - 1,
                    );
                }
                "m" => self.colours(&sequence[..end]),
                other => panic!("unexpected sequence {other}"),
            }
            rest = &sequence[end + 1..];
        }
        self.print(rest);
    }

    /// The rows as text: a large emoji in its first cells, the others of it as `▒`.
    fn text(&self) -> String {
        let mut text = String::new();
        for row in &self.cells {
            let line: String = row
                .iter()
                .map(|cell| match &cell.glyph {
                    Glyph::Symbol(symbol) => symbol.as_str(),
                    Glyph::Large {
                        emoji, x: 0, y: 0, ..
                    } => emoji.as_str(),
                    Glyph::Tail | Glyph::Large { x: 1, y: 0, .. } => "",
                    Glyph::Large { .. } => "▒",
                })
                .collect();
            text.push_str(line.trim_end());
            text.push('\n');
        }
        text
    }

    /// The large emoji, by their first cells.
    fn large(&self) -> Vec<(usize, usize, String, usize)> {
        let mut found = Vec::new();
        for (y, row) in self.cells.iter().enumerate() {
            for (x, cell) in row.iter().enumerate() {
                if let Glyph::Large {
                    emoji,
                    x: 0,
                    y: 0,
                    rows,
                    ..
                } = &cell.glyph
                {
                    found.push((x, y, emoji.clone(), *rows));
                }
            }
        }
        found
    }
}

/// What is written to a terminal that shows `before` to have it show `next`.
fn written(before: &Buffer, next: &Buffer) -> Vec<u8> {
    let mut bytes = Vec::new();
    TermBackend::new(&mut bytes)
        .draw(before.diff(next).into_iter())
        .unwrap();
    bytes
}

/// An app, and the terminal it is drawn in.
struct Watched {
    app: App,
    screen: Screen,
    before: Buffer,
}

impl Watched {
    /// The demo's open room with these messages, in a terminal that draws text larger.
    fn new(width: u16, height: u16, messages: Vec<Message>) -> Self {
        let mut app = App::demo();
        app.set_text_sizing(true);
        let mut watched = Self {
            app,
            screen: Screen::new(width, height),
            before: Buffer::empty(Rect::new(0, 0, width, height)),
        };
        watched.say(messages);
        watched
    }

    fn say(&mut self, messages: Vec<Message>) {
        let open = self.app.open_index().expect("a room is open");
        self.app.rooms[open].messages = messages;
        self.app.timeline_rev += 1;
    }

    /// The window got another size: the terminal is cleared, and drawn from nothing.
    fn resize(&mut self, width: u16, height: u16) {
        self.screen = Screen::new(width, height);
        self.before = Buffer::empty(Rect::new(0, 0, width, height));
    }

    fn frame(&mut self) -> Buffer {
        let area = self.before.area;
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut drawn = Buffer::empty(area);
        terminal
            .draw(|frame| {
                crate::ui::draw(frame, &mut self.app);
                drawn = frame.buffer_mut().clone();
            })
            .unwrap();
        drawn
    }

    /// Draws a frame over the last one. Whatever stood there, it looks as on an empty
    /// screen: nothing is left behind, nothing is missing.
    fn draw(&mut self) -> String {
        let next = self.frame();
        self.screen.take(&written(&self.before, &next));
        let mut fresh = Screen::new(next.area.width, next.area.height);
        fresh.take(&written(&Buffer::empty(next.area), &next));
        assert_eq!(self.screen.text(), fresh.text());
        assert_eq!(self.screen.cells, fresh.cells, "{}", fresh.text());
        self.before = next;
        fresh.text()
    }

    fn key(&mut self, code: KeyCode) {
        self.app
            .on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn click(&mut self, x: u16, y: u16) {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            self.app.on_event(InputEvent::Mouse(MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }));
        }
    }

    /// A cell where a click means `wanted`.
    fn find(&self, wanted: impl Fn(&HitId) -> bool) -> Option<(u16, u16)> {
        self.before
            .area
            .positions()
            .map(|at| (at.x, at.y))
            .find(|(x, y)| self.app.hits.at(*x, *y).as_ref().is_some_and(&wanted))
    }
}

/// A chat with big emoji of each size, and what goes around them.
fn chat() -> Vec<Message> {
    vec![
        said("alice", "Shall we ship it?"),
        said("bob", "🎉"),
        Message {
            edited: true,
            reactions: vec![Reaction {
                key: "👍".into(),
                count: 2,
                own: false,
                failed: false,
            }],
            ..said("bob", "👍🏽🇩🇪")
        },
        said("alice", &format!("{FAMILY} 🦄 ❤ 🎉 🎉")),
        Message {
            reply_to: Some(("alice".into(), "🎉".into())),
            state: SendState::Sending,
            own: true,
            ..said("you", "🎉🎉🎉")
        },
        said("carol", "🎉 is what I say"),
    ]
}

#[test]
fn big_emoji_in_a_chat_80x24() {
    let mut watched = Watched::new(80, 24, chat());
    insta::assert_snapshot!("jumbo_80x24", watched.draw());
}

#[test]
fn big_emoji_in_a_chat_on_a_phones_screen() {
    let mut watched = Watched::new(36, 30, chat());
    insta::assert_snapshot!("jumbo_phone_36", watched.draw());
    // Five fit in two rows no more: as ever, and two a step smaller.
    watched.resize(16, 30);
    insta::assert_snapshot!("jumbo_narrow_16", watched.draw());
}

#[test]
fn a_terminal_that_draws_no_larger_text_shows_the_message_as_ever() {
    let mut watched = Watched::new(80, 24, chat());
    watched.app.found.text_sizing = Some(false);
    let plain = watched.draw();
    assert!(watched.screen.large().is_empty());
    // The same without the setting, and where nothing was asked.
    watched.app.found.text_sizing = None;
    assert_eq!(watched.draw(), plain);
    watched.app.set_text_sizing(true);
    watched.app.big_emoji = false;
    assert_eq!(watched.draw(), plain);
    // No blank rows: the reaction is right under the emoji.
    let lines: Vec<&str> = plain.lines().collect();
    let emoji = lines.iter().position(|line| line.contains("🇩🇪")).unwrap();
    assert!(lines[emoji + 1].contains("👍 2"), "{plain}");
    // On again: there at once.
    watched.app.big_emoji = true;
    assert_ne!(watched.draw(), plain);
    assert!(!watched.screen.large().is_empty());
}

#[test]
fn what_is_written_is_kittys_text_sizing_and_a_frame_like_the_last_writes_nothing() {
    let mut watched = Watched::new(80, 24, vec![said("bob", "🎉"), said("bob", "👍🏽🎉🎉")]);
    let first = watched.frame();
    let bytes = String::from_utf8(written(&watched.before, &first)).unwrap();
    for (sequence, count) in [
        ("\x1b]66;s=3:w=2;🎉\x07", 1),
        ("\x1b]66;s=2:w=2;👍🏽\x07", 1),
        ("\x1b]66;s=2:w=2;🎉\x07", 2),
        ("\x1b]66;", 4),
    ] {
        assert_eq!(bytes.matches(sequence).count(), count, "{sequence:?}");
    }
    watched.draw();
    watched.draw();
    let same = watched.frame();
    let again = String::from_utf8(written(&watched.before, &same)).unwrap();
    assert!(!again.contains("\x1b]66;"), "{again:?}");
}

#[test]
fn an_edit_makes_a_message_big_or_not_by_its_newest_text() {
    let mut watched = Watched::new(80, 24, vec![said("bob", "nice"), said("bob", "well")]);
    watched.draw();
    assert!(watched.screen.large().is_empty());
    let edited = |body: &str| Message {
        edited: true,
        ..said("bob", body)
    };
    watched.say(vec![edited("🎉"), said("bob", "well")]);
    let text = watched.draw();
    assert_eq!(watched.screen.large().len(), 1);
    assert!(text.contains("(edited)") && text.contains("well"), "{text}");
    watched.say(vec![edited("🎉 !"), said("bob", "well")]);
    let text = watched.draw();
    assert!(watched.screen.large().is_empty());
    assert!(text.contains("🎉 !"), "{text}");
}

/// Quotes, the room list and search show the text of a message, never a big emoji.
#[test]
fn a_quote_and_the_room_list_stay_at_normal_size() {
    let mut watched = Watched::new(
        80,
        24,
        vec![Message {
            reply_to: Some(("alice".into(), "🎉".into())),
            ..said("bob", "yes")
        }],
    );
    watched.app.room_previews = true;
    for room in &mut watched.app.rooms {
        room.preview = Some("🎉".into());
    }
    let text = watched.draw();
    assert!(text.matches('🎉').count() > 1, "{text}");
    assert!(watched.screen.large().is_empty());
}

#[test]
fn a_popup_over_a_big_emoji_and_its_end_leave_nothing_behind() {
    for popup in [
        Action::OpenSettings,
        Action::OpenPalette,
        Action::ToggleHelp,
        Action::OpenEmoji,
    ] {
        let mut watched = Watched::new(80, 24, chat());
        let open = watched.draw();
        let large = watched.screen.large();
        assert!(large.len() > 3, "{open}");
        watched.app.perform(popup);
        let covered = watched.draw();
        assert_ne!(covered, open, "{popup:?}");
        // One that is partly covered is not there.
        assert!(watched.screen.large().len() < large.len(), "{covered}");
        watched.key(KeyCode::Esc);
        assert_eq!(watched.draw(), open, "{popup:?}");
        assert_eq!(watched.screen.large(), large);
    }
}

/// At every step of a scroll through the chat: whole or at normal size, never cut, and
/// the rows of the message stay where they are.
#[test]
fn scrolled_row_by_row_an_emoji_is_whole_or_at_normal_size() {
    let mut messages = Vec::new();
    for n in 0..8 {
        messages.push(said("alice", &format!("message {n}")));
        messages.push(said("bob", "🎉"));
        messages.push(said("carol", "🦄🦄🦄"));
    }
    let mut watched = Watched::new(80, 24, messages);
    watched.draw();
    // Up and down again, one row at a time, and in larger steps.
    let steps: Vec<usize> = (0..60).chain((0..60).rev()).chain([20, 0, 41, 3]).collect();
    let (mut small, mut large) = (0, 0);
    for scroll in steps {
        watched.app.timeline.scroll = scroll;
        let text = watched.draw();
        let shown = text.matches('🎉').count() + text.matches('🦄').count();
        let big = watched.screen.large().len();
        large += big;
        small += shown - big;
        // At normal size only where the edge cuts them: one message at the top, one at
        // the bottom, three emoji each at most.
        assert!(shown - big <= 6, "{text}");
    }
    assert!(large > 100 && small > 10, "{large} {small}");
}

#[test]
fn another_room_leaves_none_of_them_behind() {
    let mut watched = Watched::new(80, 24, chat());
    watched.draw();
    let first = watched.app.open_index().unwrap();
    let (x, y) = watched
        .find(|hit| matches!(hit, HitId::Room(room) if *room != first))
        .expect("another room in the list");
    watched.click(x, y);
    assert_ne!(watched.app.open_index(), Some(first));
    watched.draw();
    // To a chat of emoji in other places, and back.
    watched.say(vec![
        said("bob", "🦄🦄"),
        said("bob", "text"),
        said("bob", "🦄"),
    ]);
    watched.draw();
    assert_eq!(watched.screen.large().len(), 3);
    let (x, y) = watched
        .find(|hit| matches!(hit, HitId::Room(room) if *room == first))
        .expect("the first room in the list");
    watched.click(x, y);
    watched.draw();
    assert!(
        watched
            .screen
            .large()
            .iter()
            .all(|large| large.2 != "🦄" || large.3 == 2)
    );
}

#[test]
fn a_click_on_a_big_emoji_is_one_on_its_message() {
    let mut watched = Watched::new(80, 24, vec![said("bob", "hello"), said("alice", "🎉")]);
    watched.draw();
    let large = watched.screen.large();
    let [(x, y, _, rows)] = large.as_slice() else {
        panic!("one big emoji: {large:?}");
    };
    for down in 0..*rows {
        for right in 0..rows * 2 {
            assert_eq!(
                watched.app.hits.at((x + right) as u16, (y + down) as u16),
                Some(HitId::Message(1))
            );
        }
    }
}

/// A small deterministic source of choices (xorshift).
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Many changes one after another, of every kind that moves or covers a big emoji:
/// `draw` checks each frame against an empty screen.
#[test]
fn whatever_stood_there_a_frame_looks_as_on_an_empty_screen() {
    const TEXTS: [&str; 8] = [
        "🎉",
        "🎉🦄",
        "🎉🦄❤",
        "漢字漢字漢字漢字漢字漢字漢字",
        "x漢字漢字漢字漢字漢字漢字漢字",
        "plain words that go on for a while in one row of the chat, and then in another",
        "❤\u{fe0f}🧛\u{200d}♂\u{fe0f} wide ones",
        "🎉🎉🎉🎉🎉",
    ];
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut messages: Vec<Message> = (0..12)
        .map(|n| said(["alice", "bob"][n % 2], TEXTS[n % TEXTS.len()]))
        .collect();
    let mut watched = Watched::new(80, 24, messages.clone());
    let mut large = 0;
    for _ in 0..400 {
        match dice.below(9) {
            0..=2 => watched.app.timeline.scroll = dice.below(30),
            3 => {
                let popup = [
                    Action::OpenSettings,
                    Action::OpenPalette,
                    Action::ToggleHelp,
                    Action::OpenEmoji,
                ][dice.below(4)];
                watched.app.perform(popup);
            }
            // (With nothing open it would close the chat.)
            4 if watched.app.modal.is_some() || watched.app.help_open => {
                watched.key(KeyCode::Esc);
            }
            5 => {
                let at = dice.below(messages.len());
                messages[at] = said("bob", TEXTS[dice.below(TEXTS.len())]);
                watched.say(messages.clone());
            }
            6 => {
                messages.push(said("alice", TEXTS[dice.below(TEXTS.len())]));
                messages.remove(0);
                watched.say(messages.clone());
            }
            // The highlight of the selected message is a colour behind it.
            7 => watched.app.timeline.selected = Some(dice.below(messages.len())),
            _ => {
                let width = [80, 50, 100][dice.below(3)];
                watched.resize(width, 24);
            }
        }
        watched.draw();
        large += watched.screen.large().len();
    }
    assert!(large > 500, "{large}");
}

// ---------------------------------------------------------------------------------------
// The end of a frame.

const AT: Rect = Rect::new(2, 1, 12, 3);

/// A frame of 20 by 6 cells with a block of two emoji at [`AT`], of which `skip` rows are
/// scrolled out, after `over` has drawn over it.
fn settled(app: &mut App, area: Rect, skip: u16, over: impl Fn(&mut Buffer)) -> Buffer {
    let block = Arc::new(Block {
        emoji: vec![Emoji::Unicode("🎉"), Emoji::Unicode("🦄")],
        scale: 3,
    });
    let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
    let mut drawn = Buffer::empty(Rect::new(0, 0, 20, 6));
    terminal
        .draw(|frame| {
            app.jumbo.put(frame.buffer_mut(), area, skip, &block);
            over(frame.buffer_mut());
            settle(frame, app);
            drawn = frame.buffer_mut().clone();
        })
        .unwrap();
    drawn
}

fn sizing_cells(buffer: &Buffer) -> usize {
    let large = |cell: &&ratatui::buffer::Cell| cell.symbol().contains("\x1b]66;");
    buffer.content.iter().filter(large).count()
}

/// Wherever something lies over a part of them, they are drawn beside it at normal size,
/// what lies there is whole, and no mark is left.
#[test]
fn a_covered_block_is_drawn_at_normal_size_where_there_is_room() {
    let mut app = App::demo();
    for y in 0..6 {
        for x in 0..20 {
            for (width, height) in [(1, 1), (3, 1), (1, 3), (5, 2), (20, 6)] {
                let cover = Rect::new(x, y, width, height).intersection(Rect::new(0, 0, 20, 6));
                let buffer = settled(&mut app, AT, 0, |buffer| {
                    for at in cover.positions() {
                        buffer[at].set_symbol("#");
                    }
                });
                let covered = cover.intersects(AT);
                assert_eq!(
                    sizing_cells(&buffer),
                    if covered { 0 } else { 2 },
                    "{cover:?}"
                );
                assert!(cover.positions().all(|at| buffer[at].symbol() == "#"));
                assert!(buffer.content.iter().all(|cell| cell.symbol() != MARK));
                if covered {
                    let free = |x: u16, y: u16| !cover.contains((x, y).into());
                    // The emoji take the first four columns.
                    let room = (AT.top()..AT.bottom()).any(|y| (2..6).all(|x| free(x, y)));
                    let shown = |emoji: &str| {
                        buffer
                            .content
                            .iter()
                            .filter(|cell| cell.symbol() == emoji)
                            .count()
                    };
                    let both = (shown("🎉"), shown("🦄"));
                    if room {
                        assert_eq!(both, (1, 1), "{cover:?}");
                    } else {
                        assert!(both.0 <= 1 && both.1 <= 1, "{cover:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_block_cut_by_the_edge_is_drawn_at_normal_size_in_what_is_left_of_it() {
    let mut app = App::demo();
    // The first row scrolled out, two of them, and the last rows below the edge.
    for (area, skip) in [
        (Rect::new(2, 0, 12, 2), 1),
        (Rect::new(2, 0, 12, 1), 2),
        (Rect::new(2, 5, 12, 1), 0),
        (Rect::new(2, 4, 12, 2), 0),
    ] {
        let buffer = settled(&mut app, area, skip, |_| {});
        assert_eq!(sizing_cells(&buffer), 0);
        assert_eq!(buffer[(2, area.y)].symbol(), "🎉", "{area:?}");
        assert_eq!(buffer[(4, area.y)].symbol(), "🦄", "{area:?}");
        assert!(buffer.content.iter().all(|cell| cell.symbol() != MARK));
    }
    // Outside the window altogether.
    let buffer = settled(&mut app, Rect::new(2, 6, 12, 0), 0, |_| {});
    assert_eq!(buffer, Buffer::empty(buffer.area));
}

/// A wide character in the colour of a selection, half under the block: the terminal
/// keeps the colour of its other half, which ratatui takes for blank.
#[test]
fn no_colour_is_left_beside_a_block_that_comes() {
    let mut app = App::demo();
    let mut before = Buffer::empty(Rect::new(0, 0, 20, 6));
    for y in 0..6 {
        before.set_span(13, y, &Span::raw("漢").bg(Color::Red), 7);
    }
    let after = settled(&mut app, AT, 0, |_| {});
    let shown = |frames: &[&Buffer]| {
        let mut screen = Screen::new(20, 6);
        let mut last = Buffer::empty(Rect::new(0, 0, 20, 6));
        for next in frames {
            screen.take(&written(&last, next));
            last = (*next).clone();
        }
        screen.cells
    };
    assert_eq!(shown(&[&before, &after]), shown(&[&after]));
    // Standing there still, it writes nothing any more.
    let again = settled(&mut app, AT, 0, |_| {});
    let once_more = settled(&mut app, AT, 0, |_| {});
    assert_eq!(again, once_more);
    assert!(again.diff(&once_more).is_empty());
}

// ---------------------------------------------------------------------------------------
// Custom emoji, and the browser.

/// The cells with a part of a custom emoji's picture: kitty's placeholder (U+10EEEE).
fn picture_cells(buffer: &Buffer) -> Vec<(u16, u16)> {
    buffer
        .area
        .positions()
        .filter(|at| buffer[*at].symbol().contains('\u{10eeee}'))
        .map(|at| (at.x, at.y))
        .collect()
}

/// In a terminal with pictures that draws no larger text (Ghostty today).
#[test]
fn a_custom_emoji_is_a_bigger_picture_wherever_pictures_work() {
    let blob = custom(BLOB);
    let mut watched = Watched::new(
        80,
        24,
        vec![
            formatted(":e:", &blob),
            formatted(":e:", &blob.repeat(3)),
            formatted("so :e:", &format!("so {blob}")),
            said("alice", "🎉"),
        ],
    );
    watched.app.found.text_sizing = Some(false);
    watched.app.images = ImageStore::new(kitty());
    // Its name, until its picture is there: no blank rows meanwhile.
    let waiting = watched.frame();
    assert!(picture_cells(&waiting).is_empty());
    assert_eq!(watched.app.images.take_emote_requests(), [BLOB]);
    watched.app.images.on_emote(BLOB, Ok(decoded(128, 128)));
    let there = watched.frame();
    let big = picture_cells(&there);
    // Three rows for the one, two for the three, and one in the text.
    let (x, y) = big[0];
    let areas = [
        Rect::new(x, y, 6, 3),
        Rect::new(x, y + 3, 3 * 4, 2),
        Rect::new(x + 3, y + 5, 2, 1),
    ];
    let wanted: Vec<_> = areas
        .iter()
        .flat_map(|area| area.positions())
        .map(|at| (at.x, at.y))
        .collect();
    assert_eq!(big, wanted);
    // The Unicode one is as ever.
    assert_eq!(sizing_cells(&there), 0);

    // A popup over them, and gone again.
    watched.app.perform(Action::OpenSettings);
    let covered = watched.frame();
    assert_ne!(picture_cells(&covered), big);
    watched.key(KeyCode::Esc);
    watched.frame();
    assert_eq!(picture_cells(&watched.frame()), big);

    // Without the setting, and where no pictures are drawn, as ever.
    watched.app.big_emoji = false;
    watched.frame();
    let small = picture_cells(&watched.frame());
    assert_eq!(small.len(), (1 + 3 + 1) * 2, "{small:?}");
    watched.app.big_emoji = true;
    watched.app.images = ImageStore::new(Graphics::halfblocks());
    watched.app.timeline_rev += 1;
    assert!(picture_cells(&watched.frame()).is_empty());
}

#[test]
fn the_browser_gets_the_places_of_big_emoji_and_blank_cells_under_them() {
    let mut watched = Watched::new(80, 24, vec![said("bob", "🎉"), said("bob", "🦄👍🏽❤")]);
    watched.app.found.text_sizing = None;
    assert!(watched.app.jumbo_placements().is_empty());
    watched.app.set_platform(Platform::Browser);
    let buffer = watched.frame();
    let places = watched.app.jumbo_placements().to_vec();
    let shape: Vec<_> = places
        .iter()
        .map(|p| (p.emoji, p.width, p.height, p.skip, p.total_rows))
        .collect();
    assert_eq!(
        shape,
        [
            ("🎉", 6, 3, 0, 3),
            ("🦄", 4, 2, 0, 2),
            ("👍🏽", 4, 2, 0, 2),
            ("❤\u{fe0f}", 4, 2, 0, 2),
        ]
    );
    assert_eq!(places[2].x, places[1].x + 4);
    for place in &places {
        for y in place.y..place.y + place.height {
            for x in place.x..place.x + place.width {
                assert_eq!(buffer[(x, y)].symbol(), " ");
            }
        }
    }
    // No escape sequence and no mark gets into the page's cells.
    for cell in &buffer.content {
        assert!(!cell.symbol().chars().any(char::is_control));
    }

    // Under a popup it is no longer on the page's list: that is drawn over the grid.
    watched.app.perform(Action::OpenSettings);
    let covered = watched.frame();
    for place in watched.app.jumbo_placements() {
        for y in place.y..place.y + place.height {
            for x in place.x..place.x + place.width {
                assert_eq!(covered[(x, y)].symbol(), " ");
            }
        }
    }
    assert!(watched.app.jumbo_placements().len() < places.len());
    watched.key(KeyCode::Esc);
    watched.frame();
    assert_eq!(watched.app.jumbo_placements(), places);

    // The terminal has none.
    watched.app.set_platform(Platform::Terminal);
    watched.app.set_text_sizing(true);
    watched.frame();
    assert!(watched.app.jumbo_placements().is_empty());
}

/// The page cuts them itself: what is scrolled out is told by `skip` and `height`.
#[test]
fn the_browser_shows_the_visible_part_of_one_cut_by_the_edge() {
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    settled(&mut app, Rect::new(2, 0, 12, 2), 1, |_| {});
    let shape = |app: &App| -> Vec<_> {
        app.jumbo_placements()
            .iter()
            .map(|p| (p.x, p.y, p.width, p.height, p.skip, p.total_rows))
            .collect()
    };
    assert_eq!(shape(&app), [(2, 0, 6, 2, 1, 3), (8, 0, 6, 2, 1, 3)]);
    settled(&mut app, Rect::new(2, 5, 12, 1), 0, |_| {});
    assert_eq!(shape(&app), [(2, 5, 6, 1, 0, 3), (8, 5, 6, 1, 0, 3)]);
    // Covered: at normal size, in the grid.
    let buffer = settled(&mut app, AT, 0, |buffer| {
        buffer[(13, 3)].set_symbol("#");
    });
    assert!(shape(&app).is_empty());
    assert_eq!(buffer[(2, 1)].symbol(), "🎉");
}

/// The page cuts its layer around a menu or a pill, as it does for photos: no reason to
/// make the emoji beside it small (the OnePlus round of 1.9).
#[test]
fn in_the_browser_emoji_stay_big_beside_a_menu_that_covers_a_part_of_them() {
    use crate::images::AvatarKind;
    use crate::ui::BackdropRect;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let menu = Rect::new(10, 0, 10, 6);
    let under = |buffer: &mut Buffer| {
        for at in menu.positions() {
            buffer[at].set_symbol("m");
        }
    };
    let whole = |buffer: &Buffer| menu.positions().all(|at| buffer[at].symbol() == "m");
    app.overlay_cutouts = vec![BackdropRect::from_rect(menu)];
    // The second one reaches four columns under the menu.
    let buffer = settled(&mut app, AT, 0, under);
    let places: Vec<_> = app
        .jumbo_placements()
        .iter()
        .map(|p| (p.emoji, p.x, p.width, p.height))
        .collect();
    assert_eq!(places, [("🎉", 2, 6, 3), ("🦄", 8, 6, 3)]);
    assert!(whole(&buffer));
    assert_eq!(buffer[(9, 1)].symbol(), " ");
    // One that is under it completely is not on the page's list.
    settled(&mut app, Rect::new(4, 1, 12, 3), 0, under);
    assert_eq!(app.jumbo_placements().len(), 1);
    // Anything else over them: small, as before.
    let buffer = settled(&mut app, AT, 0, |buffer| {
        under(buffer);
        buffer[(5, 3)].set_symbol("#");
    });
    assert!(app.jumbo_placements().is_empty());
    assert_eq!(buffer[(2, 1)].symbol(), "🎉");

    // A custom one is a picture whose cells are cleared: not those of the menu, and with
    // the colour of its own row, also where the menu is to the left of it.
    app.images.request_emotes([BLOB]);
    let _ = app.images.take_emote_requests();
    let png = b"\x89PNG\r\n\x1a\njumbo".to_vec();
    app.images.on_emote_bytes(BLOB, png, "image/png", (64, 64));
    let block = Arc::new(Block {
        emoji: vec![Emoji::Custom(BLOB.into())],
        scale: 3,
    });
    let row = Color::Rgb(1, 2, 3);
    for (menu, free) in [
        (Rect::new(5, 0, 10, 6), Rect::new(2, 1, 3, 3)),
        (Rect::new(0, 0, 5, 6), Rect::new(5, 1, 3, 3)),
    ] {
        app.overlay_cutouts = vec![BackdropRect::from_rect(menu)];
        app.images.begin_frame();
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        terminal
            .draw(|frame| {
                let all = frame.area();
                let own = Style::new().bg(row);
                frame.buffer_mut().set_style(all, own);
                app.jumbo
                    .put(frame.buffer_mut(), Rect::new(2, 1, 6, 3), 0, &block);
                for at in menu.positions() {
                    let cell = &mut frame.buffer_mut()[at];
                    cell.set_symbol("m").set_bg(Color::Red);
                }
                settle(frame, &mut app);
                crate::ui::image::verify(frame, &mut app);
                for at in menu.positions() {
                    let cell = &frame.buffer_mut()[at];
                    assert_eq!((cell.symbol(), cell.bg), ("m", Color::Red), "{at}");
                }
                for at in free.positions() {
                    let cell = &frame.buffer_mut()[at];
                    assert_eq!((cell.symbol(), cell.bg), (" ", row), "{at}");
                }
            })
            .unwrap();
        let [place] = app.avatar_placements() else {
            panic!("expected the custom emoji, big");
        };
        assert_eq!(
            (place.x, place.y, place.width, place.height),
            (2, 1, 6, 3),
            "{menu}"
        );
        assert_eq!(place.kind, AvatarKind::Emote);
    }
}

/// The same with the real menu, on a screen as narrow as a phone's.
#[test]
fn a_menu_on_a_phone_leaves_the_big_emoji_beside_it_big() {
    let mut watched = Watched::new(41, 40, vec![said("bob", "🦄👍🏽❤"), said("bob", "hello")]);
    watched.app.found.text_sizing = None;
    watched.app.set_platform(Platform::Browser);
    watched.before = watched.frame();
    let places = watched.app.jumbo_placements().to_vec();
    assert_eq!(places.len(), 3);
    let (x, y) = watched
        .find(|hit| matches!(hit, HitId::Message(1)))
        .expect("the second message");
    for kind in [
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::Up(MouseButton::Right),
    ] {
        watched.app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column: x + 12,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    }
    watched.frame();
    assert!(!watched.app.overlay_cutouts().is_empty());
    let covered = |place: &crate::ui::JumboPlacement| {
        (place.x..place.x + place.width).any(|x| {
            watched
                .app
                .overlay_cutouts()
                .iter()
                .any(|cut| cut.contains(x, place.y))
        })
    };
    assert!(places.iter().any(covered), "the menu covers a part of them");
    let still = watched.app.jumbo_placements();
    assert!(!still.is_empty());
    assert!(still.iter().all(|place| places.contains(place)));
}

#[test]
fn the_browser_places_jumbo_custom_emoji_clipped_and_falls_back_when_covered() {
    use crate::images::AvatarKind;

    let blob = custom(BLOB);
    let mut watched = Watched::new(80, 24, vec![formatted(":e:", &blob)]);
    watched.app.set_platform(Platform::Browser);
    watched.app.found.text_sizing = None;

    // First draw requests the custom emoji URL through timeline's emote_wants.
    watched.frame();
    assert_eq!(watched.app.images.take_emote_requests(), [BLOB]);

    // Deliver compact PNG bytes -> uncovered jumbo renders as 6×3 AvatarKind::Emote.
    let png = b"\x89PNG\r\n\x1a\njumbo".to_vec();
    watched
        .app
        .images
        .on_emote_bytes(BLOB, png.clone(), "image/png", (64, 64));
    let buffer = watched.frame();
    assert!(watched.app.jumbo_placements().is_empty());
    let [place] = watched.app.avatar_placements() else {
        panic!(
            "expected 1 jumbo custom emote placement, got {:?}",
            watched.app.avatar_placements()
        );
    };
    assert_eq!(place.kind, AvatarKind::Emote);
    assert_eq!((place.width, place.height), (6, 3));
    assert_eq!((place.skip, place.total_rows), (0, 3));
    for y in place.y..place.y + place.height {
        for x in place.x..place.x + place.width {
            assert_eq!(buffer[(x, y)].symbol(), " ");
        }
    }

    // Partially scrolled (top row cut off: skip = 1, height = 2, total_rows = 3;
    // bottom clipped: skip = 0, height = 1, total_rows = 3).
    let settle_custom = |app: &mut App, area: Rect, skip: u16, over: &dyn Fn(&mut Buffer)| {
        let block = Arc::new(Block {
            emoji: vec![Emoji::Custom(BLOB.into())],
            scale: 3,
        });
        app.images.begin_frame();
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        let mut drawn = Buffer::empty(Rect::new(0, 0, 20, 6));
        terminal
            .draw(|frame| {
                app.jumbo.put(frame.buffer_mut(), area, skip, &block);
                over(frame.buffer_mut());
                settle(frame, app);
                drawn = frame.buffer_mut().clone();
            })
            .unwrap();
        drawn
    };

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.images.request_emotes([BLOB]);
    let _ = app.images.take_emote_requests();
    app.images.on_emote_bytes(BLOB, png, "image/png", (64, 64));

    settle_custom(&mut app, Rect::new(2, 0, 6, 2), 1, &|_| {});
    let [top_cut] = app.avatar_placements() else {
        panic!("expected top-clipped jumbo emote");
    };
    assert_eq!(
        (top_cut.x, top_cut.y, top_cut.width, top_cut.height),
        (2, 0, 6, 2)
    );
    assert_eq!((top_cut.skip, top_cut.total_rows), (1, 3));
    assert_eq!(top_cut.kind, AvatarKind::Emote);

    settle_custom(&mut app, Rect::new(2, 5, 6, 1), 0, &|_| {});
    let [bot_cut] = app.avatar_placements() else {
        panic!("expected bottom-clipped jumbo emote");
    };
    assert_eq!(
        (bot_cut.x, bot_cut.y, bot_cut.width, bot_cut.height),
        (2, 5, 6, 1)
    );
    assert_eq!((bot_cut.skip, bot_cut.total_rows), (0, 3));
    assert_eq!(bot_cut.kind, AvatarKind::Emote);

    // Popup covering part of the block falls back to draw_small (2×1 AvatarKind::Emote).
    settle_custom(&mut app, Rect::new(2, 1, 6, 3), 0, &|buf| {
        buf[(7, 3)].set_symbol("#");
    });
    let [small] = app.avatar_placements() else {
        panic!("expected draw_small fallback placement");
    };
    assert_eq!((small.x, small.y, small.width, small.height), (2, 1, 2, 1));
    assert_eq!((small.skip, small.total_rows), (0, 1));
    assert_eq!(small.kind, AvatarKind::Emote);
}

#[test]
fn the_debug_output_of_big_emoji_does_not_say_which() {
    let block = block(&said("alice", "🎉🦄"), true, Support::all()).unwrap();
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    settled(&mut app, AT, 0, |_| {});
    let custom = Block {
        emoji: vec![Emoji::Custom(BLOB.into())],
        scale: 3,
    };
    for shown in [
        format!("{block:?}"),
        format!("{:?}", app.jumbo_placements()),
        format!("{custom:?}"),
    ] {
        assert!(!shown.contains('🎉') && !shown.contains('🦄'), "{shown}");
        assert!(
            !shown.contains("mxc") && !shown.contains("1f389"),
            "{shown}"
        );
    }
}
