use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::format::Outgoing;
use crate::matrix::{RoomCategory, RoomSummary};
use crate::modal::RecoveryForm;
use crate::model::{ItemRef, OWN_NAME};
use crate::storage::Key;
use crate::ui;

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn test_probes() -> Box<dyn Probes> {
    Box::new(crate::probes::TestProbes::default())
}

/// Files, with the user's themes in `dir`.
pub(super) fn themes_in(dir: PathBuf) -> Box<dyn Storage> {
    Box::new(crate::storage::FsStorage::default().with_themes(dir))
}

#[test]
fn recent_emoji_loads_at_login_drops_other_account_and_steps_categories_in_both_flows() {
    use crate::emoji::{EmojiCategory, RecentEmoji, RecentEntry};
    use crate::storage::MemStorage;

    let storage = MemStorage::default();
    let mut alice_saved = RecentEmoji::for_owner("@alice:example.org");
    alice_saved.record_unicode("🐙");
    alice_saved.save(&storage);

    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    app.bookmarks.stored = true;
    // Before login, nothing is loaded into memory.
    assert!(app.recent_emoji.entries().is_empty());

    // Login as Alice loads Alice's stored recent emoji.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert_eq!(
        app.recent_emoji.entries(),
        &[RecentEntry::Unicode {
            emoji: "🐙".to_owned(),
        }]
    );

    // Session ends without logging out, then Bob logs into the same profile:
    // Alice's recent emoji are dropped, never shown to Bob.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.recent_emoji.entries().is_empty());
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@bob:example.org".into(),
    });
    assert!(app.recent_emoji.entries().is_empty());

    // Category chords (Alt-←/→ and Shift-←/→) work in both composer and reaction flows.
    let alt_left = InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
    let alt_right = InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
    let shift_left = InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    let shift_right = InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));

    // Composer flow (no custom packs, no recent yet -> starts at SmileysAndEmotion, wraps Flags <-> Smileys).
    app.rooms = demo_rooms();
    app.perform(Action::OpenEmoji);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.react_to.is_none() && p.category == EmojiCategory::SmileysAndEmotion
    ));
    app.on_event(alt_right.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::PeopleAndBody
    ));
    app.on_event(shift_right.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::AnimalsAndNature
    ));
    app.on_event(shift_left.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::PeopleAndBody
    ));
    app.on_event(alt_left.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
    ));
    app.on_event(alt_left.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Flags
    ));
    // Picking from composer saves Bob's own recent list (overwriting Alice's file).
    app.on_event(key(KeyCode::Enter));
    let bob_reloaded = RecentEmoji::load(&storage, "@bob:example.org");
    assert_eq!(bob_reloaded.entries().len(), 1);
    assert!(
        RecentEmoji::load(&storage, "@alice:example.org")
            .entries()
            .is_empty()
    );

    // Reaction flow: `r` opens QuickReact; `+` morphs into full picker (with Recent first).
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.perform(Action::React);
    assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
    app.on_event(key(KeyCode::Char('+')));
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.react_to.is_some() && p.category == EmojiCategory::Recent
    ));
    app.on_event(shift_right);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
    ));
    app.on_event(alt_left);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Recent
    ));
    app.on_event(shift_left);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Flags
    ));
    app.on_event(alt_right);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Recent
    ));
}

/// What the app keeps (settings, themes, notes, saved messages) it reads and
/// writes through its storage alone: one without files does as well.
#[test]
fn what_the_app_keeps_goes_through_its_storage() {
    use crate::storage::MemStorage;
    let storage = MemStorage::default();
    storage.put(&Key::Theme("mine".into()), b"[palette]\n");
    storage.put(&Key::Notes, b"kept from before");
    storage.put(
        &Key::Saved,
        br#"{"version":1,"owner":"@someone:example.org","items":[]}"#,
    );
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    assert!(app.theme_names.contains(&"mine".to_owned()));
    app.set_theme("mine");
    assert_eq!(app.theme.name, "mine");

    // As in the demo: settings change, nothing is written.
    app.change_setting(Setting::Mouse, 0);
    assert!(!storage.exists(&Key::Config));
    app.config_stored = true;
    app.change_setting(Setting::Mouse, 0);
    let config = String::from_utf8(storage.read(&Key::Config).unwrap().unwrap()).unwrap();
    assert!(config.contains("mouse = "), "{config}");
    app.apply_theme("mine".to_owned());
    assert_eq!(Config::load_from(&storage).unwrap().theme, "mine");

    // `keep_notes` is off: what was kept goes.
    app.keep_notes_stored(PathBuf::new());
    assert!(!storage.exists(&Key::Notes));
    // Another account's list is set aside, not shown.
    app.bookmarks.stored = true;
    app.load_saved("@me:example.org");
    assert!(app.toast.as_ref().unwrap().0.contains("another account"));
    assert_eq!(
        storage.names(),
        ["config", "saved.other-account", "theme/mine"]
    );
}

/// The machine is asked what it has at start, and again for the one thing a
/// setting changes (or an action needs), never looked at by the app itself; where
/// nothing is there, the settings say so.
#[test]
fn the_machine_is_asked_through_the_probes_at_start_and_when_a_setting_changes() {
    let probes = crate::probes::Asked::default();
    let asked = std::rc::Rc::clone(&probes.asked);
    let take = || std::mem::take(&mut *asked.borrow_mut());
    let config = Config::default();
    let mut app = App::new_in_scheme(
        &config,
        Box::new(crate::storage::MemStorage::default()),
        Box::new(probes),
        None,
        ColorScheme::Dark,
    );
    let mut at_start = take();
    at_start.sort_unstable();
    assert_eq!(
        at_start,
        [
            "no_color",
            "notify_auto",
            "player",
            "recorder",
            "ssh",
            "summary",
            "transcriber",
            "translator",
            "truecolor"
        ]
    );
    assert_eq!(app.setting_value(Setting::AudioPlayer), "auto: none found");
    assert_eq!(
        app.setting_value(Setting::AudioRecorder),
        "auto: no microphone found"
    );
    assert_eq!(app.setting_value(Setting::TranslateCommand), "(not set)");
    assert_eq!(app.setting_value(Setting::SummaryCommand), "not set");
    assert!(
        app.setting_value(Setting::TranscribeCommand)
            .starts_with("auto: ")
    );

    app.set_audio_player("mpv");
    assert_eq!(take(), ["player"]);
    assert_eq!(app.setting_value(Setting::AudioPlayer), "mpv (not found)");
    app.set_audio_recorder("auto");
    assert_eq!(take(), ["recorder"]);
    app.set_transcribe_command("whisper");
    assert_eq!(take(), ["transcriber"]);
    app.set_transcribe_model("model.bin");
    assert_eq!(take(), ["transcriber"]);
    app.set_translate_command("translate {lang}");
    assert_eq!(take(), ["translator"]);
    assert_eq!(
        app.setting_value(Setting::TranslateCommand),
        "translate {lang} (not found)"
    );
    app.set_summary_command("summarise");
    assert_eq!(take(), ["summary"]);
    app.set_translate_language("de");
    app.change_setting(Setting::Mouse, 0);
    assert!(take().is_empty(), "other settings ask nothing");

    app.request_editor();
    assert_eq!(take(), ["editor"]);
    app.request_paste_picture();
    assert_eq!(take(), ["clipboard_tools"]);
    app.modal = None;
    app.open_doctor();
    assert_eq!(take(), ["environment"]);
    // Catching up looks for the program again: it may have come since.
    app.modal = None;
    app.perform(Action::CatchUp);
    assert_eq!(take(), ["summary"]);
}

pub(super) fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, mods))
}

/// Alt-↑: from the composer to the newest message, whatever the composer holds.
pub(super) fn alt_up() -> InputEvent {
    key_mod(KeyCode::Up, KeyModifiers::ALT)
}

pub(super) fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

pub(super) fn click(column: u16, row: u16) -> InputEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), column, row)
}

/// An app that has been drawn once at 100x30, so the hit map is filled.
pub(super) fn drawn() -> (App, Terminal<TestBackend>) {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal)
}

pub(super) fn redraw(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

/// Finds the screen position of `needle` in the last frame.
pub(super) fn find(terminal: &Terminal<TestBackend>, needle: &str) -> (u16, u16) {
    let screen = format!("{}", terminal.backend());
    for (row, line) in screen.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            // Line starts with a quote character from the Display impl.
            let col = crate::text::width(&line[..byte]) - 1;
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{screen}");
}

#[test]
fn clicking_a_room_opens_it_and_focuses_the_composer() {
    let (mut app, terminal) = drawn();
    let (col, row) = find(&terminal, "design");
    assert_eq!(app.rooms[4].unread, 5);
    app.on_event(click(col, row));
    assert_eq!(app.rooms[app.active].name, "design");
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.rooms[4].unread, 0);
}

#[test]
fn clicking_panes_moves_focus() {
    let (mut app, terminal) = drawn();
    let (col, row) = find(&terminal, "Favourites");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Sidebar);
    let (col, row) = find(&terminal, "Has anyone tried");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(0));
    let (col, row) = find(&terminal, "Type a message");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);
}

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

/// The demo's first room with these messages instead: `(own, text)`.
pub(super) fn with_messages(messages: &[(bool, &str)]) -> App {
    let (mut app, _) = drawn();
    app.rooms[0].messages = messages
        .iter()
        .enumerate()
        .map(|(n, (own, body))| Message {
            id: n.to_string(),
            sender: if *own { OWN_NAME } else { "ann" }.to_owned(),
            body: (*body).to_owned(),
            own: *own,
            ..Message::default()
        })
        .collect();
    app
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

/// The rooms of `connected`, with no chat open and nothing waiting to be read
/// from the worker's side.
pub(super) fn closed() -> (
    App,
    Terminal<TestBackend>,
    tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
) {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    drain(&mut commands);
    (app, terminal, commands)
}

pub(super) fn open_id(app: &App) -> Option<&str> {
    app.room().map(|room| room.id.as_str())
}

#[test]
fn status_hints_are_clickable() {
    let (mut app, mut terminal) = drawn();
    app.on_event(alt_up());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "reply");
    app.on_event(click(col, row));
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
    assert_eq!(app.focus, Pane::Composer);
}

