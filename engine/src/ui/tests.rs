//! The whole screen, drawn with the app's demo in it: what stands where, on a terminal, in the
//! browser, on a phone, and in windows of every size.
//!
//! What the tests here share: [`render`], which draws an app into a window of a given size and
//! gives back its rows as text, and [`key`], a key as the user presses it. Most of them begin with
//! `App::demo()`, an app without an account that has rooms and messages to show, change something
//! in it and look for words in the text, or compare all of it with a stored screen (`snapshots/`;
//! how to renew one is in `docs/developers/TESTING.md`).
//!
//! Where a test belongs: beside the code (`ui/<part>/tests.rs`) if it is about one part and needs
//! no more than that; here if it looks at the whole screen.
//!
//! | File | About |
//! |---|---|
//! | `main_window` | the screen with a chat, without one, narrow, and without the room list; the shape of the pointer |
//! | `sidebar` | the room list |
//! | `timeline` | the messages of a chat, and where they stay when the window's height changes |
//! | `invitations` | starting a chat and inviting somebody, with past messages shared or not |
//! | `moderation` | pinned messages; deleting and banning with a reason |
//! | `emoji_picker`, `quick_react` | the emoji picker; the short row of emoji for a reaction |
//! | `search` | the find bar, the search in all rooms, the command palette, completions |
//! | `settings`, `help` | the settings; the help, the editor of the keys |
//! | `login`, `paste_text` | the login; the button "Paste text" in the browser's windows |
//! | `status_line`, `browser_bars` | the status line, toasts and notices; the bars of the browser |
//! | `keybar`, `send_block` | the row of keys and the Send button that a phone has on screen |
//! | `phone_paste`, `phone_windows` | pasting on a phone; windows, toasts and notices there |
//! | `backdrop` | what is dimmed behind a window |
//! | `small_sizes` | every kind of window at every small size |
//! | `wide_glyphs` | characters of two columns, and what stands beside them |
//! | `svg` | a screen as a picture, for the README |

use ratatui::Terminal;
use ratatui::backend::TestBackend;

// (What the tests in the files below name as `super::..`.)
use super::{
    HitId, KeybarBand, add_overlay_cutout, composer, draw, draw_line, emoji, hit, image, menu,
    modal, select_chat_keybar_band, status,
};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::question::About;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use svg::svg;

mod backdrop;
mod browser_bars;
mod emoji_picker;
mod help;
mod invitations;
mod keybar;
mod login;
mod main_window;
mod moderation;
mod paste_text;
mod phone_paste;
mod phone_windows;
mod quick_react;
mod search;
mod send_block;
mod settings;
mod sidebar;
mod small_sizes;
mod status_line;
mod svg;
mod timeline;
mod wide_glyphs;

fn key(code: KeyCode) -> InputEvent {
    key_mod(code, KeyModifiers::NONE)
}

fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, mods))
}

fn render(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| super::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

/// The text of cells `xs` of row `y`, as it reads on the screen: the cell a wide symbol
/// (the key bar's ☰ say) covers is left out.
fn cells_text(buffer: &ratatui::buffer::Buffer, y: u16, xs: std::ops::Range<u16>) -> String {
    let mut out = String::new();
    let mut covered = 0;
    for x in xs {
        if covered > 0 {
            covered -= 1;
            continue;
        }
        let symbol = buffer[(x, y)].symbol();
        covered = crate::text::width(symbol).saturating_sub(1);
        out.push_str(symbol);
    }
    out
}

/// Writes the pictures the README shows. Run after changing the look:
/// `cargo test write_screenshots -- --ignored`
#[test]
#[ignore = "writes docs/screenshots"]
fn write_screenshots() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/screenshots");
    std::fs::create_dir_all(&dir).unwrap();

    // The main view, with room previews and a picture.
    let mut app = App::demo();
    app.room_previews = true;
    let design = app.rooms.iter().position(|r| r.name == "design").unwrap();
    render(&mut app, 110, 34);
    app.perform(Action::OpenRoom(design));
    std::fs::write(dir.join("chat.svg"), svg(&mut app, 110, 34)).unwrap();

    // The command palette.
    let mut app = App::demo();
    app.room_previews = true;
    render(&mut app, 110, 34);
    app.perform(Action::OpenPalette);
    for c in "th".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    std::fs::write(dir.join("palette.svg"), svg(&mut app, 110, 34)).unwrap();

    // A thread, in another theme.
    let mut app = App::demo();
    app.room_previews = true;
    app.perform(Action::CycleTheme);
    let rat = app
        .rooms
        .iter()
        .position(|r| r.name == "matrix-rat")
        .unwrap();
    render(&mut app, 110, 34);
    app.perform(Action::OpenRoom(rat));
    render(&mut app, 110, 34);
    // Up selects the newest message; walk up to the one that started a thread.
    for _ in 0..12 {
        app.on_event(key(KeyCode::Up));
        let selected = app
            .timeline
            .selected
            .and_then(|i| app.rooms[rat].messages.get(i));
        if selected.is_some_and(|m| m.thread.is_some()) {
            break;
        }
    }
    app.on_event(key(KeyCode::Char('t')));
    assert!(app.threads.open.is_some(), "the demo has a thread to show");
    std::fs::write(dir.join("theme.svg"), svg(&mut app, 110, 34)).unwrap();

    // A narrow window: going to the room list shows it in place of the chat, and
    // opening a room puts the list away again, with the rooms bar above the chat.
    let (narrow, tall) = (NARROW_SHOT_WIDTH, 30);
    let mut app = App::demo();
    app.room_previews = true;
    render(&mut app, narrow, tall);
    let open = app.active;
    app.perform(Action::Focus(Pane::Sidebar));
    let list = render(&mut app, narrow, tall);
    assert!(!list.contains("☰ Rooms"), "the room list fills the window");
    std::fs::write(dir.join("narrow-rooms.svg"), svg(&mut app, narrow, tall)).unwrap();
    app.perform(Action::OpenRoom(open));
    let chat = render(&mut app, narrow, tall);
    assert!(
        chat.contains("☰ Rooms"),
        "the rooms bar shows above the chat"
    );
    std::fs::write(dir.join("narrow-chat.svg"), svg(&mut app, narrow, tall)).unwrap();
}

/// Narrow enough that one pane fills the window (below [`super::NARROW_WIDTH`]).
const NARROW_SHOT_WIDTH: u16 = 56;
const _: () = assert!(NARROW_SHOT_WIDTH < super::NARROW_WIDTH);
