use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::composer::ComposeMode;
use crate::app::tests::{
    alt, alt_up, click, commands_sent, connected, drawn, find, key, key_mod, redraw, screen_text,
    type_text, with_messages,
};
use crate::config::Config;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::keymap::Keymap;

#[test]
fn alt_up_from_composer_walks_messages_and_down_returns() {
    let (mut app, _) = drawn();
    let last = app.rooms[0].messages.len() - 1;
    app.on_event(alt_up());
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(last));
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(last - 1));
    // Letters without a binding do nothing and are not typed into the draft.
    app.on_event(key(KeyCode::Char('x')));
    assert!(app.composer.is_empty());
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);
}

#[test]
fn key_releases_are_ignored_and_repeats_count() {
    let (mut app, _) = drawn();
    assert_eq!(app.focus, Pane::Composer);
    let with_kind = |c, kind| {
        InputEvent::Key(KeyEvent {
            kind,
            ..KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
        })
    };
    app.on_event(with_kind('a', KeyEventKind::Press));
    app.on_event(with_kind('a', KeyEventKind::Release));
    app.on_event(with_kind('b', KeyEventKind::Repeat));
    app.on_event(with_kind('b', KeyEventKind::Release));
    assert_eq!(app.composer.text(), "ab");
}

#[test]
fn up_inside_multiline_draft_moves_the_cursor_first() {
    let (mut app, _) = drawn();
    type_text(&mut app, "one");
    app.on_event(key_mod(KeyCode::Enter, KeyModifiers::ALT));
    type_text(&mut app, "two");
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.focus, Pane::Timeline);
}

#[test]
fn up_in_an_empty_composer_walks_into_the_messages() {
    let mut app = with_messages(&[(false, "hello"), (true, "mine"), (false, "bye")]);
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(2));
}

#[test]
fn up_with_text_in_the_composer_selects_a_message_as_before() {
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    type_text(&mut app, "draft");
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "draft");
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));

    // Nor does it start an edit in the middle of a reply.
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    app.timeline.selected = Some(1);
    app.perform(Action::Reply);
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.compose_mode, ComposeMode::Reply(1));
    assert_eq!(app.focus, Pane::Timeline);
}

#[test]
fn up_without_an_own_message_selects_a_message_as_before() {
    let mut app = with_messages(&[(false, "one"), (false, "two")]);
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));
}

#[test]
fn a_letter_is_text_while_the_room_filter_is_typed_into_whatever_it_is_bound_to() {
    const LETTERS: &str = "jkgGGli/??";
    let vim = "preset = \"vim\"\n";
    let own = "[keys.global]\nfocus_composer = \"j\"\n[keys.sidebar]\nsidebar_up = \"k\"\n";
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for keys in [vim, own] {
        let config = crate::config::Config::parse(keys).unwrap();
        let (mut app, mut terminal, mut commands) = connected();
        app.keymap = Keymap::from_config(&config).0;
        let list = |app: &mut App| {
            app.set_focus(Pane::Composer);
            app.sidebar.filter.clear();
            app.set_focus(Pane::Sidebar);
        };
        type Opens<'a> = &'a dyn Fn(&mut App, &mut Terminal<TestBackend>);
        let open: [(&str, Opens); 3] = [
            ("", &|app, _| app.perform(Action::FocusRoomFilter)),
            ("", &|app, terminal| {
                redraw(app, terminal);
                let (column, row) = find(terminal, "type to filter");
                app.on_event(click(column, row));
            }),
            // A letter that the list has no use for opens it, too.
            ("e", &|app, _| app.on_event(key(KeyCode::Char('e')))),
        ];
        for (before, open) in open {
            list(&mut app);
            open(&mut app, &mut terminal);
            // (With Shift and without, as a terminal and a browser hand them over.)
            let mut shift = false;
            for letter in LETTERS.chars() {
                shift = "G?".contains(letter) && !shift;
                let mut letter = press(KeyCode::Char(letter));
                if shift {
                    letter.modifiers = KeyModifiers::SHIFT;
                }
                // (A browser hands it over all the same.)
                assert!(app.binds(letter), "{letter:?}");
                app.on_event(InputEvent::Key(letter));
            }
            assert_eq!(app.sidebar.filter.as_str(), format!("{before}{LETTERS}"));
            assert_eq!(app.focus, Pane::Sidebar);
            assert!(app.modal.is_none() && !app.help_open);
            // The other keys do what they always do.
            assert!(app.binds(press(KeyCode::Down)));
            app.on_event(key_mod(KeyCode::Char('2'), KeyModifiers::ALT));
            assert_eq!(app.focus, Pane::Timeline);
        }
        // Emptied, it gives the letters back to the list.
        list(&mut app);
        type_text(&mut app, "e");
        app.on_event(key(KeyCode::Esc));
        assert!(app.binds(press(KeyCode::Char('j'))));
        app.sidebar.cursor = 1;
        app.on_event(key(KeyCode::Char('k')));
        assert_eq!(app.sidebar.cursor, 0);
        assert!(app.sidebar.filter.is_empty());
        app.on_event(key(KeyCode::Char('?')));
        assert!(app.help_open);
        drop(commands_sent(&mut commands));
    }
}