#[test]
fn narrow_mode_has_a_rooms_button() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(50, 20)).unwrap();
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "rooms");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Sidebar);
}

pub(super) fn alt(c: char) -> InputEvent {
    key_mod(KeyCode::Char(c), KeyModifiers::ALT)
}

#[test]
fn emoji_picker_inserts_at_the_cursor() {
    let (mut app, mut terminal) = drawn();
    type_text(&mut app, "ab");
    app.on_event(key(KeyCode::Left));
    app.on_event(alt('e'));
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    // Typing searches; Enter takes the first match and closes.
    type_text(&mut app, "thumbsup");
    assert_eq!(app.composer.text(), "ab");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "a👍b");
    assert_eq!(app.focus, Pane::Composer);

    // Arrow keys move through the grid: RECENT has 👍, so Down enters SMILEYS & EMOTION
    // (skipping section headers) before Right/Down/Left picks row 1 col 0 of Smileys.
    app.on_event(alt('e'));
    redraw(&mut app, &mut terminal);
    let columns = match &app.modal {
        Some(Modal::Emoji(picker)) => {
            assert_eq!(picker.recent_len(), 1);
            picker.columns
        }
        _ => unreachable!(),
    };
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Right));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    let expected = emojis::Group::SmileysAndEmotion
        .emojis()
        .nth(columns)
        .unwrap()
        .as_str();
    assert_eq!(app.composer.text(), format!("a👍{expected}b"));

    // Esc closes without inserting.
    app.on_event(alt('e'));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), format!("a👍{expected}b"));
}

/// In the terminal Shift keeps the window open, which stands above the message box.
#[test]
fn with_shift_the_emoji_window_stays_and_marks_what_was_picked() {
    let (mut app, mut terminal) = drawn();
    app.on_event(alt('e'));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "😃");
    let InputEvent::Mouse(mut press) = click(col, row) else {
        unreachable!()
    };
    press.modifiers = KeyModifiers::SHIFT;
    app.on_event(InputEvent::Mouse(press));
    redraw(&mut app, &mut terminal);
    let Some(Modal::Emoji(picker)) = &app.modal else {
        panic!("the window is closed");
    };
    assert!(matches!(
        picker.selected(),
        Some(crate::modal::Pick::Unicode(emoji)) if emoji.as_str() == "😃"
    ));
    assert_eq!(find(&terminal, "😃"), (col, row), "the grid stays");
    assert_eq!(app.composer.text(), "😃");
    // The box below shows it already.
    let area = app.composer_view.area;
    assert_eq!(terminal.backend().buffer()[(area.x, area.y)].symbol(), "😃");
    // Enter goes on from there.
    app.on_event(key_mod(KeyCode::Enter, KeyModifiers::SHIFT));
    assert!(app.modal.is_some());
    assert_eq!(app.composer.text(), "😃😃");
}

#[test]
fn emoji_picker_by_mouse() {
    let (mut app, mut terminal) = drawn();
    let (col, row) = find(&terminal, "🙂");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "😃");
    app.on_event(click(col, row));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "😃");

    // Clicking outside closes it; clicks do not reach what is underneath.
    app.on_event(alt('e'));
    redraw(&mut app, &mut terminal);
    app.on_event(click(5, 5));
    assert!(app.modal.is_none());
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.active, 0);
}

pub(super) fn summary(
    id: &str,
    name: &str,
    category: RoomCategory,
    notifications: u64,
) -> RoomSummary {
    RoomSummary {
        encrypted: false,
        id: id.into(),
        name: name.into(),
        category,
        notifications,
        preview: None,
        server_notifications: notifications,
        mention: false,
        mentions: 0,
        unread: notifications > 0,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: category == RoomCategory::Person,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

#[test]
fn login_flow() {
    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    app.rooms.clear();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    redraw(&mut app, &mut terminal);
    // Homeserver is prefilled; replace it, then fill in the rest.
    for _ in 0.."matrix.org".len() {
        app.on_event(key(KeyCode::Backspace));
    }
    type_text(&mut app, "example.org");
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "alice");
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "secret");
    app.on_event(key(KeyCode::Enter));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("login form closed early");
    };
    assert_eq!(
        (form.homeserver.as_str(), form.username.as_str()),
        ("example.org", "alice")
    );
    assert!(form.busy.is_some());
    // The password is not kept around after submitting.
    assert!(form.password.is_empty());
    // Input is locked while busy.
    type_text(&mut app, "x");
    redraw(&mut app, &mut terminal);

    app.on_matrix(MatrixEvent::LoginFailed("wrong password".into()));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("login form closed on failure");
    };
    assert!(form.busy.is_none());
    assert_eq!(form.error.as_deref(), Some("wrong password"));
    redraw(&mut app, &mut terminal);
    find(&terminal, "wrong password");

    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.modal.is_none());
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    // The login was typed a moment ago: asked at the pause.
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    arm_recovery(&mut app);
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(MatrixEvent::RecoverResult(Err("bad key".into())));
    redraw(&mut app, &mut terminal);
    find(&terminal, "bad key");
    app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
    assert!(app.modal.is_none());
    // Asked once per session only.
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(app.modal.is_none());

    // A new login starts clean and asks again, once the emoji picker and the help
    // are closed (it waits for them, as for the typing); Ctrl-Z still works behind a
    // popup.
    type_text(&mut app, "left over");
    app.on_matrix(MatrixEvent::NeedLogin {
        reason: Some("expired".into()),
    });
    assert!(app.composer.is_empty() && app.rooms.is_empty() && app.user_id.is_none());
    app.on_event(key_mod(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.suspend_requested);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_event(alt('e'));
    app.help_open = true;
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    assert!(app.help_open);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("Unlock encrypted history"));
    // The emoji picker closes; the help is still open.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(app.help_open);
    pause_typing(&mut app);
    assert!(app.modal.is_none());
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("Unlock encrypted history"));
    // The help closes too: now it is asked.
    app.on_event(key(KeyCode::Esc));
    assert!(!app.help_open);
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    redraw(&mut app, &mut terminal);
    find(&terminal, "Unlock encrypted history");
    type_text(&mut app, "abc");
    app.on_event(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let Some(Modal::Recovery(form)) = &app.modal else {
        unreachable!()
    };
    assert!(form.key.is_empty());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Later");
    app.on_event(click(col, row));
    assert!(app.modal.is_none());
}

/// A recovery the user asked for (the window opened from the keys or the
/// verification popup, before any prompt) counts as the session's prompt: a
/// "needs the key" coming after it succeeded does not open the window again.
#[test]
fn a_recovery_that_succeeded_is_not_asked_for_again() {
    let (mut app, _terminal) = drawn();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.open_modal(Modal::Recovery(RecoveryForm::default()));
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
    assert!(app.modal.is_none());
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(app.modal.is_none());
}

/// The user paused typing (rather than waiting for it), and the tick saw it.
fn pause_typing(app: &mut App) {
    app.after_a_pause();
    app.on_tick();
}

/// The guard time of the recovery key popup that opened by itself is over (rather
/// than waited for).
fn arm_recovery(app: &mut App) {
    if let Some(Modal::Recovery(form)) = &mut app.modal {
        form.armed_at = Instant::now().checked_sub(crate::verify::GUARD);
    }
}

/// The recovery key popup does not open in the middle of typing (what is typed
/// would go into its key field, and an Enter would send it as a key): it waits for
/// the pause, and so does a room given on the command line.
#[test]
fn the_recovery_key_is_asked_for_at_a_pause_in_the_typing() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    drain(&mut commands);
    assert_eq!(app.focus, Pane::Composer);
    type_text(&mut app, "Lounge");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(app.modal.is_none());
    // A room given on the command line waits too: the key comes first.
    app.startup_target = Some("!b:example.org".into());
    type_text(&mut app, " plans");
    app.on_tick();
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "Lounge plans");
    assert!(app.startup_target.is_some());
    // The Enter sends the message, not a key.
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.is_empty());
    let sent = drain(&mut commands);
    assert!(!sent.iter().any(|command| command == "Recover"), "{sent:?}");
    app.on_tick();
    assert!(app.modal.is_none());

    // The pause: asked now, with an empty key field.
    pause_typing(&mut app);
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("not asked at the pause: {:?}", app.modal);
    };
    assert!(form.key.is_empty());
    redraw(&mut app, &mut terminal);
    find(&terminal, "Unlock");
    assert!(app.startup_target.is_some());
    // Later: the room given opens, and the popup is not asked again this session.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(app.startup_target.is_none());
    assert_eq!(app.room_id().as_deref(), Some("!b:example.org"));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(app.modal.is_none());
    assert!(!app.recovery_due);

    // Not over another popup, nor the login form: it waits for them to close.
    let (mut app, _terminal, _commands) = connected();
    app.on_event(key(KeyCode::F(2)));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    let (mut app, _terminal, _commands) = connected();
    app.modal = Some(Modal::Login(LoginForm::default()));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Login(_))));

    // A device that got its keys before the pause (by a verification) is not
    // asked.
    let (mut app, _terminal, _commands) = connected();
    type_text(&mut app, "hi");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::Ready));
    pause_typing(&mut app);
    assert!(app.modal.is_none());
    // Nor is the next session, for news of the one that ended.
    type_text(&mut app, "hi");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    pause_typing(&mut app);
    assert!(app.modal.is_none());
}

/// Nor does it open over a message that is not sent yet, however long the pause. A room given
/// on the command line does not wait for that.
#[test]
fn the_recovery_key_is_asked_for_once_the_message_is_sent() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    type_text(&mut app, "shall we meet at ");
    pause_typing(&mut app);
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_tick();
    assert!(app.modal.is_none(), "{:?}", app.modal);
    type_text(&mut app, "eight?");
    assert_eq!(app.composer.text(), "shall we meet at eight?");
    drain(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.is_empty());
    let sent = drain(&mut commands);
    assert!(!sent.iter().any(|command| command == "Recover"), "{sent:?}");
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));

    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    type_text(&mut app, "a draft");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.startup_target = Some("!b:example.org".into());
    app.maybe_open_startup_target();
    assert_eq!(app.room_id().as_deref(), Some("!a:example.org"));
    app.verify.last_key = None;
    app.maybe_open_startup_target();
    assert_eq!(app.room_id().as_deref(), Some("!b:example.org"));
}

/// An Enter (or a click on Unlock) right as the popup opened by itself was meant
/// for what was there before: it sends nothing. After the guard time it does.
#[test]
fn an_enter_right_as_the_recovery_prompt_opens_sends_no_key() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    // Nobody typing: at once.
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, " Unlock ");
    app.on_event(click(col + 1, row));
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("the popup closed: {:?}", app.modal);
    };
    assert!(!form.busy);
    assert_eq!(form.key.as_str(), "EsTc 1234");
    assert!(form.armed_at.is_some_and(|at| at > Instant::now()));
    // Its guard time is the set-up offer's.
    assert!(!RecoveryForm::prompted().armed());
    assert!(
        RecoveryForm::prompted()
            .armed_at
            .is_some_and(|at| at <= Instant::now() + crate::verify::GUARD)
    );

    arm_recovery(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(commands_sent(&mut commands), ["Recover"]);
    assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
}

/// Opened by hand ("Verify this device" from the palette or the status line, with
/// no other device to ask) the popup is there at once, typing or not, and Unlock
/// counts at once: the user asked for it.
#[test]
fn the_recovery_key_popup_opened_by_hand_is_there_at_once() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Security(crate::matrix::Security {
        device: crate::matrix::DeviceTrust::Unverified,
        identity: crate::matrix::Identity::Present,
        other_devices: false,
        recovery: RecoveryStatus::NeedsKey,
        ..Default::default()
    }));
    type_text(&mut app, "draft");
    assert!(app.verify.typing());
    drain(&mut commands);
    app.perform(Action::StartVerification);
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("not opened by hand: {:?}", app.modal);
    };
    assert!(form.armed_at.is_none() && form.armed());
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(commands_sent(&mut commands), ["Recover"]);
    // A "needs the key" arriving while it is open does not open a second one
    // later.
    app.on_matrix(MatrixEvent::RecoverResult(Err("bad key".into())));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(app.modal.is_none(), "{:?}", app.modal);
}

/// The worker can be a while at it (it sees to it that this device is signed): the window
/// can be closed and the app quit meanwhile, and what came of the key is told all the same.
#[test]
fn the_recovery_key_popup_can_be_closed_while_the_key_is_at_work() {
    for (result, told) in [
        (Ok(Recovered::All), "Encrypted history unlocked"),
        (Err("bad key".to_owned()), "Recovery failed: bad key"),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
        drain(&mut commands);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        redraw(&mut app, &mut terminal);
        find(&terminal, "Still unlocking your encrypted history");
        app.on_matrix(MatrixEvent::RecoverResult(result));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        redraw(&mut app, &mut terminal);
        find(&terminal, told);
    }
    // Quitting from the window itself.
    let (mut app, _terminal, _commands) = connected();
    app.open_modal(Modal::Recovery(RecoveryForm::default()));
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key_mod(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(app.should_quit);
}

/// The names of the commands sent, without what they are about.
fn names_sent(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    commands_sent(commands)
        .iter()
        .map(|said| said.split('(').next().unwrap_or_default().to_owned())
        .collect()
}

/// A login under way, stopped with Esc after it had begun to be saved.
fn login_stopped_too_late() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.perform(Action::LoginBrowser);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(names_sent(&mut commands), ["LoginBrowser", "CancelLogin"]);
    (app, commands)
}

#[test]
fn a_login_stopped_too_late_goes_on_and_says_so() {
    let (mut app, mut commands) = login_stopped_too_late();
    // The form was free for a moment, and another login asked for: the worker did not
    // take it.
    app.perform(Action::LoginBrowser);
    assert_eq!(names_sent(&mut commands), ["LoginBrowser"]);
    app.on_matrix(MatrixEvent::LoginTooLateToStop);

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    redraw(&mut app, &mut terminal);
    find(
        &terminal,
        "This login cannot be stopped any more; it is over in",
    );
    assert!(!screen_text(&terminal).contains("Esc cancel"));
    // No key and no button does anything until it is done.
    assert!(!app.has_dismissible_overlay());
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('x')] {
        app.on_event(key(code));
    }
    app.perform(Action::LoginSubmit);
    app.perform(Action::LoginBrowser);
    app.perform(Action::LoginQr);
    assert!(names_sent(&mut commands).is_empty());
    redraw(&mut app, &mut terminal);
    find(
        &terminal,
        "This login cannot be stopped any more; it is over in",
    );
    let mut phone = Terminal::new(TestBackend::new(36, 23)).unwrap();
    redraw(&mut app, &mut phone);
    find(&phone, "This login cannot be stopped");
    find(&phone, "any more; it is over in a");

    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.modal.is_none());
    let toast = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert_eq!(
        toast,
        Some("It was too late to stop: this device is logged in")
    );
}

#[test]
fn a_login_stopped_too_late_that_fails_gives_the_form_back() {
    let (mut app, mut commands) = login_stopped_too_late();
    // A login by a code asked for meanwhile is not left running unseen either.
    app.perform(Action::LoginQr);
    app.on_matrix(MatrixEvent::LoginTooLateToStop);
    assert_eq!(names_sent(&mut commands), ["LoginQr", "CancelLogin"]);
    app.on_matrix(MatrixEvent::LoginFailed("the disk is full".into()));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert!(form.busy.is_none() && form.code.is_none());
    assert_eq!(form.error.as_deref(), Some("the disk is full"));
    app.perform(Action::LoginBrowser);
    assert_eq!(names_sent(&mut commands), ["LoginBrowser"]);
}

#[test]
fn reauth_flow_keeps_identity_fixed_and_submits_reauth() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let (mut app, _terminal, mut commands) = connected();
    while commands.try_recv().is_ok() {}

    let pw_target = ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Password,
        client_id: None,
    };
    app.on_matrix(MatrixEvent::NeedReauth {
        target: pw_target,
        reason: "Your session expired.".into(),
    });
    assert!(matches!(app.modal, Some(Modal::Login(_))));

    // Typing goes straight to password; fixed homeserver & account stay untouched even on Tab.
    type_text(&mut app, "secretpw");
    app.on_event(key(KeyCode::Tab));
    {
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("expected Login modal");
        };
        assert!(form.is_reauth());
        assert_eq!(form.homeserver, "https://example.org");
        assert_eq!(form.username, "@alice:example.org");
        assert_eq!(form.password, "secretpw");
        assert_eq!(form.focus, crate::modal::LoginForm::PASSWORD_BUTTON);
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        commands.try_recv().unwrap(),
        MatrixCmd::ReauthPassword { password } if password.as_str() == "secretpw"
    ));

    // Failure keeps re-authenticate mode open so the user can retry.
    app.on_matrix(MatrixEvent::LoginFailed("wrong password".into()));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("expected Login modal");
    };
    assert!(form.is_reauth());
    assert_eq!(form.error.as_deref(), Some("wrong password"));

    // Browser re-auth immediately focuses the browser button and dispatches ReauthBrowser.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://sso.example.org".into(),
            user_id: "@alice:sso.example.org".into(),
            device_id: "DEV2".into(),
            kind: ReauthKind::Browser,
            client_id: Some("cid-1".into()),
        },
        reason: "Your session expired.".into(),
    });
    app.after_a_pause();
    type_text(&mut app, "ignored");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        commands.try_recv().unwrap(),
        MatrixCmd::ReauthBrowser
    ));
}

/// An app connected to a fake worker, with two joined rooms and one invitation.
pub(super) fn connected() -> (
    App,
    Terminal<TestBackend>,
    tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
) {
    let (mut app, mut terminal) = drawn();
    let (handle, commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Invite, 0),
    ]));
    redraw(&mut app, &mut terminal);
    (app, terminal, commands)
}

pub(super) fn drain(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        seen.push(command.describe());
    }
    seen
}

pub(super) fn remote(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("$ev{id}"))),
        sender: sender.into(),
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        own: sender == "me",
        ..Message::default()
    }
}

pub(super) fn timeline(app: &App, messages: Vec<Message>) -> MatrixEvent {
    MatrixEvent::Timeline {
        room_id: app.rooms[app.active].id.clone(),
        generation: app.generation,
        messages,
        reached_start: false,
        detached: None,
    }
}

/// Some apps leave the account's main key out of its recovery. The key opens the messages
/// then, and this device is still not verified: without a word the user would enter it
/// again and again.
#[test]
fn a_recovery_key_without_the_main_key_says_so() {
    for (recovered, more) in [(Recovered::All, false), (Recovered::NotTheMainKey, true)] {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::RecoverResult(Ok(recovered)));
        redraw(&mut app, &mut terminal);
        find(
            &terminal,
            if more {
                "Unlocked, but verify this device too"
            } else {
                "Encrypted history unlocked"
            },
        );
        let (note, _) = app.toast.as_ref().unwrap();
        assert_eq!(note.contains("does not hold your account's main key"), more);
    }
}