#[test]
fn escape_steps_back() {
    let (mut app, _) = drawn();
    app.on_event(key(KeyCode::F(1)));
    assert!(app.help_open);
    // Keys do not leak through the overlay.
    app.on_event(key(KeyCode::Char('x')));
    assert!(app.composer.is_empty());
    app.on_event(key(KeyCode::Esc));
    assert!(!app.help_open);

    app.on_event(alt_up());
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
    type_text(&mut app, "bo");
    assert_eq!(app.visible_rooms().len(), 1);
    app.on_event(key(KeyCode::Esc));
    assert!(app.sidebar.filter.is_empty());
    assert_eq!(app.focus, Pane::Sidebar);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);
}

#[test]
fn escape_closes_one_layer_at_a_time_down_to_no_chat() {
    let (mut app, mut terminal) = drawn();
    let left = app.active;
    assert!(
        screen_text(&terminal).contains('▌'),
        "the open room is marked"
    );

    // The help first.
    app.on_event(key(KeyCode::F(1)));
    app.on_event(key(KeyCode::Esc));
    assert!(!app.help_open && !app.chat_closed());
    // From the messages back to the composer.
    app.on_event(alt_up());
    assert_eq!(app.focus, Pane::Timeline);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);
    assert!(!app.chat_closed());
    // A reply that was begun is given up.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(!app.chat_closed());
    // A thread is left for its room, where the focus was.
    app.on_event(alt_up());
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key(KeyCode::Esc));
    assert!(!app.thread_open() && !app.chat_closed());
    assert_eq!(app.focus, Pane::Timeline);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);
    assert!(!app.chat_closed());

    // Nothing is left to cancel: the chat closes.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert!(app.room().is_none() && app.room_id().is_none());
    assert_eq!(app.focus, Pane::Sidebar);
    // The cursor is on the room that was left, and no room is the open one.
    assert_eq!(app.cursor_room(), Some(left));
    assert_eq!(app.open_index(), None);
    redraw(&mut app, &mut terminal);
    find(&terminal, "No chat open");
    let screen = screen_text(&terminal);
    assert!(!screen.contains('▌'), "{screen}");
    assert!(!screen.contains("Type a message"), "{screen}");

    // Once more changes nothing...
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!((app.focus, app.cursor_room()), (Pane::Sidebar, Some(left)));
    // ...but for a filter of the room list, which it clears as ever.
    type_text(&mut app, "bo");
    assert_eq!(app.visible_rooms().len(), 1);
    app.on_event(key(KeyCode::Esc));
    assert!(app.sidebar.filter.is_empty());
    assert!(app.chat_closed());
    assert_eq!(app.focus, Pane::Sidebar);
}

#[test]
fn with_the_vim_preset_stepping_back_from_the_composer_needs_a_key_of_its_own() {
    let (mut app, _terminal) = drawn();
    let config = Config::parse("preset = \"vim\"\n[keys.composer]\nback = \"alt-q\"\n").unwrap();
    app.keymap = Keymap::from_config(&config).0;
    // Esc is the way to the messages there, and from the messages back.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Timeline);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);
    assert!(!app.chat_closed());
    // The key given to `back` in the composer closes the chat.
    app.on_event(alt('q'));
    assert!(app.chat_closed());
    assert_eq!(app.focus, Pane::Sidebar);
}

#[test]
fn pane_jump_keys() {
    let (mut app, _) = drawn();
    app.on_event(key_mod(KeyCode::Left, KeyModifiers::ALT));
    assert_eq!(app.focus, Pane::Sidebar);
    app.on_event(key_mod(KeyCode::Right, KeyModifiers::ALT));
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(app.focus, Pane::Timeline);
    app.on_event(key_mod(KeyCode::Char('1'), KeyModifiers::ALT));
    assert_eq!(app.focus, Pane::Sidebar);
    app.on_event(key(KeyCode::Tab));
    assert_eq!(app.focus, Pane::Timeline);
    app.on_event(key(KeyCode::BackTab));
    assert_eq!(app.focus, Pane::Sidebar);
}

#[test]
fn ctrl_c_clears_the_draft_and_ctrl_q_quits() {
    let (mut app, _) = drawn();
    type_text(&mut app, "draft");
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.composer.is_empty() && !app.should_quit);
    app.on_event(key_mod(KeyCode::Char('Q'), KeyModifiers::CONTROL));
    assert!(app.should_quit);
}