#[test]
fn actions_become_commands_when_connected() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(timeline(
        &app,
        vec![remote("1", "ann", "theirs"), remote("2", "me", "mine")],
    ));
    drain(&mut commands);
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('r')));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Delete));
    // The reaction picker asks for the image packs, for their custom emoji.
    assert_eq!(
        drain(&mut commands),
        [
            "EnsureEmotePacks(has_room: true)",
            "ToggleReaction(!a)",
            "Redact(!a)"
        ]
    );
    // Nothing changes locally; the worker's next update shows the result.
    assert_eq!(app.rooms[0].messages.len(), 2);

    // Unknown commands are refused and the draft is kept.
    app.on_event(key(KeyCode::Esc));
    type_text(&mut app, "/nosuchcommand x");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    assert_eq!(app.composer.text(), "/nosuchcommand x");
    assert!(app.toast.is_some());
    app.composer.take();

    // Typing notices and failures reach the screen.
    app.on_matrix(MatrixEvent::Typing {
        generation: app.generation,
        names: vec!["ann".into()],
    });
    app.on_matrix(MatrixEvent::ActionFailed("Could not send: offline".into()));
    redraw(&mut app, &mut terminal);
    find(&terminal, "ann is typing");
    find(&terminal, "Could not send: offline");

    // Invitations: no sending, but accept and decline work by click.
    app.open_room(2);
    drain(&mut commands);
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Accept");
    app.on_event(click(col, row));
    assert_eq!(drain(&mut commands), ["Join(!i)"]);
    // Once joined, its history is requested.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Room, 0),
    ]));
    assert!(drain(&mut commands).contains(&"OpenRoom(!i)".to_owned()));
}

/// Draws a frame and runs what follows a draw, like the event loop does.
pub(super) fn frame(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    redraw(app, terminal);
    app.after_draw();
}

pub(super) fn marked_read(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> usize {
    drain(commands)
        .iter()
        .filter(|c| c.starts_with("MarkRead"))
        .count()
}

#[test]
fn merge_saved_draft_preserves_cursor_toast_marks_and_slash_commands() {
    // 1. Cursor stays at `draft.len() + 2 + old_cursor`, toast is shown, and an
    //    accepted mention in the typed text resolves at its shifted offset rather
    //    than binding to the same word in the saved draft.
    let (mut app, _terminal) = drawn();
    let (handle, _commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    type_text(&mut app, "ping Alice now");
    app.complete
        .marks
        .push(crate::complete::MentionMark::user("Alice", "@alice:example.org").with_at(Some(5)));
    // Move cursor left 4 bytes (" now") so old_cursor = 10 ("ping Alice| now").
    for _ in 0..4 {
        app.on_event(key(KeyCode::Left));
    }
    assert_eq!(app.composer.cursor(), 10);
    app.rooms[1].draft = "Alice said hi".to_owned();
    app.toast = None;

    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!k");
    assert_eq!(app.composer.text(), "Alice said hi\n\nping Alice now");
    assert_eq!(app.composer.cursor(), "Alice said hi".len() + 2 + 10);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("saved draft")),
        "expected merge toast, got {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );
    let outgoing = app.format_outgoing(app.composer.text());
    let Outgoing::Text {
        html: Some(html),
        mentions: Some(mentions),
        ..
    } = outgoing
    else {
        panic!("expected linked mention, got {outgoing:?}");
    };
    assert!(mentions.user_ids.iter().any(|u| u == "@alice:example.org"));
    assert!(
        html.contains("<p>Alice said hi</p>")
            && html
                .contains("ping <a href=\"https://matrix.to/#/@alice:example.org\">Alice</a> now"),
        "accepted mention must resolve in typed part, got: {html}"
    );

    // 2a. An unanchored (`at: None`) mark in typed text must bind to the typed part,
    //     not to an earlier matching word in the draft part.
    app.rooms.clear();
    app.composer.set_text("");
    app.clear_completion_marks();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    type_text(&mut app, "tell Alice");
    app.complete.marks.push(crate::complete::MentionMark::user(
        "Alice",
        "@alice:example.org",
    ));
    app.rooms[1].draft = "Alice said hi".to_owned();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
    ]));
    let Outgoing::Text {
        html: Some(html), ..
    } = app.format_outgoing(app.composer.text())
    else {
        panic!("expected html");
    };
    assert!(
        html.contains("<p>Alice said hi</p>")
            && html.contains("tell <a href=\"https://matrix.to/#/@alice:example.org\">Alice</a>"),
        "unanchored typed mark must not bind into draft part, got: {html}"
    );

    // 2b. A stale unanchored (`at: None`) mark whose needle is only in the draft part
    //     must NOT bind to the draft part.
    app.rooms.clear();
    app.composer.set_text("");
    app.clear_completion_marks();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    type_text(&mut app, "tell Bob");
    app.complete.marks.push(crate::complete::MentionMark::user(
        "Alice",
        "@alice:example.org",
    ));
    app.rooms[1].draft = "Alice said hi".to_owned();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
    ]));
    let outgoing = app.format_outgoing(app.composer.text());
    let Outgoing::Text { mentions, .. } = outgoing else {
        panic!("expected text, got {outgoing:?}");
    };
    assert!(
        mentions.is_none(),
        "stale typed mark must not bind to draft part, got {mentions:?}"
    );

    // 3a. A typed `/command` (room command `/help`) keeps the saved draft aside, runs
    //     normally on Enter, and restores the saved draft afterwards.
    app.rooms.clear();
    app.composer.set_text("");
    app.clear_completion_marks();
    app.help_open = false;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    type_text(&mut app, "/help");
    app.rooms[1].draft = "remember milk".to_owned();
    app.toast = None;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.composer.text(), "/help");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("aside")),
        "expected aside toast, got {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );
    app.perform(Action::Send);
    assert!(app.help_open, "/help command must execute");
    assert_eq!(app.composer.text(), "remember milk");

    // 3b. A typed `/me` command with a stored draft keeps the stored draft aside,
    //     sends only the emote, restores the draft, and never wipes the store.
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    type_text(&mut app, "/me waves");
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!a",
        "Alpha",
        RoomCategory::Room,
        0,
    )]));
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".into(),
        thread: None,
        text: "keep me".into(),
    });
    assert_eq!(app.composer.text(), "/me waves");
    app.save_idle_draft(Duration::ZERO);
    let cmds = drain(&mut commands);
    assert!(
        !cmds.iter().any(|c| c.starts_with("SaveDraft")),
        "idle save must not overwrite stored draft with /command: {cmds:?}"
    );
    app.on_event(key(KeyCode::Enter));
    let mut sent_emote = false;
    let mut cleared_draft = false;
    while let Ok(cmd) = commands.try_recv() {
        match cmd {
            MatrixCmd::Send {
                message: Outgoing::Emote { plain, .. },
                ..
            } => {
                assert_eq!(plain, "waves");
                sent_emote = true;
            }
            MatrixCmd::SaveDraft { text, .. } if text.is_empty() => {
                cleared_draft = true;
            }
            _ => {}
        }
    }
    assert!(sent_emote, "/me waves must send as an emote");
    assert!(
        !cleared_draft,
        "sending /me must not forget the aside draft"
    );
    assert_eq!(app.composer.text(), "keep me");

    // 3c. Pressing Esc on a carried `/command` cancels it and restores the aside draft.
    let (mut app, _terminal) = drawn();
    let (handle, _commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    type_text(&mut app, "/join #later");
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!a",
        "Alpha",
        RoomCategory::Room,
        0,
    )]));
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".into(),
        thread: None,
        text: "back on esc".into(),
    });
    assert_eq!(app.composer.text(), "/join #later");
    app.on_event(key(KeyCode::Esc));
    assert!(!app.chat_closed);
    assert_eq!(app.composer.text(), "back on esc");
}

#[test]
fn aside_draft_marks_stay_with_aside_draft_not_command() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
    // Suppose `!k` already had an in-memory draft with a mention mark for Alice.
    app.rooms[1].draft = "ping Alice".to_owned();
    app.complete
        .marks
        .push(crate::complete::MentionMark::user("Alice", "@alice:example.org").with_at(Some(5)));
    app.save_room_marks("!k");

    // User is on pending `!i` and types a `/me` command mentioning "Alice" as plain text.
    type_text(&mut app, "/me waves at Alice");
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
        summary("!other", "Other", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!k");
    assert_eq!(app.composer.text(), "/me waves at Alice");

    // Leave `!k` and come back: the aside draft's mention mark must NOT attach to `/me`.
    app.open_room(2);
    app.open_room(1);
    assert_eq!(app.composer.text(), "/me waves at Alice");
    let Outgoing::Emote { mentions, .. } = app.format_outgoing(app.composer.text()) else {
        panic!("expected emote");
    };
    assert!(
        mentions.is_none(),
        "aside draft's mention marks must not land on the command: {mentions:?}"
    );

    // Sending `/me waves at Alice` sends no mention and restores "ping Alice" WITH its mark.
    let _ = drain(&mut commands);
    app.perform(Action::Send);
    let mut emote_mentions = None;
    while let Ok(cmd) = commands.try_recv() {
        if let MatrixCmd::Send {
            message: Outgoing::Emote { mentions, .. },
            ..
        } = cmd
        {
            emote_mentions = Some(mentions);
        }
    }
    assert!(
        matches!(emote_mentions, Some(None)),
        "expected emote with no mentions, got {emote_mentions:?}"
    );
    assert_eq!(app.composer.text(), "ping Alice");
    let Outgoing::Text {
        html: Some(html),
        mentions: Some(restored_mentions),
        ..
    } = app.format_outgoing(app.composer.text())
    else {
        panic!("restored aside draft must keep its mention mark");
    };
    assert!(
        restored_mentions
            .user_ids
            .iter()
            .any(|u| u == "@alice:example.org")
    );
    assert!(
        html.contains("<a href=\"https://matrix.to/#/@alice:example.org\">Alice</a>"),
        "{html}"
    );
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
fn wheel_scrolls_the_pane_under_the_pointer_without_focusing_it() {
    let (mut app, mut terminal) = drawn();
    let (col, row) = find(&terminal, "Has anyone tried");
    app.on_event(mouse(MouseEventKind::ScrollUp, col, row));
    assert_eq!(app.timeline.scroll, WHEEL_LINES);
    assert_eq!(app.focus, Pane::Composer);
    // Drawing clamps the scroll to what exists.
    redraw(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, 0);
}

#[test]
fn dragging_the_splitter_resizes_the_sidebar() {
    let (mut app, mut terminal) = drawn();
    let edge = app.sidebar.width - 1;
    app.on_event(click(edge, 5));
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 34, 5));
    assert_eq!(app.sidebar.width, 35);
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 2, 5));
    assert_eq!(app.sidebar.width, SIDEBAR_MIN);
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 99, 5));
    assert_eq!(app.sidebar.width, 50);
    app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 99, 5));
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 20, 5));
    assert_eq!(app.sidebar.width, 50);
    redraw(&mut app, &mut terminal);
}

#[test]
fn clicking_a_reaction_toggles_it() {
    let (mut app, terminal) = drawn();
    let (col, row) = find(&terminal, "👍 2");
    app.on_event(click(col, row));
    let reaction = &app.rooms[0].messages[1].reactions[0];
    assert_eq!((reaction.count, reaction.own), (3, true));
}

#[test]
fn clicking_in_the_draft_places_the_cursor() {
    let (mut app, mut terminal) = drawn();
    type_text(&mut app, "hello world");
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "hello world");
    app.on_event(click(col + 5, row));
    type_text(&mut app, ",");
    assert_eq!(app.composer.text(), "hello, world");
}

#[test]
fn help_closes_on_backdrop_click_only() {
    let (mut app, mut terminal) = drawn();
    app.on_event(key(KeyCode::F(1)));
    redraw(&mut app, &mut terminal);
    app.on_event(click(50, 15));
    assert!(app.help_open);
    app.on_event(click(0, 0));
    assert!(!app.help_open);
}

#[test]
fn themes_cycle_and_paste_goes_to_the_composer() {
    let (mut app, _) = drawn();
    let first = app.theme.name.clone();
    app.on_event(key(KeyCode::F(3)));
    assert_ne!(app.theme.name, first);
    for _ in 1..Theme::builtin_names().len() {
        app.on_event(key(KeyCode::F(3)));
    }
    assert_eq!(app.theme.name, first);

    app.on_event(alt_up());
    app.on_event(InputEvent::Paste("a\r\nb".into()));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.composer.text(), "a\nb");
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

#[test]
fn login_and_reauth_inputs_edit_mid_text_and_place_cursor_by_click() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
    let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

    app.open_modal(Modal::Login(LoginForm::new(None)));
    // Clear default "matrix.org", type multi-word text + grapheme, move & edit mid-string.
    app.on_event(ctrl('u'));
    type_text(&mut app, "one two👍🏽 three");
    app.on_event(ctrl_key(KeyCode::Left)); // before "three"
    app.on_event(key(KeyCode::Left)); // after 👍🏽
    app.on_event(key(KeyCode::Backspace)); // deletes whole 👍🏽
    app.on_event(ctrl('k')); // kills " three"
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete)); // deletes 'o'
    app.on_event(key(KeyCode::Char('O')));
    app.on_event(alt('f')); // after "One"
    app.on_event(key(KeyCode::Char('!')));
    match &app.modal {
        Some(Modal::Login(form)) => assert_eq!(form.homeserver, "One! two"),
        other => panic!("unexpected modal: {other:?}"),
    }

    // Render and click inside homeserver value rect and password value rect.
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "One! two");
    app.on_event(click(col + 4, row));
    app.on_event(key(KeyCode::Char('?')));
    match &app.modal {
        Some(Modal::Login(form)) => assert_eq!(form.homeserver, "One!? two"),
        other => panic!("unexpected modal: {other:?}"),
    }

    // Click "Password" label (HitId::Field(2)) then type password with skin-tone emoji.
    let (pw_label_col, pw_row) = find(&terminal, "Password");
    app.on_event(click(pw_label_col, pw_row));
    type_text(&mut app, "pa👍🏽ss");
    redraw(&mut app, &mut terminal);
    // Click third bullet (column 2 -> right before 👍🏽 in 1-col-per-grapheme masking).
    let (dots_col, dots_row) = find(&terminal, "•••••");
    app.on_event(click(dots_col + 2, dots_row));
    app.on_event(key(KeyCode::Delete));
    match &app.modal {
        Some(Modal::Login(form)) => {
            assert_eq!(form.password, "pass");
            assert!(!format!("{form:?}").contains("pass"));
        }
        other => panic!("unexpected modal: {other:?}"),
    }

    // Reauth keeps fixed identity, edits password, and take_string() preserves secret redaction.
    app.on_event(key(KeyCode::Esc));
    app.open_modal(Modal::Login(LoginForm::reauth(
        crate::matrix::ReauthTarget {
            homeserver: "https://matrix.example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEV".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        "Session expired".into(),
    )));
    type_text(&mut app, "alpha beta");
    app.on_event(ctrl('w')); // removes "beta"
    app.on_event(key(KeyCode::Char('X')));
    app.on_event(key(KeyCode::Enter));
    let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(sent.iter().any(|c| matches!(
        c,
        MatrixCmd::ReauthPassword { password } if password.as_str() == "alpha X"
    )));
    match &mut app.modal {
        Some(Modal::Login(form)) => {
            assert_eq!(form.password, "");
            form.busy = None;
        }
        other => panic!("unexpected modal: {other:?}"),
    }
    type_text(&mut app, "newsecret");
    match &app.modal {
        Some(Modal::Login(form)) => {
            assert_eq!(form.password, "newsecret");
            assert!(!format!("{form:?}").contains("newsecret"));
        }
        other => panic!("unexpected modal: {other:?}"),
    }
}

#[test]
fn recovery_settings_download_dir_and_emoji_inputs_edit_and_click_to_place() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
    let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

    // 1. RecoveryForm: mid-text edits, click-to-place, and secret kept after take_string().
    app.on_matrix(MatrixEvent::Recovery(
        crate::matrix::RecoveryStatus::NeedsKey,
    ));
    arm_recovery(&mut app);
    type_text(&mut app, "EsTj abcd");
    app.on_event(ctrl_key(KeyCode::Left));
    type_text(&mut app, "MID ");
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "EsTj MID abcd");
    app.on_event(click(col + 6, row)); // right on 'I' in "MID"
    app.on_event(key(KeyCode::Delete)); // removes 'I' -> "MD"
    app.on_event(ctrl('e'));
    app.on_event(ctrl('w')); // removes "abcd"
    match &app.modal {
        Some(Modal::Recovery(form)) => assert_eq!(form.key.as_str(), "EsTj MD "),
        other => panic!("unexpected modal: {other:?}"),
    }
    app.on_event(key(KeyCode::Enter));
    let _ = drain(&mut commands);
    match &mut app.modal {
        Some(Modal::Recovery(form)) => {
            assert_eq!(form.key, "");
            form.busy = false;
        }
        other => panic!("unexpected modal: {other:?}"),
    }
    type_text(&mut app, "retrykey");
    match &app.modal {
        Some(Modal::Recovery(form)) => {
            assert_eq!(form.key, "retrykey");
            assert!(!format!("{form:?}").contains("retrykey"));
        }
        other => panic!("unexpected modal: {other:?}"),
    }
    app.on_event(key(KeyCode::Esc));

    // 2. SettingsMenu::DownloadDir: mid-text editing & click-to-place.
    app.perform(Action::OpenSettings);
    let row_idx = match &app.modal {
        Some(Modal::Settings(m)) => crate::modal::Setting::ALL
            .iter()
            .filter(|s| m.shows(**s))
            .position(|s| *s == crate::modal::Setting::DownloadDir)
            .unwrap(),
        other => panic!("unexpected modal: {other:?}"),
    };
    for _ in 0..row_idx {
        app.on_event(key(KeyCode::Down));
    }
    app.on_event(key(KeyCode::Enter));
    app.on_event(ctrl('u'));
    type_text(&mut app, "/tmp/inbox old");
    app.on_event(ctrl('w')); // -> "/tmp/inbox "
    app.on_event(alt('b'));
    app.on_event(key(KeyCode::Char('2'))); // "/tmp/2inbox "
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "/tmp/2inbox");
    app.on_event(click(col + 6, row)); // right after '2'
    app.on_event(ctrl('k')); // -> "/tmp/2"
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.download_dir, "/tmp/2");
    app.on_event(key(KeyCode::Esc));

    // 3. EmojiPicker: plain Left/Right step grid; word motion & shortcuts edit query; click places.
    app.on_event(alt('e'));
    type_text(&mut app, "thumbsup extra");
    app.on_event(ctrl('k')); // no-op at end
    app.on_event(ctrl_key(KeyCode::Left)); // before "extra"
    app.on_event(ctrl('k')); // deletes "extra" -> "thumbsup "
    app.on_event(key(KeyCode::Backspace)); // "thumbsup"
    let before_sel = match &app.modal {
        Some(Modal::Emoji(p)) => {
            assert_eq!(p.query, "thumbsup");
            p.selected
        }
        other => panic!("unexpected modal: {other:?}"),
    };
    // Wait: "thumbsup" might only have 1-2 results, use empty or broader query to verify Right steps grid.
    app.on_event(ctrl('u'));
    type_text(&mut app, "smile cat");
    redraw(&mut app, &mut terminal);
    let sel0 = match &app.modal {
        Some(Modal::Emoji(p)) => p.selected,
        _ => unreachable!(),
    };
    app.on_event(ctrl('u'));
    type_text(&mut app, "heart");
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Right));
    let sel1 = match &app.modal {
        Some(Modal::Emoji(p)) => p.selected,
        _ => unreachable!(),
    };
    assert_eq!(sel1, sel0 + 1);
    app.on_event(key(KeyCode::Left));
    // Now use Alt-B / Delete / click-to-place on "heart".
    let (col, row) = find(&terminal, "heart");
    app.on_event(click(col + 2, row)); // he|art
    app.on_event(key(KeyCode::Delete)); // he|rt
    match &app.modal {
        Some(Modal::Emoji(p)) => assert_eq!(p.query, "hert"),
        other => panic!("unexpected modal: {other:?}"),
    }
    let _ = before_sel;
}

/// Connected to a fake worker: `!a` Alpha (open, with two messages), `!b` Beta
/// and an invitation.
pub(super) fn with_worker() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
    let (handle, mut commands) = MatrixHandle::for_test();
    let config = crate::config::Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::CaughtUp);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Invite, 0),
    ]));
    let message = |n: usize| Message {
        id: n.to_string(),
        item: Some(ItemRef::Event(format!("$e{n}"))),
        sender: "ann".into(),
        body: format!("line {n}"),
        ..Message::default()
    };
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: vec![message(0), message(1)],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}
    (app, commands)
}

pub(super) fn commands_sent(
    commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        seen.push(command.describe());
    }
    seen
}

pub(super) fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    format!("{}", terminal.backend())
}

pub(super) fn toast_text(app: &App) -> Option<&str> {
    app.toast.as_ref().map(|(text, _)| text.as_str())
}

pub(super) fn detached_timeline(
    room_id: &str,
    generation: u64,
    target_event: &str,
    thread_root: Option<&str>,
    reached_end: bool,
    messages: Vec<Message>,
) -> MatrixEvent {
    MatrixEvent::Timeline {
        room_id: room_id.to_owned(),
        generation,
        messages,
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: target_event.to_owned(),
            thread_root: thread_root.map(str::to_owned),
            reached_end,
        }),
    }
}

/// The net for a field added later: the whole app, filled with recognisable private
/// things and with one popup after another open, says none of them in `Debug`.
#[test]
fn the_debug_output_of_the_app_holds_nothing_private() {
    const PRIVATE: &[&str] = &[
        "hidden-room",
        "Secret Garden",
        "#garden",
        "@alice",
        "Alice Hidden",
        "@bob",
        "Bob Hidden",
        "$launch",
        "launch codes",
        "private.example",
        "needle",
        "my private draft",
        "my private message",
        "more lines",
        "garden filter",
        "typed into",
        "copied secret",
        "toast about",
        "/home/alice",
        "raise-alice",
        "@self-secret",
        "@troll",
        "!space-secret",
        "Space Secret",
        "Hush",
        "secret_recent",
        "🐙",
        "🦄",
        "MediumDark",
        "LEHV6nWB2yk8pyo0adR*.7kCMdnj",
    ];
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    // A list of saved messages with all that goes with it: an entry in a thread
    // with a reminder, its file, a notification on its way, a question asked.
    let kept = crate::saved::SavedItem {
        room_id: "!hidden-room:private.example".into(),
        event_id: "$launch".into(),
        thread: Some("$launch-root".into()),
        saved_at: 1,
        remind_at: Some(2),
        done: false,
    };
    app.bookmarks.store.add(kept.clone()).unwrap();
    app.bookmarks.stored = true;
    app.bookmarks.waiting.push(crate::saved::Waiting {
        request: 1,
        items: vec![kept],
        since: Instant::now(),
    });
    app.bookmarks.notices.push(crate::notify::DueReminder {
        notice: crate::matrix::Notice {
            room_id: "!hidden-room:private.example".into(),
            room: "Secret Garden".into(),
            sender: "Alice Hidden".into(),
            body: "launch codes".into(),
            highlight: false,
            thread: None,
        },
        event: Some(("$launch".into(), None)),
        count: 1,
    });
    app.bookmarks.confirm = Some((
        ("!hidden-room:private.example".into(), "$launch".into()),
        Instant::now(),
    ));
    app.user_id = Some("@self-secret:example.org".into());
    app.recent_emoji = crate::emoji::RecentEmoji::for_owner("@self-secret:example.org");
    app.recent_emoji.record_unicode("🐙");
    app.recent_emoji
        .record_custom("secret_recent", "mxc://private.example/secret_recent");
    app.own_profile = Some(crate::matrix::OwnProfile {
        display_name: Some("Hush Self".into()),
        avatar: Some("mxc://private.example.org/me".into()),
        room_names: Default::default(),
    });
    let message = |id: &str, sender: &str, sender_id: &str, body: &str| Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}:example.org"))),
        sender: sender.to_owned(),
        sender_id: Some(sender_id.to_owned()),
        body: body.to_owned(),
        html: Some(format!("<b>{body}</b>")),
        ..Message::default()
    };
    // An old room left out of the list as replaced, which the app keeps all the same.
    app.on_matrix(MatrixEvent::Rooms(vec![
        RoomSummary {
            lineage: crate::replaced::Lineage {
                tombstoned: true,
                successor: Some("!hidden-room-new:private.example".into()),
                reason: Some("Hush, we moved".into()),
                ..Default::default()
            },
            ..summary(
                "!hidden-room-old:private.example",
                "Secret Garden",
                RoomCategory::Room,
                0,
            )
        },
        RoomSummary {
            lineage: crate::replaced::Lineage {
                predecessor: Some("!hidden-room-old:private.example".into()),
                predecessor_via: vec!["private.example".into()],
                ..Default::default()
            },
            ..summary(
                "!hidden-room-new:private.example",
                "Secret Garden",
                RoomCategory::Room,
                0,
            )
        },
    ]));
    assert!(app.is_left_out("!hidden-room-old:private.example"));
    let mut room = Room::new("!hidden-room:example.org", "Secret Garden", RoomKind::Room);
    room.alias = Some("#garden:example.org".into());
    room.lineage = crate::replaced::Lineage {
        tombstoned: true,
        successor: Some("!hidden-room-next:private.example".into()),
        reason: Some("Hush".into()),
        predecessor: Some("!hidden-room-before:private.example".into()),
        predecessor_via: vec!["private.example".into()],
    };
    room.messages = vec![
        message(
            "launch",
            "Alice Hidden",
            "@alice:example.org",
            "the launch codes are at https://private.example.org/plans",
        ),
        message(
            "needle",
            "Bob Hidden",
            "@bob:example.org",
            "needle in the haystack",
        ),
        // One that is drawn big.
        Message {
            html: None,
            ..message("unicorns", "Alice Hidden", "@alice:example.org", "🦄🦄")
        },
    ];
    app.set_text_sizing(true);
    // A picture on its way, with the blurred preview its sender gave.
    room.messages[1].image = Some(crate::model::ImageInfo {
        name: "needle.png".into(),
        blurhash: crate::images::BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
        ..crate::images::testing::remote_image("mxc://private.example/needle", None)
    });
    assert!(
        room.messages[1]
            .image
            .as_ref()
            .is_some_and(|image| image.blurhash.is_some())
    );
    app.images = crate::images::ImageStore::new(crate::images::testing::kitty());
    app.rooms = vec![room];
    app.active = 0;
    app.spaces = vec![crate::matrix::SpaceSummary {
        id: "!space-secret:example.org".into(),
        name: "Space Secret".into(),
        level: 0,
        rooms: vec!["!hidden-room:example.org".into()],
        children: vec!["!hidden-room:example.org".into()],
        can_edit: true,
    }];
    app.link_previews = crate::config::LinkPreviews::All;
    app.skin_tone = crate::emoji::SkinTone::MediumDark;
    app.download_dir = "/home/alice/Downloads".into();
    app.notification_click_command = Some("raise-alice-terminal".into());
    app.pending_copy = Some(zeroize::Zeroizing::new("copied secret".into()));
    app.toast = Some(("toast about Secret Garden".into(), Instant::now()));
    app.ignored_users.insert("@troll:example.org".into());
    app.timeline.marked_read = Some("$needle:example.org".into());
    app.sidebar.filter.set("garden filter");
    // A translation under a message, and the commands and files that make notes.
    app.notes.notes.set(
        "$launch:example.org",
        crate::notes::NoteKind::Translation,
        crate::notes::NoteState::Done("the launch codes, translated".into()),
    );
    app.notes.transcribe_command = "/home/alice/bin/hear".into();
    app.notes.transcribe_model = "/home/alice/model.bin".into();
    app.notes.translate_command = "raise-alice-translate --key Hush".into();
    app.notes.translate_language = "Hush".into();
    // The window title as written, and what the doctor keeps.
    assert!(app.take_window_title().is_some());
    app.found.key_problems = 2;
    app.found.ignored_settings = vec!["mouse".into()];
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    // Lays out the messages: the row cache and the link previews fill.
    redraw(&mut app, &mut terminal);
    assert!(app.row_cache.is_some());

    // A big file on its way, with a caption, in answer to a message; and one that
    // failed, for a reason the server gave.
    let film = crate::upload::Chosen {
        source: crate::files::Source::Picked(crate::files::PickedFile::from_bytes(
            "/home/alice/launch codes.mov",
            "video/quicktime",
            vec![0; 9],
        )),
        name: "launch codes.mov".into(),
        size: 9,
    };
    let scope = ("!hidden-room:example.org".to_owned(), None);
    let caption = crate::format::parse("my private draft about the garden");
    app.queue_big_upload(&scope, &film, Some(caption), Some("$launch".into()), None);
    app.queue_big_upload(&scope, &film, None, None, None);
    app.pump_big_uploads();
    app.show_big_uploads();
    app.waited.waits = Some((
        crate::matrix::Waited {
            rooms: vec![("!hidden-room:private.example".into(), 1)],
            ..Default::default()
        },
        Instant::now(),
    ));
    app.on_big_upload(crate::matrix::BigUploadUpdate {
        upload: 2,
        attempt: 1,
        state: crate::matrix::BigUploadState::Failed("private.example said no".into()),
    });
    let mut shown = Vec::new();
    // A draft, and a mention being completed in it.
    app.on_room_members(
        "!hidden-room:example.org".into(),
        vec![crate::complete::Member {
            user_id: "@alice:example.org".into(),
            display_name: "Alice Hidden".into(),
        }],
        true,
    );
    app.focus = Pane::Composer;
    type_text(&mut app, "my private draft @Ali");
    assert!(app.complete.active.is_some());
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.on_event(key(KeyCode::Esc));
    // The same draft as the browser's emoji window shows it.
    app.set_platform(crate::platform::Platform::Browser);
    app.perform(Action::OpenEmoji);
    let line = app.browser_emoji_state().and_then(|state| state.draft());
    assert!(line.as_ref().is_some_and(|line| !line.is_empty()));
    shown.push(format!("{app:?} {line:?}"));
    app.modal = None;
    app.set_platform(crate::platform::Platform::Terminal);
    // A draft from the store above what was typed, not looked at yet.
    if let Some((room_id, thread)) = app.attach_scope() {
        app.on_stored_draft(room_id, thread, "my private draft of before".into());
    }
    assert!(app.unseen_draft_in_composer().is_some());
    // A message on its way keeps its text until the worker has it queued.
    if let Some(scope) = app.attach_scope() {
        let send = app.drafts.next_send();
        app.hand_draft(
            drafts::Hand::Text(send),
            scope,
            "my private draft handed".into(),
        );
    }
    assert!(app.texts_out());
    assert!(app.reload_loses().message);
    let app_dbg = format!("{app:?}");
    assert!(app_dbg.contains("skin_tone_set: true"), "{app_dbg}");
    shown.push(app_dbg);

    app.set_crash_note(Some(crate::crash::format_note(
        crate::platform::Platform::Terminal,
        crate::crash::CrashPart::Ui,
        Some("717c556 (release)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("engine/src/app.rs"),
        Some(42),
        Some(1_797_430_925),
    )));
    // One popup after another; where it takes text, something is typed into it.
    for (action, takes_text) in [
        (Action::Search, true),
        (Action::ContextMenu, false),
        (Action::OpenPalette, true),
        (Action::RoomInfo, false),
        (Action::UserInfo, false),
        (Action::MessageDetails, false),
        (Action::OpenPinned, false),
        (Action::SaveForLater, false),
        (Action::OpenSaved, false),
        (Action::RemindMe, true),
        (Action::OpenThreads, true),
        (Action::NewRoom, false),
        (Action::React, true),
        (Action::ForwardMessage, true),
        (Action::Doctor, false),
        (Action::ShowCrashNote, false),
        (Action::ReadNotice, false),
        (Action::ArchiveRoom, false),
        (Action::OpenGallery, false),
    ] {
        app.modal = None;
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(action);
        if takes_text {
            type_text(&mut app, "needle");
        }
        shown.push(format!("{app:?} {:?}", app.text_focus()));
    }
    // Someone whose identity changed, their list, and an acceptance on its way.
    app.modal = None;
    let room = app.room().map(|room| room.id.clone()).unwrap_or_default();
    let watch = app.identities.watch(room);
    let key = Some(crate::identity::IdentityKey([213; 32]));
    app.identities.listed(
        watch,
        vec![
            crate::identity::ChangedPerson::new(
                "@bob:private.example".into(),
                Some("Bob Hidden"),
                false,
                Warning::Changed,
            )
            .with_key(key),
        ],
        1,
    );
    app.perform(Action::IdentityChanges);
    app.identities.settle();
    assert!(matches!(app.modal, Some(Modal::Identities(_))));
    app.perform(Action::AcceptIdentity);
    assert_eq!(app.identities.pending.len(), 1);
    redraw(&mut app, &mut terminal);
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.modal = Some(Modal::Settings(SettingsMenu {
        editing: Some(LineEdit::from("/home/alice/elsewhere")),
        ..SettingsMenu::default()
    }));
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.modal = Some(Modal::Login(LoginForm::reauth(
        crate::matrix::ReauthTarget {
            homeserver: "https://private.example.org".into(),
            user_id: "@self-secret:example.org".into(),
            device_id: "Hush".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        "Session of @self-secret expired".into(),
    )));
    type_text(&mut app, "typed into the password");
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    // A login by a QR code: the code, the digits that are typed, what the page for
    // the approval shows.
    let code = crate::matrix::CodeData(b"Hush Hush Hush".to_vec());
    for step in [
        crate::matrix::QrLoginStep::Code(code),
        crate::matrix::QrLoginStep::Approve {
            user_code: Some("Hush".into()),
        },
        crate::matrix::QrLoginStep::Scanned,
    ] {
        let mut form = LoginForm::new(None);
        form.show_code(crate::qr_login::QrLogin::new(1));
        app.modal = Some(Modal::Login(form));
        app.on_matrix(MatrixEvent::LoginQr { request: 1, step });
        type_text(&mut app, "73");
        shown.push(format!("{app:?} {:?}", app.text_focus()));
    }
    // (The two digits may also stand in a number of bytes: only the field is looked
    // at.)
    let digits = match &app.modal {
        Some(Modal::Login(form)) => form.code.as_ref().and_then(|code| code.digits()),
        _ => None,
    };
    let digits = digits.expect("the digits are typed");
    assert_eq!(digits.number(), Some(73));
    assert!(!format!("{:?}", digits.field).contains("73"));

    // A recovery key on its page, being saved under a private name, another
    // waiting to be shown, and a password typed for setting recovery up.
    let recovery_key = || {
        crate::recovery::ShownKey::new(
            crate::matrix::RecoveryKey::new("Hush Hush Hush".to_owned()),
            false,
            false,
        )
    };
    let mut shown_key = recovery_key();
    shown_key.save = Some(crate::recovery::SaveForm {
        path: LineEdit::from("/home/alice/key.txt"),
        focus: 0,
        request: None,
        error: Some("Could not save /home/alice/key.txt".into()),
    });
    shown_key.note = Some("Saved to /home/alice/key.txt".into());
    app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
        stage: crate::devices::KeysStage::Key(shown_key),
        focus: None,
    })));
    app.devices.pending_key = Some(recovery_key());
    // Its file, on its way to the browser.
    app.os_requests.push(OsRequest::DownloadSecret {
        name: "matrix-rat-recovery-key-Hush.txt".into(),
        text: zeroize::Zeroizing::new("Hush Hush Hush".into()),
    });
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.os_requests.clear();
    let mut form = crate::recovery::SetUpForm::new(false, false);
    form.step = crate::recovery::SetUpStep::Password {
        field: LineEdit::secret(),
        rejected: false,
    };
    app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
        stage: crate::devices::KeysStage::SetUp(form),
        focus: None,
    })));
    type_text(&mut app, "typed into the password");
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.devices.pending_key = None;
    // Catching messages while logged out: the recovery key typed there, offered to be
    // used right after it was made, or kept for a yes; and what went wrong.
    let recovery_key = || crate::matrix::RecoveryKey::new("Hush Hush Hush".to_owned());
    let mut typed = crate::catching::CatchForm::open(Some(crate::matrix::Catching::Off));
    if let Some(field) = typed.field_mut() {
        *field = LineEdit::from("Hush Hush Hush");
    }
    let mut loses = crate::catching::CatchForm::offer(recovery_key());
    loses.step = crate::catching::CatchStep::Loses {
        key: recovery_key(),
    };
    let mut failed = crate::catching::CatchForm::offer(recovery_key());
    failed.step = crate::catching::CatchStep::Failed("no answer from private.example".into());
    for form in [
        typed,
        crate::catching::CatchForm::offer(recovery_key()),
        loses,
        failed,
    ] {
        app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
            stage: crate::devices::KeysStage::Catch(form),
            focus: None,
        })));
        shown.push(format!("{app:?} {:?}", app.text_focus()));
    }

    // Pushes while closed: the gateway the server offers, the browser's language,
    // a subscription on its way, and a room a tapped notification named.
    app.push.wanted = true;
    app.set_push_support(crate::push::Support::Supported, "x-Hush");
    app.push.reset_session();
    app.on_push_offer_for_test(crate::push::Offer::read(
        br#"{"de.tergelius.matrix_rat.push": {
                "url": "https://private.example/_matrix/push/v1/notify",
                "vapid_public_key": "BAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc"
            }}"#,
    ));
    app.set_startup_room(Box::new(|room| room == "!hidden-room:private.example"));
    shown.push(format!("{app:?} {:?}", app.take_os_requests()));
    app.startup_room = None;

    // The settings of who gets into a room: the spaces of its join rule, one of them
    // unknown here, and what the server said when it was asked about the directory.
    let mut info = crate::manage::InfoPopup::new(
        "!hidden-room:private.example",
        "Secret Garden",
        RoomKind::Room,
    );
    info.settings_open = true;
    let allow = crate::matrix::RoomAllow {
        spaces: vec![
            crate::matrix::AllowedSpace {
                id: "!space-secret:private.example".into(),
                name: Some("Space Secret".into()),
            },
            crate::matrix::AllowedSpace {
                id: "!space-secret-too:private.example".into(),
                name: None,
            },
        ],
        others: 1,
        locked: None,
    };
    info.set_details(crate::matrix::RoomDetails {
        join_rule: Some(crate::matrix::RoomJoinRule::Restricted),
        settings_power: crate::matrix::RoomSettingsPower {
            can_join_rule: true,
            ..Default::default()
        },
        allow: allow.clone(),
        ..Default::default()
    });
    info.listed.set(Err("refused by private.example".into()));
    info.guests
        .set(Err("refused by private.example, too".into()));
    info.on_top = crate::manage::OnTop::Page(crate::manage::SettingSubview::JoinSpaces {
        rule: crate::matrix::RoomJoinRule::Restricted,
        rows: crate::manage::space_choices(&allow, []),
        selected: 0,
        focus: 0,
        error: Some("private.example said no".into()),
    });
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    redraw(&mut app, &mut terminal);
    let Some(Modal::RoomInfo(info)) = &app.modal else {
        panic!("the info is gone")
    };
    let view = format!("{:?} {:?}", info.on_top.page(), info.details);
    assert!(view.contains("JoinSpaces"), "{view}");
    assert!(view.contains("2 spaces, 1 others"), "{view}");
    shown.push(view);
    shown.push(format!("{app:?} {:?}", app.text_focus()));

    // An invitation, with something to say about the identity of the person in it.
    let mut invitation = crate::manage::NewPopup::new(crate::manage::Stage::Invite);
    invitation.room = Some((
        "!hidden-room:private.example".into(),
        "Secret Garden".into(),
    ));
    invitation.user = LineEdit::from("@bob:private.example");
    invitation.past = Some(crate::matrix::PastMessages::Shareable);
    invitation.set_doubt(
        "@bob:private.example".into(),
        crate::matrix::Doubt::Changed(crate::matrix::IdentityKey::for_test("Hush")),
    );
    app.modal = Some(Modal::New(Box::new(invitation)));
    // (And a question about somebody, whichever window asks it.)
    let here = app.here().unwrap();
    let about = About::Row(crate::manage::Confirm::Remove(
        "@bob:private.example".into(),
    ));
    app.asking.ask(about, here, question::By::Press);
    let asks = format!("{app:?} {:?}", app.text_focus());
    assert!(asks.contains("About::Row"), "{asks}");
    shown.push(asks);
    let about = About::Raise {
        user_id: "@bob:private.example".into(),
        level: 100,
        for_good: true,
    };
    app.asking.ask(about, here, question::By::Press);
    let asks = format!("{app:?}");
    assert!(asks.contains("About::Raise"), "{asks}");
    shown.push(asks);
    // The first message to somebody, while the chat is made and after that failed.
    let mut chat = crate::manage::NewPopup::new(crate::manage::Stage::Direct);
    chat.user = LineEdit::from("@bob:private.example");
    chat.busy = Some("Starting the chat…");
    app.modal = Some(Modal::New(Box::new(chat)));
    type_text(&mut app, "my private message");
    app.on_event(InputEvent::Paste("two\nmore lines".into()));
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    let Some(Modal::New(chat)) = &mut app.modal else {
        panic!("the window is gone");
    };
    assert_eq!(&*chat.message, "my private messagetwo\nmore lines");
    chat.made = Some(("!hidden-room:private.example".into(), Instant::now()));
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    let Some(Modal::New(chat)) = &mut app.modal else {
        panic!("the window is gone");
    };
    chat.stop_waiting();
    chat.error = Some("Could not start the chat: private.example said no".into());
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    // Kept while nobody is logged in.
    app.keep_begun_chat("@alice:private.example");
    assert_eq!(app.offline_drafts.kept_chats.len(), 1);
    shown.push(format!("{app:?} {:?}", app.offline_drafts));
    app.offline_drafts.clear();
    // And what became of one, waiting to be told.
    app.tell_later
        .push_back("@bob:private.example: Identity changed".into());
    shown.push(format!("{app:?}"));
    app.tell_later.clear();

    // A waiting voice note, a draft playback, and a running recording with private
    // folders/commands: none of them leak into Debug.
    app.modal = None;
    let voice_dir =
        std::env::temp_dir().join(format!("matrix-rat-Hush-debug-{}", std::process::id()));
    std::fs::create_dir_all(&voice_dir).unwrap();
    app.audio.dir = Some(voice_dir.clone());
    app.audio.recorder_setting = "/home/alice/bin/Hush-rec".into();
    app.set_test_recorder(
        crate::audio::recorder::Tool::new(PathBuf::from("/home/alice/Hush-cap"), Vec::new()),
        crate::audio::recorder::Tool::new(PathBuf::from("/home/alice/Hush-enc"), Vec::new()),
    );
    app.set_test_player(crate::audio::Kind::Other, voice_dir.clone());
    app.perform(Action::RecordVoice);
    let _req = app.take_record_start();
    let temp_voice = crate::audio::TempAudio::voice(&voice_dir, b"OggS").unwrap();
    let voice_id = app.audio.next_id;
    app.on_recording(crate::audio::record::RecordUpdate {
        id: voice_id,
        event: crate::audio::record::RecordEvent::Done(crate::audio::record::Recording::from_file(
            temp_voice,
            Duration::from_secs(7),
            vec![123, 456, 789],
            4,
            false,
            false,
        )),
    });
    assert_eq!(app.attachments().len(), 1);
    app.perform(Action::PlayVoiceNote);
    let _play_req = app.take_audio_start().expect("draft player request");
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.stop_audio();
    app.perform(Action::RecordVoice);
    let _rec_req = app.take_record_start().expect("recording request");
    shown.push(format!("{app:?} {:?}", app.text_focus()));
    app.cancel_recording();
    let _ = app.clear_attachments();
    let _ = std::fs::remove_dir_all(&voice_dir);

    // A thread, with the room's draft put aside.
    app.modal = None;
    app.composer.set_text("my private draft");
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(1);
    app.perform(Action::OpenThread);
    assert!(app.threads.open.is_some());
    shown.push(format!("{app:?} {:?}", app.text_focus()));

    let all = shown.join("\n");
    for popup in [
        "Search(",
        "Menu(",
        "Palette(",
        "RoomInfo(",
        "UserInfo(",
        "Details(",
        "Pinned(",
        "Saved(",
        "Threads(",
        "New(",
        "Emoji(",
        "Settings(",
        "Login(",
        "Doctor(",
        "Collect(",
        "Gallery(",
    ] {
        assert!(all.contains(popup), "{popup} never open in {all}");
    }
    // What the doctor and the window title keep is no more than counts, switches
    // and our own setting names.
    assert!(all.contains("title_written: Some(\"matrix-rat"), "{all}");
    assert!(all.contains("found: Found {"), "{all}");
    assert!(all.contains("bookmarks: SavedState {"), "{all}");
    // What a shell's own text field is told, for the composer, the popups' fields
    // and a password.
    assert!(all.contains("TextFocus { kind: Composer"), "{all}");
    assert!(all.contains("TextFocus { kind: Line"), "{all}");
    assert!(all.contains("TextFocus { kind: Secret"), "{all}");
    for text in &shown {
        for private in PRIVATE {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }
}

#[test]
fn login_typing_and_pasting_clear_error() {
    let mut app = App::demo();
    let mut form = LoginForm::new(None);
    form.set_attempt_error("Could not find or reach that homeserver.".to_owned());
    app.modal = Some(Modal::Login(form));
    app.on_event(key(KeyCode::Char('m')));
    assert!(
        matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
        "typing did not clear login attempt error"
    );
    app.on_matrix(MatrixEvent::LoginFailed(
        "Could not find or reach that homeserver.".to_owned(),
    ));
    app.on_event(InputEvent::Paste("matrix.org".to_owned()));
    assert!(
        matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
        "pasting did not clear login attempt error"
    );

    // NeedLogin and blocked errors remain visible when typing or pasting.
    for form in [
        LoginForm::new(Some("Session ended.".to_owned())),
        LoginForm::blocked(crate::matrix::Hold::Keyring, "Keyring locked.".to_owned()),
    ] {
        let expected = form.error.clone();
        app.modal = Some(Modal::Login(form));
        app.on_event(key(KeyCode::Char('x')));
        assert!(
            matches!(&app.modal, Some(Modal::Login(f)) if f.error == expected),
            "typing cleared non-attempt login error {expected:?}"
        );
        app.on_event(InputEvent::Paste("example.org".to_owned()));
        assert!(
            matches!(&app.modal, Some(Modal::Login(f)) if f.error == expected),
            "pasting cleared non-attempt login error {expected:?}"
        );
    }
}

#[test]
fn input_scroll_moves_timeline_and_sidebar_one_to_one_while_mouse_wheel_stays_three() {
    let mut app = App::demo();
    // Lay out a desktop screen so hit rects for Sidebar and Timeline are populated.
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let tl_col = app.sidebar.width + 5;
    let sb_col = 2;
    let row = 5;
    assert_eq!(app.scroll_pane_key(sb_col, row), 1);
    assert_eq!(app.scroll_pane_key(tl_col, row), 2);

    // InputEvent::Scroll moves the timeline 1:1 (exact signed lines).
    app.timeline.scroll = 0;
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: -1,
    });
    assert_eq!(app.timeline.scroll, 1);
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: -5,
    });
    assert_eq!(app.timeline.scroll, 6);
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: 2,
    });
    assert_eq!(app.timeline.scroll, 4);

    // InputEvent::Scroll moves the sidebar 1:1 as well.
    app.sidebar.scroll = 0;
    app.on_event(InputEvent::Scroll {
        column: sb_col,
        row,
        lines: 3,
    });
    assert_eq!(app.sidebar.scroll, 3);
    app.on_event(InputEvent::Scroll {
        column: sb_col,
        row,
        lines: -1,
    });
    assert_eq!(app.sidebar.scroll, 2);

    // Native terminal MouseEventKind::ScrollUp still moves WHEEL_LINES (3).
    app.timeline.scroll = 0;
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: tl_col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.timeline.scroll, WHEEL_LINES);

    // Unified `scroll_at` scrolls popups (e.g. command palette) for both inputs.
    app.open_palette();
    let palette_scroll = |app: &App| -> usize {
        match &app.modal {
            Some(Modal::Palette(p)) => p.place.scroll,
            _ => panic!("expected Palette modal"),
        }
    };
    assert_eq!(palette_scroll(&app), 0);
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: 1,
    });
    assert_eq!(palette_scroll(&app), 1);
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: tl_col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(palette_scroll(&app), 3);
}
