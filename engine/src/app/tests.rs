use super::*;
use crate::modal::RecoveryForm;
use crate::platform::Platform;
use crate::ui;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn test_probes() -> Box<dyn Probes> {
    Box::new(crate::probes::TestProbes::default())
}

/// Files, with the user's themes in `dir`.
fn themes_in(dir: PathBuf) -> Box<dyn Storage> {
    Box::new(crate::storage::FsStorage::default().with_themes(dir))
}

/// Only a logout the user asked for takes the saved messages along (when it is
/// confirmed, and again once the worker says it is done); the kept notes go
/// whenever a login is needed, and a soft logout keeps both for the same
/// account's return.
#[test]
fn a_logout_takes_what_the_account_kept_and_an_ended_session_keeps_the_saved_list() {
    use crate::storage::MemStorage;
    let storage = MemStorage::default();
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        test_probes(),
        Some(handle),
        ColorScheme::Dark,
    );
    app.bookmarks.stored = true;
    app.keep_notes_stored(PathBuf::new());
    app.notes.keep = true;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    // The account's list, something set aside of it, recent emoji, and kept notes.
    storage.put(
        &Key::Saved,
        br#"{"version":1,"owner":"@me:example.org","items":[]}"#,
    );
    storage
        .set_aside(&Key::Saved, "damaged", crate::storage::Aside::Copy)
        .unwrap();
    storage.put(
        &Key::RecentEmoji,
        r#"{"version":1,"owner":"@me:example.org","entries":[{"kind":"unicode","emoji":"🚀"}]}"#
            .as_bytes(),
    );
    storage.put(&Key::Notes, b"{}");
    storage.put(&Key::Config, b"");

    // A soft logout keeps saved, recent emoji, and notes.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEV1".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    assert_eq!(
        storage.names(),
        ["config", "notes", "recent_emoji", "saved", "saved.damaged"]
    );
    // A session the server ended (or a restore that failed): the notes go, while
    // saved messages and recent emoji stay for the same account's next login (and are
    // cleared from memory).
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert_eq!(
        storage.names(),
        ["config", "recent_emoji", "saved", "saved.damaged"]
    );
    assert!(app.recent_emoji.entries().is_empty());

    // Logging out, asked twice: all account files go the moment the user confirms
    // (the app may be closed before the worker is done), and what was written
    // meanwhile goes once the worker has removed the session.
    app.modal = None;
    storage.put(&Key::Notes, b"{}");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    assert_eq!(
        app.recent_emoji.entries(),
        &[crate::emoji::RecentEntry::Unicode {
            emoji: "🚀".to_owned(),
        }]
    );
    let _ = commands_sent(&mut commands);
    app.on_event(key(KeyCode::F(2)));
    app.on_event(key(KeyCode::Up));
    app.change_setting(Setting::Logout, 0);
    let _ = commands_sent(&mut commands);
    app.is_seen();
    app.change_setting(Setting::Logout, 0);
    assert_eq!(commands_sent(&mut commands), ["Logout"]);
    assert_eq!(storage.names(), ["config"]);
    assert!(app.recent_emoji.entries().is_empty());
    storage.put(&Key::Saved, b"{}");
    storage.put(&Key::RecentEmoji, b"{}");
    storage.put(&Key::Notes, b"{}");
    app.on_matrix(MatrixEvent::LoggedOut);
    assert_eq!(storage.names(), ["config"]);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert_eq!(storage.names(), ["config"]);
    assert_eq!(MatrixEvent::LoggedOut.describe(), "LoggedOut");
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

/// A theme that cannot be read at start leaves the default one, which is brought down
/// to the 256-colour palette where the terminal shows no more, as a loaded one is.
#[test]
fn the_default_theme_kept_at_start_is_brought_down_to_256_colours() {
    use crate::theme::Role;
    use ratatui::style::Color;
    let rgb = |theme: &Theme| {
        Role::ALL.iter().any(|&role| {
            let style = theme.style(role);
            matches!(style.fg, Some(Color::Rgb(..))) || matches!(style.bg, Some(Color::Rgb(..)))
        })
    };
    assert!(rgb(&Theme::builtin(DEFAULT_THEME).unwrap()));
    let config = Config {
        theme: "not-there".into(),
        ..Config::default()
    };
    let app = App::new_in_scheme(
        &config,
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes {
            truecolor: Some(false),
            no_color: Some(false),
            ..Default::default()
        }),
        None,
        ColorScheme::Dark,
    );
    assert_eq!(app.theme.name, DEFAULT_THEME);
    assert!(app.toast.as_ref().unwrap().0.contains("not-there"));
    assert!(!rgb(&app.theme));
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

fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, mods))
}

/// Alt-↑: from the composer to the newest message, whatever the composer holds.
fn alt_up() -> InputEvent {
    key_mod(KeyCode::Up, KeyModifiers::ALT)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn click(column: u16, row: u16) -> InputEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), column, row)
}

/// An app that has been drawn once at 100x30, so the hit map is filled.
fn drawn() -> (App, Terminal<TestBackend>) {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal)
}

fn redraw(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

/// Finds the screen position of `needle` in the last frame.
fn find(terminal: &Terminal<TestBackend>, needle: &str) -> (u16, u16) {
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
fn typing_and_sending() {
    let (mut app, _) = drawn();
    let before = app.rooms[0].messages.len();
    type_text(&mut app, "hello");
    app.on_event(key_mod(KeyCode::Enter, KeyModifiers::SHIFT));
    type_text(&mut app, "world");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), before + 1);
    assert_eq!(app.rooms[0].messages.last().unwrap().body, "hello\nworld");
    assert!(app.composer.is_empty());
    // Whitespace only is not sent.
    type_text(&mut app, "   ");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), before + 1);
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
fn with_messages(messages: &[(bool, &str)]) -> App {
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
fn edit_last_edits_the_own_latest_message() {
    let mut app = with_messages(&[
        (false, "hello"),
        (true, "first"),
        (true, "second"),
        (true, "a file"),
        (true, "gone"),
        (false, "bye"),
    ]);
    // Not everything of ours can be edited: the newest that can is taken.
    app.rooms[0].messages[3].file = Some(crate::model::Attachment {
        key: "k".into(),
        name: "a.pdf".into(),
        size: None,
        kind: crate::model::MediaKind::File,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            "mxc://example.org/a".into(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    app.rooms[0].messages[4].kind = MsgKind::Redacted;
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    assert_eq!(app.composer.text(), "second");
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);

    // It is an edit like any other: Enter changes the message, nothing is added.
    type_text(&mut app, "!");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), 6);
    let edited = &app.rooms[0].messages[2];
    assert_eq!((edited.body.as_str(), edited.edited), ("second!", true));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());

    // Esc gives it up and leaves the composer empty again.
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());

    // While editing, Up goes to the messages and leaves the edit as it is.
    app.perform(Action::EditLast);
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    assert_eq!(app.focus, Pane::Timeline);
}

#[test]
fn edit_last_edits_an_action_as_an_action() {
    let mut app = with_messages(&[(true, "waves")]);
    app.rooms[0].messages[0].kind = MsgKind::Emote;
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    assert_eq!(app.composer.text(), "/me waves");
}

#[test]
fn send_notice_action_command_and_edit_round_trip() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    // Existing draft is stashed while composing `/notice `.
    type_text(&mut app, "keep draft");
    app.perform(Action::SendNotice);
    assert_eq!(app.composer.text(), "/notice ");
    type_text(&mut app, "**deploy** ok");
    app.on_event(key(KeyCode::Enter));
    let sent_notice = std::iter::from_fn(|| commands.try_recv().ok()).find_map(|cmd| match cmd {
        MatrixCmd::Send {
            message: Outgoing::Notice { plain, html, .. },
            ..
        } => Some((plain, html)),
        _ => None,
    });
    assert_eq!(
        sent_notice,
        Some((
            "**deploy** ok".to_owned(),
            Some("<strong>deploy</strong> ok".to_owned())
        ))
    );
    assert_eq!(app.composer.text(), "keep draft");

    // Palette lists SendNotice even unbound, and `/not` completes `/notice`.
    let pal = crate::palette::Palette::open(app.palette_context());
    let notice_entry = pal
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::SendNotice))
        .expect("SendNotice in palette");
    assert!(notice_entry.enabled);
    assert_eq!(notice_entry.title, "Send a notice");
    assert!(
        crate::complete::COMMANDS
            .iter()
            .any(|(cmd, _)| *cmd == "/notice")
    );

    // Demo mode: `/notice` appends a `MsgKind::Notice` message, and editing it keeps `/notice `.
    let mut demo = App::demo();
    demo.composer.set_text("/notice heads up");
    demo.on_event(key(KeyCode::Enter));
    let last = demo.rooms[0].messages.last().unwrap();
    assert_eq!(last.kind, MsgKind::Notice);
    assert_eq!(last.body, "heads up");
    let idx = demo.rooms[0].messages.len() - 1;
    demo.edit_message(idx);
    assert_eq!(demo.composer.text(), "/notice heads up");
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
fn edit_last_leaves_a_message_that_was_not_sent_to_the_messages_pane() {
    let mut app = with_messages(&[(true, "sent"), (true, "not sent")]);
    app.rooms[0].messages[1].state = SendState::Failed;
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));

    // One that is still on its way can be corrected.
    app.rooms[0].messages[1].state = SendState::Sending;
    app.perform(Action::Focus(Pane::Composer));
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(1));

    // So does one with an edit that could not be sent.
    let mut app = with_messages(&[(true, "sent"), (true, "edit not sent")]);
    app.rooms[0].messages[1].edit_error = Some("not allowed in this room".into());
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));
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
fn edit_last_follows_its_key() {
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    app.keymap.apply_rebind(
        Context::Composer,
        Action::EditLast,
        KeyCode::F(8),
        KeyModifiers::NONE,
    );
    app.on_event(key(KeyCode::F(8)));
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    assert_eq!(app.composer.text(), "mine");
}

#[test]
fn edit_last_is_in_the_palette_once_with_or_without_a_key() {
    let listed = |app: &mut App| {
        app.perform(Action::OpenPalette);
        let count = match &app.modal {
            Some(Modal::Palette(palette)) => (0..)
                .map_while(|at| palette.entry_at(at))
                .filter(|entry| entry.title == "Edit your last message")
                .count(),
            _ => panic!("no palette"),
        };
        app.modal = None;
        count
    };
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    assert_eq!(listed(&mut app), 1);
    app.keymap.apply_rebind(
        Context::Composer,
        Action::EditLast,
        KeyCode::F(8),
        KeyModifiers::NONE,
    );
    assert_eq!(listed(&mut app), 1);
}

#[test]
fn edit_last_says_why_when_there_is_nothing_to_edit() {
    let toast = |app: &App| app.toast.as_ref().map(|(text, _)| text.clone());
    // Nothing of ours in the room.
    let mut app = with_messages(&[(false, "theirs")]);
    app.perform(Action::EditLast);
    assert_eq!(
        toast(&app).as_deref(),
        Some("There is no message of yours to edit here")
    );
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);
    // Something is being written.
    let mut app = with_messages(&[(true, "mine")]);
    for c in "draft".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    app.perform(Action::EditLast);
    assert_eq!(
        toast(&app).as_deref(),
        Some("Finish what you are writing first")
    );
    assert_eq!(app.composer.text(), "draft");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
}

#[test]
fn edit_last_works_in_the_vim_preset_too() {
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    app.keymap = Keymap::from_preset(keymap::Preset::Vim);
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    // Esc is "to the messages" there and leaves the edit as it is, like one begun
    // with `e`; Ctrl-C gives it up.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    app.on_event(key(KeyCode::Char('i')));
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());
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
fn ctrl_c_gives_up_an_edit_or_a_reply_even_with_nothing_typed() {
    // An edit whose text was erased by hand.
    let mut app = with_messages(&[(true, "ab"), (false, "theirs")]);
    app.perform(Action::EditLast);
    app.on_event(key(KeyCode::Backspace));
    app.on_event(key(KeyCode::Backspace));
    assert!(app.composer.is_empty());
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(!app.should_quit);
    assert_eq!(app.rooms[0].messages[0].body, "ab");

    // The draft that waited behind the edit is back, not cleared with it.
    let mut app = with_messages(&[(true, "ab")]);
    type_text(&mut app, "draft");
    app.timeline.selected = Some(0);
    app.perform(Action::Edit);
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "draft");

    // A reply that was begun and not written.
    let mut app = with_messages(&[(false, "theirs")]);
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    // With nothing to give up it still only says how to quit.
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.toast.is_some());
    assert!(!app.should_quit);
}

#[test]
fn the_edit_banner_names_the_key_that_cancels() {
    let mut app = with_messages(&[(true, "mine")]);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    app.perform(Action::EditLast);
    redraw(&mut app, &mut terminal);
    find(&terminal, "✎ Editing your message · Esc cancel");

    // In the vim preset Esc goes to the messages; Ctrl-C is what cancels.
    app.keymap = Keymap::from_preset(keymap::Preset::Vim);
    redraw(&mut app, &mut terminal);
    find(&terminal, "✎ Editing your message · Ctrl-C cancel");

    // A key of its own for it is named first.
    app.keymap.apply_rebind(
        Context::Composer,
        Action::CancelCompose,
        KeyCode::F(9),
        KeyModifiers::NONE,
    );
    redraw(&mut app, &mut terminal);
    find(&terminal, "✎ Editing your message · F9 cancel");
    app.on_event(key(KeyCode::F(9)));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
}

#[test]
fn reply_edit_delete_react() {
    let (mut app, _) = drawn();
    // Reply to the newest message.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.focus, Pane::Composer);
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
    type_text(&mut app, "congrats");
    app.on_event(key(KeyCode::Enter));
    let sent = app.rooms[0].messages.last().unwrap();
    assert_eq!(sent.reply_to.as_ref().unwrap().0, "dave");
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // Edit it.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('e')));
    assert_eq!(app.composer.text(), "congrats");
    type_text(&mut app, "!");
    let count = app.rooms[0].messages.len();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), count);
    let edited = app.rooms[0].messages.last().unwrap();
    assert_eq!((edited.body.as_str(), edited.edited), ("congrats!", true));

    // React via standalone QuickReact pill, then un-react.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('r')));
    assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.focus, Pane::Timeline);
    let reactions = &app.rooms[0].messages.last().unwrap().reactions;
    assert_eq!((reactions.len(), reactions[0].key.as_str()), (1, "👍"));
    assert!(app.composer.is_empty());
    app.on_event(key(KeyCode::Char('r')));
    app.on_event(key(KeyCode::Enter));
    assert!(app.rooms[0].messages.last().unwrap().reactions.is_empty());
    // Typing any letter morphs QuickReact into full EmojiPicker carrying the query.
    app.on_event(key(KeyCode::Char('r')));
    type_text(&mut app, "rat");
    assert!(
        matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query == "rat")
    );
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.last().unwrap().reactions[0].key, "🐀");
    app.on_event(key(KeyCode::Char('r')));
    type_text(&mut app, "rat");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Char('r')));
    app.on_event(key(KeyCode::Esc));
    assert!(app.rooms[0].messages.last().unwrap().reactions.is_empty());

    // Copying hands the text to the event loop.
    app.on_event(key(KeyCode::Char('c')));
    assert_eq!(
        app.pending_copy.as_deref().map(String::as_str),
        Some("congrats!")
    );

    // Delete own, refuse to delete or edit someone else's.
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.rooms[0].messages.len(), count - 1);
    assert_eq!(app.rooms[0].messages.last().unwrap().sender, "dave");
    app.on_event(key(KeyCode::Delete));
    app.on_event(key(KeyCode::Char('e')));
    assert_eq!(app.rooms[0].messages.len(), count - 1);
    assert_eq!(app.focus, Pane::Timeline);
    assert!(app.toast.is_some());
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
fn the_room_that_was_left_is_filtered_like_any_other() {
    let (mut app, _terminal) = drawn();
    let left = app.active;
    assert!(!app.rooms[left].shows_unread());
    // Open, it stays in the list whatever the quick filters say...
    app.perform(Action::FilterUnread);
    assert!(app.visible_rooms().contains(&left));
    app.perform(Action::FilterUnread);
    // ...left, it is a room like the others.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(app.cursor_room(), Some(left));
    app.perform(Action::FilterUnread);
    assert!(!app.visible_rooms().contains(&left));
    assert!(app.cursor_room().is_some_and(|room| room != left));
    // Closed with the filter on, the cursor is on a room that is listed.
    let (mut app, _terminal) = drawn();
    app.perform(Action::FilterUnread);
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert!(app.cursor_room().is_some_and(|room| room != left));
}

/// The rooms of `connected`, with no chat open and nothing waiting to be read
/// from the worker's side.
fn closed() -> (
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

fn open_id(app: &App) -> Option<&str> {
    app.room().map(|room| room.id.as_str())
}

#[test]
fn a_closed_chat_keeps_its_draft_and_gives_it_back() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    type_text(&mut app, "half");
    assert_eq!(drain(&mut commands), ["Typing(!a, true)"]);
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    // As a room switch does it: the typing notice is taken back, the draft goes
    // to the store and waits with its room. The worker stops the room's timeline.
    assert_eq!(
        drain(&mut commands),
        ["Typing(!a, false)", "SaveDraft(!a, 4 bytes)", "CloseRoom"]
    );
    assert!(app.composer.is_empty());
    assert_eq!(app.rooms[0].draft, "half");
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // Enter on the room that was left (the cursor is on it): the draft is back,
    // with the cursor at its end.
    app.on_event(key(KeyCode::Enter));
    assert!(!app.chat_closed());
    assert_eq!(open_id(&app), Some("!a"));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.composer.text(), "half");
    assert_eq!(app.composer.cursor(), 4);
    assert!(app.rooms[0].draft.is_empty());
    let seen = drain(&mut commands);
    assert!(seen.contains(&"OpenRoom(!a)".to_owned()), "{seen:?}");
    // Nothing was written meanwhile: nothing is saved again.
    assert!(!seen.iter().any(|c| c.starts_with("SaveDraft")), "{seen:?}");

    // The same by a click on its row.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Alpha");
    app.on_event(click(col, row));
    assert_eq!(open_id(&app), Some("!a"));
    assert_eq!(app.composer.text(), "half");
    assert_eq!(app.focus, Pane::Composer);

    // An edit that was begun is given up before the chat can close, and the
    // draft behind it is what waits.
    app.on_matrix(timeline(&app, vec![remote("1", "me", "mine")]));
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('e')));
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(!app.chat_closed());
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(app.rooms[0].draft, "half");
}

/// A reload of the page opened the room with the newest message, and what was being
/// written in the other one looked lost (phone finding F16).
#[test]
fn the_first_list_opens_the_room_that_was_open_before() {
    let list = || {
        MatrixEvent::Rooms(vec![
            summary("!i", "Invited", RoomCategory::Invite, 0),
            summary("!a", "Alpha", RoomCategory::Room, 3),
            summary("!b", "Beta", RoomCategory::Room, 0),
        ])
    };
    let started = |reopen: Option<&str>| {
        let (handle, commands) = MatrixHandle::for_test();
        let config = crate::config::Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        if let Some(id) = reopen {
            app.set_reopen_room(id.to_owned());
        }
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        (app, commands)
    };
    let (mut app, mut commands) = started(Some("!b"));
    // An empty list decides nothing yet.
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    app.on_matrix(list());
    assert_eq!(app.open_room_id(), Some("!b"));
    assert_eq!(app.cursor_room(), Some(app.active));
    assert!(app.sidebar.reveal_cursor);
    assert_eq!(app.rooms[1].unread, 3, "the other one is not read");
    assert!(
        drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("OpenRoom"))
    );
    // Once: a later list keeps whatever is open.
    app.open_room(1);
    app.on_matrix(list());
    assert_eq!(app.open_room_id(), Some("!a"));
    // Left since, an invitation, or nothing remembered: the first conversation.
    for reopen in [Some("!gone"), Some("!i"), None] {
        let (mut app, _commands) = started(reopen);
        app.on_matrix(list());
        assert_eq!(app.open_room_id(), Some("!a"), "{reopen:?}");
    }
    // Of an account that is logged out: forgotten.
    let (mut app, _commands) = started(Some("!b"));
    app.on_matrix(MatrixEvent::LoggedOut);
    assert_eq!(app.reopen_room, None);
}

#[test]
fn no_chat_opens_by_itself_when_the_room_list_changes() {
    let (mut app, mut terminal, mut commands) = closed();
    let invited = || summary("!i", "Invited", RoomCategory::Invite, 0);
    // The list in another order, with news in the room that was left: its
    // count grows like any other room's.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!a", "Alpha", RoomCategory::Room, 3),
        invited(),
    ]));
    assert!(app.chat_closed());
    assert_eq!(app.rooms[app.active].id, "!a");
    assert_eq!(app.rooms[app.active].unread, 3);
    assert_eq!(app.cursor_room(), Some(app.active));
    assert_eq!(app.focus, Pane::Sidebar);

    // The room that was left is gone (left elsewhere, or removed from it).
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!b", "Beta", RoomCategory::Room, 0),
        invited(),
    ]));
    assert!(app.chat_closed());
    assert!(app.room().is_none());
    assert!(app.active < app.rooms.len());
    assert_eq!(app.cursor_room(), Some(app.active));
    assert!(app.composer.is_empty());
    redraw(&mut app, &mut terminal);
    app.after_draw();
    find(&terminal, "No chat open");

    // Not even the first list after an empty one opens a room.
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    app.after_draw();
    find(&terminal, "no rooms yet");
    find(&terminal, "No chat open");
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!b",
        "Beta",
        RoomCategory::Room,
        0,
    )]));
    assert!(app.chat_closed());
    let seen = drain(&mut commands);
    assert!(
        !seen
            .iter()
            .any(|c| c.starts_with("OpenRoom") || c.starts_with("MarkRead")),
        "{seen:?}"
    );

    // The user opens one: the room under the cursor.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!b"));
    assert_eq!(drain(&mut commands), ["FetchMembers(!b)", "OpenRoom(!b)"]);
}

#[test]
fn nothing_is_read_while_no_chat_is_open() {
    let (mut app, mut terminal, mut commands) = connected();
    let many = |n: usize| -> Vec<Message> {
        (0..n)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect()
    };
    app.timeline.reached_start = true;
    drain(&mut commands);
    app.on_matrix(timeline(&app, many(5)));
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // More arrives for the room after it was closed: updates that were on
    // their way, and one that claims to be current.
    let late = timeline(&app, many(6));
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(drain(&mut commands), ["CloseRoom"]);
    app.on_matrix(late);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: many(7),
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert_eq!(
        app.rooms[0].messages.len(),
        5,
        "nothing is put into the room"
    );
    // The server counts what is unread there, and the list shows it.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 2),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Invite, 0),
    ]));
    for _ in 0..3 {
        frame(&mut app, &mut terminal);
    }
    assert_eq!(app.rooms[0].unread, 2);
    assert!(app.rooms[0].bold);
    // No receipt, no request for history, nothing at all.
    assert_eq!(drain(&mut commands), Vec::<String>::new());

    // Opened again and seen, it is read.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!a"));
    app.timeline.reached_start = true;
    app.on_matrix(timeline(&app, many(7)));
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    assert!(marked_read(&mut commands) >= 1);
}

#[test]
fn a_message_in_the_room_that_was_left_notifies_like_any_other() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    let notice = |room: &str| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: "Alpha".into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight: false,
            thread: None,
        })
    };
    // Open and on screen: the message is being watched.
    app.on_matrix(notice("!a"));
    assert!(app.pending_notices.is_empty());
    // Closed: nobody is looking at it.
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    app.on_matrix(notice("!a"));
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].room_id, "!a");

    // A count that rose there is news as well.
    app.detailed_notices.clear();
    app.shown_notices.clear();
    app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
    let mut alpha = summary("!a", "Alpha", RoomCategory::Room, 2);
    alpha.server_notifications = 2;
    app.on_matrix(MatrixEvent::Rooms(vec![
        alpha,
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Invite, 0),
    ]));
    app.release_count_notices(Duration::ZERO);
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, "2 new messages");
}

#[test]
fn the_room_list_keeps_the_focus_while_no_chat_is_open() {
    let (mut app, mut terminal) = drawn();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    redraw(&mut app, &mut terminal);
    let cursor = app.sidebar.cursor;
    for event in [
        key(KeyCode::Tab),
        key(KeyCode::BackTab),
        key_mod(KeyCode::Left, KeyModifiers::ALT),
        key_mod(KeyCode::Right, KeyModifiers::ALT),
        key_mod(KeyCode::Up, KeyModifiers::ALT),
        key_mod(KeyCode::Down, KeyModifiers::ALT),
        alt('1'),
        alt('2'),
        alt('3'),
        key(KeyCode::PageUp),
        key(KeyCode::PageDown),
    ] {
        app.on_event(event.clone());
        assert_eq!(app.focus, Pane::Sidebar, "{event:?}");
        assert!(app.chat_closed(), "{event:?}");
        // Going nowhere does not move the list's cursor either.
        assert_eq!(app.sidebar.cursor, cursor, "{event:?}");
        assert_eq!(app.timeline.selected, None, "{event:?}");
    }
    // Moving about says nothing.
    assert!(app.toast.is_none());

    // A click where the chat was hits nothing.
    let (col, row) = find(&terminal, "No chat open");
    for (col, row) in [(col, row), (col + 20, row + 2), (col + 20, 27)] {
        app.on_event(click(col, row));
        app.on_event(mouse(MouseEventKind::ScrollUp, col, row));
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Right), col, row));
        assert_eq!(app.focus, Pane::Sidebar);
        assert!(app.chat_closed() && app.modal.is_none());
    }
    assert_eq!(app.timeline.scroll, 0);

    // Letters go where they go in the room list, its filter; a paste too.
    // Nothing lands in a draft nobody sees.
    type_text(&mut app, "bo");
    assert_eq!(app.sidebar.filter.as_str(), "bo");
    app.on_event(InputEvent::Paste("b".into()));
    assert_eq!(app.sidebar.filter.as_str(), "bob");
    assert!(app.composer.is_empty());
    assert!(app.attachments().is_empty());
    // Ctrl-C has no draft to clear.
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.chat_closed());
    assert!(app.rooms.iter().all(|room| room.draft.is_empty()));
}

#[test]
fn what_needs_an_open_chat_does_nothing_without_one() {
    // Every action that has a name, on the demo: none panics, and those about
    // the open chat leave everything as it is.
    for spec in keymap::ACTIONS {
        let (mut app, mut terminal) = drawn();
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        app.perform(spec.action);
        redraw(&mut app, &mut terminal);
        app.after_draw();
        if spec.action.needs_open_chat() {
            assert!(app.chat_closed(), "{}", spec.name);
            assert!(app.modal.is_none(), "{}", spec.name);
            assert!(app.composer.is_empty(), "{}", spec.name);
            assert_eq!(app.focus, Pane::Sidebar, "{}", spec.name);
            assert_eq!(app.timeline.selected, None, "{}", spec.name);
            assert!(app.attachments().is_empty(), "{}", spec.name);
            assert!(app.editor_request.is_none(), "{}", spec.name);
            assert!(app.pending_copy.is_none(), "{}", spec.name);
        }
    }
    // With an account: none of them sends anything.
    for spec in keymap::ACTIONS
        .iter()
        .filter(|spec| spec.action.needs_open_chat())
    {
        let (mut app, mut terminal, mut commands) = closed();
        app.perform(spec.action);
        frame(&mut app, &mut terminal);
        assert_eq!(drain(&mut commands), Vec::<String>::new(), "{}", spec.name);
        assert!(app.chat_closed(), "{}", spec.name);
    }
    // A command says why nothing happened.
    let (mut app, _terminal, _commands) = closed();
    app.perform(Action::Search);
    assert_eq!(toast_text(&app), Some("No chat is open"));

    // The room-level ones are about the room under the cursor, as always in
    // the room list.
    let (mut app, _terminal, _commands) = closed();
    app.perform(Action::RoomInfo);
    match &app.modal {
        Some(Modal::RoomInfo(info)) => assert_eq!(info.room_id, "!a"),
        other => panic!("no room info: {other:?}"),
    }
    assert!(app.chat_closed());
}

#[test]
fn the_palette_offers_nothing_about_a_chat_that_is_not_open() {
    use crate::palette::Target;
    let (mut app, _terminal) = drawn();
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::OpenPalette);
    let Some(Modal::Palette(palette)) = &app.modal else {
        panic!("no palette");
    };
    let entries: Vec<_> = (0..).map_while(|at| palette.entry_at(at)).collect();
    for entry in &entries {
        if let Target::Action(action) = entry.target
            && action.needs_open_chat()
        {
            assert!(!entry.enabled, "{}", entry.title);
        }
    }
    let enabled = |action: Action| {
        entries
            .iter()
            .find(|entry| matches!(entry.target, Target::Action(a) if a == action))
            .unwrap_or_else(|| panic!("no entry for {action:?}"))
            .enabled
    };
    assert!(!enabled(Action::Attach));
    assert!(!enabled(Action::OpenEmoji));
    assert!(!enabled(Action::Search));
    assert!(!enabled(Action::Focus(Pane::Composer)));
    assert!(!enabled(Action::ToggleUnread));
    assert!(enabled(Action::SearchEverywhere));
    assert!(enabled(Action::FocusRoomFilter));
    assert!(enabled(Action::RoomInfo));
    assert!(enabled(Action::NewRoom));
    // No room is "the current one".
    for entry in &entries {
        if matches!(entry.target, Target::Room(_)) {
            assert_ne!(entry.hint.as_deref(), Some("current"), "{}", entry.title);
        }
    }
}

#[test]
fn everything_that_opens_a_room_opens_one_again() {
    // The notification of another room, and of the room that was left.
    for room in ["!b", "!a"] {
        let (mut app, _terminal, mut commands) = closed();
        app.on_matrix(MatrixEvent::NoticeClicked {
            room_id: room.into(),
            event: None,
        });
        assert_eq!(open_id(&app), Some(room));
        assert_eq!(app.focus, Pane::Composer);
        let seen = drain(&mut commands);
        assert!(seen.contains(&format!("OpenRoom({room})")), "{seen:?}");
    }

    // A link to a room.
    let (mut app, _terminal, mut commands) = closed();
    app.rooms[1].id = "!b:example.org".into();
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org"));
    assert_eq!(open_id(&app), Some("!b:example.org"));
    assert!(drain(&mut commands).contains(&"OpenRoom(!b:example.org)".to_owned()));

    // The command palette's list of rooms.
    let (mut app, _terminal, mut commands) = closed();
    app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
    type_text(&mut app, "Beta");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!b"));
    assert_eq!(app.focus, Pane::Composer);
    assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));

    // The room list's filter, then Enter.
    let (mut app, _terminal, _commands) = closed();
    app.on_event(key_mod(KeyCode::Char('k'), KeyModifiers::CONTROL));
    type_text(&mut app, "bet");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!b"));

    // Ctrl-↓ and Ctrl-↑ step from the list's cursor, which is on the room that
    // was left, and the room that opens is the one to write in.
    let (mut app, _terminal, mut commands) = closed();
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(open_id(&app), Some("!b"));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.cursor_room(), app.open_index());
    assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));
    let (mut app, _terminal, _commands) = closed();
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(open_id(&app), Some("!i"));
    assert_eq!(app.cursor_room(), app.open_index());

    // A jump to a message (a search hit, a link to a message): in another room,
    // and in the room that was left, whose messages are not on screen.
    for room in ["!b", "!a"] {
        let (mut app, _terminal, mut commands) = closed();
        app.rooms[0].messages = vec![remote("1", "ann", "already loaded")];
        app.jump_to_event(room.into(), "$ev1".into(), None);
        let generation = app.next_gen;
        assert_eq!(
            drain(&mut commands),
            [format!("OpenEvent({room}, generation {generation})")]
        );
        // Until it arrives nothing changes.
        assert!(app.chat_closed());
        assert_eq!(app.timeline.selected, None);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: room.into(),
            generation,
            messages: vec![remote("1", "ann", "the one")],
            reached_start: true,
            detached: None,
        });
        assert_eq!(open_id(&app), Some(room));
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(app.messages().len(), 1);
    }

    // An invitation: opened from the list, then accepted.
    let (mut app, _terminal, mut commands) = closed();
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(open_id(&app), Some("!i"));
    drain(&mut commands);
    app.perform(Action::AcceptInvite);
    assert_eq!(drain(&mut commands), ["Join(!i)"]);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!i", "Invited", RoomCategory::Room, 0),
    ]));
    assert_eq!(open_id(&app), Some("!i"));
    assert!(drain(&mut commands).contains(&"OpenRoom(!i)".to_owned()));

    // A room that was asked for (joined by a command, created, a chat begun)
    // opens when the list has it.
    let (mut app, _terminal, mut commands) = closed();
    app.manage.record_pending_open("!n".into());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
        summary("!n", "New", RoomCategory::Room, 0),
    ]));
    assert_eq!(open_id(&app), Some("!n"));
    assert_eq!(app.focus, Pane::Composer);
    assert!(drain(&mut commands).contains(&"OpenRoom(!n)".to_owned()));

    // In the demo, a thread from the list of a room's threads.
    let (mut app, _terminal) = drawn();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    let left = app.active;
    app.jump_to_event(app.rooms[left].id.clone(), "demo:0".into(), None);
    assert_eq!(app.open_index(), Some(left));
    assert_eq!(app.timeline.selected, Some(0));
}

#[test]
fn with_the_setting_off_escape_stops_at_the_composer() {
    use crate::modal::Setting;
    let config = Config {
        esc_closes_chat: false,
        ..Config::default()
    };
    assert!(!App::new(&config, std::path::PathBuf::new(), None).esc_closes_chat);
    assert!(App::new(&Config::default(), std::path::PathBuf::new(), None).esc_closes_chat);

    let (mut app, mut terminal, mut commands) = connected();
    let dir = std::env::temp_dir().join(format!("matrix-rat-esc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("config.toml");
    app.set_config_file(&file);
    // The settings row (and the palette's entry) writes it to the configuration.
    app.perform(Action::Setting(Setting::EscClosesChat));
    assert!(!app.esc_closes_chat);
    assert!(!Config::load(&file).unwrap().esc_closes_chat);
    assert_eq!(app.setting_value(Setting::EscClosesChat), "off");

    drain(&mut commands);
    type_text(&mut app, "x");
    drain(&mut commands);
    for _ in 0..3 {
        app.on_event(key(KeyCode::Esc));
        assert!(!app.chat_closed());
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(open_id(&app), Some("!a"));
        assert_eq!(app.composer.text(), "x");
    }
    assert_eq!(drain(&mut commands), Vec::<String>::new());
    // The steps before it are as they are with it on.
    app.on_event(alt('1'));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);
    redraw(&mut app, &mut terminal);
    find(&terminal, "Alpha");

    // On again, the chat closes; switched off with no chat open, the room that
    // was left is back: there is no such state without the setting.
    app.perform(Action::Setting(Setting::EscClosesChat));
    assert!(Config::load(&file).unwrap().esc_closes_chat);
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    app.perform(Action::Setting(Setting::EscClosesChat));
    assert!(!app.chat_closed());
    assert_eq!(open_id(&app), Some("!a"));
    assert_eq!(app.composer.text(), "x");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn closing_the_chat_shows_a_room_list_that_was_put_away() {
    let (mut app, mut terminal) = drawn();
    app.perform(Action::ToggleSidebar);
    assert!(app.sidebar.hidden);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("1 Rooms"));

    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed());
    assert_eq!(app.focus, Pane::Sidebar);
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    // The list is the one pane there is; the setting is as the user left it.
    assert!(screen.contains("1 Rooms"), "{screen}");
    assert!(!screen.contains("Type a message"), "{screen}");
    assert!(app.sidebar.hidden);

    // Shown again by its key, the list keeps the focus, next to the empty chat
    // area; put away again, it stays: it is all there is to see.
    app.perform(Action::ToggleSidebar);
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(screen.contains("1 Rooms") && screen.contains("No chat open"));
    app.perform(Action::ToggleSidebar);
    assert_eq!(app.focus, Pane::Sidebar);
    redraw(&mut app, &mut terminal);
    assert!(screen_text(&terminal).contains("1 Rooms"));

    // A room is opened: the list is put away again.
    app.on_event(key(KeyCode::Enter));
    assert!(!app.chat_closed());
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(!screen.contains("1 Rooms"), "{screen}");
    assert!(screen.contains("Type a message"), "{screen}");

    // In a narrow window the list takes the chat's place in the same way.
    let (mut app, _) = drawn();
    let mut narrow = Terminal::new(TestBackend::new(50, 20)).unwrap();
    redraw(&mut app, &mut narrow);
    assert!(!screen_text(&narrow).contains("1 Rooms"));
    app.on_event(key(KeyCode::Esc));
    redraw(&mut app, &mut narrow);
    let screen = screen_text(&narrow);
    assert!(screen.contains("1 Rooms"), "{screen}");
    assert!(!screen.contains("No chat open"), "{screen}");
}

#[test]
fn a_new_session_starts_with_a_room_open_again() {
    let (mut app, _terminal, mut commands) = closed();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(!app.chat_closed());
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
    ]));
    assert_eq!(open_id(&app), Some("!a"));
    assert!(drain(&mut commands).contains(&"OpenRoom(!a)".to_owned()));
}

#[test]
fn filter_then_enter_opens_the_match() {
    let (mut app, _) = drawn();
    app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
    type_text(&mut app, "nix");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[app.active].name, "nixos");
    assert_eq!(app.focus, Pane::Composer);
    assert!(app.sidebar.filter.is_empty());
}

#[test]
fn drafts_stay_with_their_room_and_edits_do_not_leak() {
    let (mut app, _) = drawn();
    type_text(&mut app, "draft for rust");
    app.open_room(2);
    assert!(app.composer.is_empty());
    type_text(&mut app, "draft for bob");
    app.open_room(0);
    assert_eq!(app.composer.text(), "draft for rust");
    app.composer.take();

    // Start editing in room 0, then switch: the edit text must not follow.
    app.timeline.selected = Some(5);
    app.focus = Pane::Timeline;
    app.on_event(key(KeyCode::Char('e')));
    assert!(matches!(app.compose_mode, ComposeMode::Edit(5)));
    app.open_room(2);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "draft for bob");
    app.open_room(0);
    assert!(app.composer.is_empty());
}

#[test]
fn no_rooms_is_a_calm_empty_state() {
    let (mut app, mut terminal) = drawn();
    app.rooms.clear();
    redraw(&mut app, &mut terminal);
    type_text(&mut app, "hello");
    for code in [
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Enter,
        KeyCode::Delete,
        KeyCode::Tab,
    ] {
        app.on_event(key(code));
        app.on_event(key(KeyCode::Char('e')));
        app.on_event(key(KeyCode::Char('r')));
        redraw(&mut app, &mut terminal);
    }
    app.on_event(click(40, 10));
    app.on_event(click(5, 5));
    redraw(&mut app, &mut terminal);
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

fn alt(c: char) -> InputEvent {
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

fn summary(id: &str, name: &str, category: RoomCategory, notifications: u64) -> RoomSummary {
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

#[test]
fn room_updates_keep_the_open_room_and_its_draft() {
    let (mut app, mut terminal) = drawn();
    app.rooms.clear();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Person, 2),
        summary("!c", "Gamma", RoomCategory::Invite, 0),
    ]));
    redraw(&mut app, &mut terminal);
    assert_eq!(app.rooms[app.active].id, "!a");
    app.open_room(1);
    type_text(&mut app, "draft");
    // The server reorders and renames; Beta moves to the front, Alpha disappears.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!b", "Beta renamed", RoomCategory::Favourite, 0),
        summary("!c", "Gamma", RoomCategory::Invite, 0),
        summary("!d", "Delta", RoomCategory::Room, 7),
    ]));
    assert_eq!(app.rooms[app.active].id, "!b");
    assert_eq!(app.rooms[app.active].name, "Beta renamed");
    assert_eq!(app.composer.text(), "draft");
    assert_eq!(app.rooms[2].unread, 7);
    redraw(&mut app, &mut terminal);
    find(&terminal, "Invites");

    // The open room vanishes: fall back to the first one without panicking.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!d",
        "Delta",
        RoomCategory::Room,
        0,
    )]));
    assert_eq!(app.rooms[app.active].id, "!d");
    app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    redraw(&mut app, &mut terminal);
}

/// An app connected to a fake worker, with two joined rooms and one invitation.
fn connected() -> (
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

fn drain(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        seen.push(command.describe());
    }
    seen
}

fn remote(id: &str, sender: &str, body: &str) -> Message {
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

fn timeline(app: &App, messages: Vec<Message>) -> MatrixEvent {
    MatrixEvent::Timeline {
        room_id: app.rooms[app.active].id.clone(),
        generation: app.generation,
        messages,
        reached_start: false,
        detached: None,
    }
}

#[test]
fn timeline_requests_and_stale_updates() {
    let (mut app, mut terminal, mut commands) = connected();
    // The first room list opens the first room and asks for its history.
    let seen = drain(&mut commands);
    assert!(seen.contains(&"OpenRoom(!a)".to_owned()), "{seen:?}");

    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    assert_eq!(app.rooms[0].messages.len(), 1);

    // An update from before the room switch must not land in the new room.
    let stale = timeline(&app, vec![remote("9", "ann", "late")]);
    app.open_room(1);
    assert!(drain(&mut commands).contains(&"OpenRoom(!b)".to_owned()));
    app.on_matrix(stale);
    assert!(app.rooms[1].messages.is_empty());
    // Same room id but an old generation is dropped too.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!b".into(),
        generation: app.generation - 1,
        messages: vec![remote("9", "ann", "late")],
        reached_start: false,
        detached: None,
    });
    assert!(app.rooms[1].messages.is_empty());
    redraw(&mut app, &mut terminal);
    find(&terminal, "Loading messages");
}

#[test]
fn history_is_requested_once_until_it_arrives() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    redraw(&mut app, &mut terminal);
    app.after_draw();
    let seen = drain(&mut commands);
    assert_eq!(
        seen.iter().filter(|c| *c == "Paginate(!a)").count(),
        1,
        "{seen:?}"
    );
    // Done, more exists: the next draw at the top asks again.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    // The start of the room was reached: no more requests.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: true,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
}

/// A page of older messages that could not be loaded is not the start of the
/// room (the worker said so before, and older history stayed out of reach until the
/// room was opened again). The view says it could not load them, does not ask again
/// at once (a server that is down would be asked over and over), and asks again once
/// the sync is back, or by itself after a pause that grows. An empty room says it
/// could not load its messages, not that it has none.
#[test]
fn a_failed_page_of_history_is_asked_again_and_never_reads_as_the_start() {
    let paginate = "Paginate(!a)".to_owned();
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));

    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    assert!(!app.timeline.reached_start && !app.timeline.loading_older);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&paginate), "not at once");
    find(&terminal, "could not");

    // The sync is back: asked again as soon as the top is on screen.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));
    redraw(&mut app, &mut terminal);
    find(&terminal, "loading older messages");

    // It fails again: the second pause is longer than the first.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    let failed = crate::time::Instant::now();
    app.older_retry_tick(failed + Duration::from_secs(14));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&paginate), "not before 15 s");
    app.older_retry_tick(failed + Duration::from_secs(16));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate), "after 15 s");
    // Loaded at last: the next failure waits the first pause again.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert_eq!(app.timeline.older_failures, 0);
    assert_eq!(older_retry_pause(1), Duration::from_secs(5));
    assert_eq!(older_retry_pause(3), Duration::from_secs(45));
    assert_eq!(older_retry_pause(u8::MAX), Duration::from_secs(60));

    // An empty room whose messages could not be loaded.
    app.open_room(1);
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!b".into(),
        generation: app.generation,
        messages: Vec::new(),
        reached_start: false,
        detached: None,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!b)".to_owned()));
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    redraw(&mut app, &mut terminal);
    find(&terminal, "Could not load the messages");
    assert!(
        !screen_text(&terminal).contains("No messages yet"),
        "an empty room it is not"
    );
}

/// On a phone the room list covers the chat: how far it is scrolled is only set right
/// when it is drawn again. PageUp before that still ends at the oldest message.
#[test]
fn jump_to_the_oldest_and_page_up_under_the_room_list_end_at_the_oldest_message() {
    let (mut app, _, _commands) = connected();
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let messages: Vec<Message> = (0..80)
        .map(|n| remote(&n.to_string(), "ann", &format!("message no. {n}.")))
        .collect();
    app.on_matrix(timeline(&app, messages));
    redraw(&mut app, &mut terminal);
    find(&terminal, "message no. 79.");
    app.set_focus(Pane::Sidebar);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("message no."));
    app.perform(Action::JumpToOldest);
    app.perform(Action::PageUp);
    app.set_focus(Pane::Composer);
    redraw(&mut app, &mut terminal);
    find(&terminal, "message no. 0.");
}

/// In a room with more than a screen of messages, older history that could not be
/// loaded keeps its note while its place is on screen (the pause alone asks nothing
/// there: scrolling up does), is asked for again once the sync is back, and its note
/// is not drawn over newer messages once scrolled down.
#[test]
fn a_failed_page_in_a_full_room_keeps_its_note_and_is_asked_again_when_the_sync_is_back() {
    let paginate = "Paginate(!a)".to_owned();
    let (mut app, mut terminal, mut commands) = connected();
    let messages: Vec<Message> = (0..80)
        .map(|n| remote(&n.to_string(), "ann", &format!("message {n}")))
        .collect();
    app.on_matrix(timeline(&app, messages));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(app.timeline.view_full);
    drain(&mut commands);
    // Up to the oldest: asked for.
    app.perform(Action::JumpToOldest);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    redraw(&mut app, &mut terminal);
    find(&terminal, "could not");

    // The pause is over: in a full view nothing is asked by itself, and the note stays.
    app.older_retry_tick(crate::time::Instant::now() + Duration::from_secs(6));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&paginate));
    find(&terminal, "could not");

    // The sync is back: asked again at once.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&paginate));

    // It fails again; scrolled down to the newest, the note is not drawn.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    app.perform(Action::JumpToNewest);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("could not"));
}

/// The start of the room was reached, then the SDK cleared it and kept only its
/// latest messages (a sync that missed some): the worker says so before the timeline
/// that follows, which is not empty, and the app asks for older messages again. A
/// reset of another room or opening is not this one's.
#[test]
fn a_reset_timeline_asks_for_older_messages_again() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: vec![remote("1", "ann", "hello")],
        reached_start: true,
        detached: None,
    });
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

    // Not this opening's, nor this room's: nothing changes.
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation - 1,
    });
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!b".into(),
        generation: app.generation,
    });
    // A timeline short of the start alone says nothing of what was loaded.
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    assert!(app.timeline.reached_start);

    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(&app, vec![remote("9", "ann", "after the gap")]));
    assert!(!app.timeline.reached_start);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    // And the start, once loaded again, is known again.
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: true,
    });
    assert!(app.timeline.reached_start);
}

/// A slice around an event that the SDK reloads is back to its first window: the
/// reset forgets the end as well as the start, and the slice after it (whose
/// flags the worker forgot too) leaves both unreached.
#[test]
fn a_reset_slice_around_an_event_forgets_its_end_too() {
    let (mut app, _terminal, _commands) = connected();
    let slice = |app: &App, reached_end: bool| {
        let mut event = detached_timeline(
            "!a",
            app.generation,
            "$5",
            None,
            reached_end,
            vec![remote("5", "ann", "the event")],
        );
        if let MatrixEvent::Timeline { reached_start, .. } = &mut event {
            *reached_start = reached_end;
        }
        event
    };
    app.on_matrix(slice(&app, true));
    assert!(app.timeline.detached);
    assert!(app.timeline.reached_start && app.timeline.reached_end);
    app.timeline.empty_batches = 3;
    app.timeline.empty_forward_batches = 2;
    app.timeline.loading_older = true;
    app.timeline.loading_newer = true;

    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    assert!(!app.timeline.reached_start && !app.timeline.reached_end);
    assert_eq!(app.timeline.empty_batches, 0);
    assert_eq!(app.timeline.empty_forward_batches, 0);
    assert!(!app.timeline.loading_older && !app.timeline.loading_newer);
    app.on_matrix(slice(&app, false));
    assert!(app.timeline.detached);
    assert!(!app.timeline.reached_start && !app.timeline.reached_end);
}

#[test]
fn failed_pagination_stops_auto_fill_without_overflow_or_false_start() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    let _ = drain(&mut commands);
    // Unfilled viewport auto-fills once on draw.
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    assert!(app.timeline.loading_older);

    // Pagination error stops auto-fill without setting reached_start.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: false,
    });
    assert!(!app.timeline.loading_older);
    assert!(!app.timeline.reached_start);
    assert!(app.timeline.auto_fill_failed);

    // Drawing again MUST NOT auto-fill in a loop.
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

    // Explicit user retry (arming older pagination) sends Paginate; an empty answer
    // afterward does not overflow `empty_batches` and keeps auto-fill paused.
    app.timeline.older_armed = true;
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert!(!app.timeline.reached_start);
    assert!(app.timeline.auto_fill_failed);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(!drain(&mut commands).contains(&"Paginate(!a)".to_owned()));

    // Once a later retry actually grows the timeline, auto-fill re-arms cleanly.
    app.timeline.older_armed = true;
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).contains(&"Paginate(!a)".to_owned()));
    app.on_matrix(timeline(
        &app,
        vec![remote("0", "ann", "older"), remote("1", "ann", "hello")],
    ));
    app.on_matrix(MatrixEvent::Paginated {
        generation: app.generation,
        reached_start: false,
    });
    assert!(!app.timeline.auto_fill_failed);
}

#[test]
fn selection_and_reply_follow_their_message_when_history_loads() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(
        &app,
        vec![remote("1", "ann", "first"), remote("2", "me", "second")],
    ));
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(0));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(1));

    // Older history arrives in front, with a system line mixed in, and the SDK's
    // read marker, which is not shown: nothing was unread when the room was
    // opened (see `unread` for the line that is shown when something was).
    let system = Message {
        id: "s".into(),
        kind: MsgKind::System,
        body: "ann joined".into(),
        ..Message::default()
    };
    let marker = Message {
        id: "m".into(),
        kind: MsgKind::ReadMarker,
        ..Message::default()
    };
    app.on_matrix(timeline(
        &app,
        vec![
            remote("0", "ann", "older"),
            system,
            remote("1", "ann", "first"),
            marker,
            remote("2", "me", "second"),
        ],
    ));
    assert_eq!(app.timeline.selected, Some(3));
    assert_eq!(app.compose_mode, ComposeMode::Reply(2));
    // Moving up skips the system line.
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(2));
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(0));

    // Send the reply: it names the right event and clears the draft.
    app.on_event(key(KeyCode::Esc));
    drain(&mut commands);
    type_text(&mut app, "**hi**");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).contains(&"Send(!a)".to_owned()));
    assert!(app.composer.is_empty());
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // (EditLast edits our latest message.)
    app.perform(Action::EditLast);
    assert_eq!(app.composer.text(), "second");
    app.on_matrix(timeline(&app, vec![remote("0", "ann", "older")]));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());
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

/// A note of more than a few words takes longer to read, also in a window where all of it
/// fits.
#[test]
fn a_long_note_stays_longer_than_a_short_one() {
    let (mut app, mut terminal, _commands) = connected();
    let mut stays = |note: &str, seconds| {
        app.on_matrix(MatrixEvent::ActionFailed(note.into()));
        redraw(&mut app, &mut terminal);
        let (_, since) = app.toast.as_mut().unwrap();
        *since = Instant::now()
            .checked_sub(Duration::from_secs(seconds))
            .unwrap();
        app.on_tick();
        app.toast.is_some()
    };
    assert!(stays("Could not send: offline", 2));
    assert!(!stays("Could not send: offline", 4));
    let long = "@bob:example.org asks to verify you, but this device is not verified itself.";
    assert!(stays(long, 7));
    assert!(!stays(long, 9));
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

#[test]
fn links_open_by_click_and_key() {
    let (mut app, mut terminal) = drawn();
    let last = app.rooms[0].messages.len() - 1;
    app.rooms[0].messages[last].html =
        Some("see <a href=\"https://example.org/x\">the page</a> now".into());
    app.timeline_rev += 1;
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "the page");
    app.on_event(click(col + 2, row));
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Opening https://example.org/x"
    );
    assert_eq!(app.timeline.selected, Some(last));
    // Clicking beside the link selects the message without opening anything.
    app.on_event(key(KeyCode::Esc));
    app.toast = None;
    app.on_event(click(col - 3, row));
    assert!(app.toast.is_none());
    assert_eq!(app.timeline.selected, Some(last));
    app.on_event(key(KeyCode::Char('o')));
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Opening https://example.org/x"
    );
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('o')));
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Nothing to open in this message"
    );
}

#[test]
fn view_stays_put_when_messages_arrive_while_reading_history() {
    let (mut app, mut terminal, _commands) = connected();
    let many = |n: usize| -> Vec<Message> {
        (0..n)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect()
    };
    app.on_matrix(timeline(&app, many(60)));
    redraw(&mut app, &mut terminal);
    // Scroll up, note what is at the top of the view.
    app.timeline.scroll = 20;
    redraw(&mut app, &mut terminal);
    let before = format!("{}", terminal.backend());
    app.on_matrix(timeline(&app, many(63)));
    redraw(&mut app, &mut terminal);
    assert_eq!(format!("{}", terminal.backend()), before);
    // At the bottom, new messages are shown as they arrive.
    app.timeline.scroll = 0;
    app.on_matrix(timeline(&app, many(64)));
    redraw(&mut app, &mut terminal);
    find(&terminal, "message 63");
}

#[test]
fn typing_notices_and_retry() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    type_text(&mut app, "he");
    // One notice for a burst of typing, not one per key.
    assert_eq!(drain(&mut commands), ["Typing(!a, true)"]);
    // Commands are not announced as typing.
    app.composer.take();
    app.on_event(key(KeyCode::Char('/')));
    assert_eq!(drain(&mut commands), ["Typing(!a, false)"]);
    app.composer.take();
    type_text(&mut app, "hello");
    drain(&mut commands);
    // Switching rooms stops the notice in the room we leave.
    app.open_room(1);
    assert!(drain(&mut commands).contains(&"Typing(!a, false)".to_owned()));
    // Sending stops it too.
    type_text(&mut app, "x");
    app.on_event(key(KeyCode::Enter));
    let seen = drain(&mut commands);
    // Stored before it goes, and it stays the stored draft until the send queue
    // holds the message.
    assert_eq!(
        seen[seen.len() - 3..],
        ["SaveDraft(!b, 1 bytes)", "Send(!b)", "Typing(!b, false)"],
        "{seen:?}"
    );
    assert_eq!(
        seen.iter()
            .filter(|seen| seen.starts_with("SaveDraft"))
            .count(),
        1
    );

    // A failed message offers retry on Enter and discard on Delete.
    let mut failed = remote("9", "me", "did not go");
    failed.state = SendState::Failed;
    failed.item = Some(ItemRef::Transaction("txn1".into()));
    app.on_matrix(timeline(&app, vec![failed]));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    redraw(&mut app, &mut terminal);
    find(&terminal, "try again");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Delete));
    // Discarded, its text comes back into the composer.
    assert_eq!(drain(&mut commands)[..2], ["Retry(!b)", "Redact(!b)"]);
    assert_eq!(app.composer.text(), "did not go");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    app.composer.take();
    app.on_event(key(KeyCode::Esc));
    drain(&mut commands);

    // Switched off in the config: no notices at all.
    app.typing_notices = false;
    type_text(&mut app, "quiet");
    assert!(drain(&mut commands).is_empty());
}

/// Others see "typing" only for what the user types: not when a discarded message
/// comes back, not for a waiting draft while the user scrolls, not for the draft
/// another room brings along. The next key typed is typing again.
#[test]
fn only_what_is_typed_tells_the_room_we_are_typing() {
    let (mut app, mut terminal, mut commands) = connected();
    let typing = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .into_iter()
            .filter(|seen| seen.starts_with("Typing"))
            .collect::<Vec<_>>()
    };
    let mut failed = remote("9", "me", "did not go");
    failed.state = SendState::Failed;
    failed.item = Some(ItemRef::Transaction("txn1".into()));
    app.on_matrix(timeline(&app, vec![failed]));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.composer.text(), "did not go");
    assert_eq!(typing(&mut commands), Vec::<String>::new());

    // Long after, a scroll while the draft waits.
    app.typing_sent = None;
    app.on_event(InputEvent::Scroll {
        column: 0,
        row: 0,
        lines: -1,
    });
    assert_eq!(typing(&mut commands), Vec::<String>::new());

    // Typed on: typing.
    app.perform(Action::Focus(Pane::Composer));
    app.on_event(key(KeyCode::Char('!')));
    assert_eq!(typing(&mut commands), ["Typing(!a, true)"]);

    // The next room has a draft of its own: it comes along, and is no typing there.
    app.rooms[1].draft = "waiting in beta".to_owned();
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(app.room_id().as_deref(), Some("!b"));
    assert_eq!(app.composer.text(), "waiting in beta");
    assert_eq!(typing(&mut commands), ["Typing(!a, false)"]);
}

/// Esc on a command written over a draft (kept aside meanwhile), or on an
/// `/upload` command, brings the draft back: put back, not typed, so no typing
/// notice. Before, the room was told we were typing.
#[test]
fn a_draft_back_from_a_command_given_up_is_no_typing() {
    let (mut app, _terminal, mut commands) = connected();
    let typing = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .into_iter()
            .filter(|seen| seen.starts_with("Typing"))
            .collect::<Vec<_>>()
    };
    app.perform(Action::Focus(Pane::Composer));
    app.composer.set_text("real draft");
    app.stash_draft_for_command("/topic ");
    assert_eq!(app.composer.text(), "/topic ");
    app.typing_sent = None;
    drain(&mut commands);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "real draft");
    assert_eq!(typing(&mut commands), Vec::<String>::new());

    app.composer.set_text("/upload ");
    app.attach
        .merge_stashed_draft(("!a".to_owned(), None), "caption words".to_owned());
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "caption words");
    assert_eq!(typing(&mut commands), Vec::<String>::new());
}

/// A send of ours whose file was lost (a reload of the page in the browser): the
/// status line offers no "try again", Enter does not try it again but says what
/// works, and Del discards it, as any message that was not sent.
#[test]
fn a_lost_send_is_discarded_not_tried_again() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut lost = remote("9", "me", "clip.mp4");
    lost.state = SendState::Failed;
    lost.item = Some(ItemRef::Transaction("txn1".into()));
    lost.send_error =
        Some("the file was lost when the page reloaded. Discard this message, then attach the file again.".into());
    lost.send_lost = true;
    app.on_matrix(timeline(&app, vec![lost]));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    redraw(&mut app, &mut terminal);
    let screen = format!("{}", terminal.backend());
    let status = screen.lines().last().unwrap();
    assert!(!status.contains("try again"), "{status}");
    assert!(status.contains("Del discard"), "{status}");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty(), "nothing tried again");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    let toast = app
        .toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .unwrap_or("");
    assert!(
        toast.starts_with("Not sent: the file was lost")
            && toast.ends_with("Discard this message, then attach the file again."),
        "{toast}"
    );
    app.on_event(key(KeyCode::Delete));
    assert_eq!(drain(&mut commands), ["Redact(!a)"]);
}

/// Discard (Del) on a message of ours that was not sent takes it out of the
/// send queue and puts its text back into the composer, above what is there. Before,
/// one click lost it. A message that went out is deleted as before.
#[test]
fn a_discarded_message_that_was_not_sent_comes_back_into_the_composer() {
    let (mut app, _terminal, mut commands) = connected();
    let mut failed = remote("9", "me", "the words I wrote");
    failed.state = SendState::Failed;
    failed.item = Some(ItemRef::Transaction("txn1".into()));
    let mut waiting = remote("10", "me", "waves");
    waiting.kind = MsgKind::Emote;
    waiting.state = SendState::Sending;
    waiting.item = Some(ItemRef::Transaction("txn2".into()));
    app.on_matrix(timeline(&app, vec![failed, waiting]));
    type_text(&mut app, "since");
    drain(&mut commands);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(
        drain(&mut commands),
        ["Redact(!a)", "SaveDraft(!a, 24 bytes)"]
    );
    assert_eq!(app.composer.text(), "the words I wrote\n\nsince");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _)| text == "Discarded: the text is back in the composer")
    );

    app.composer.take();
    app.timeline.selected = Some(1);
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "/me waves");

    // Sent: deleted, nothing comes back.
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![remote("11", "me", "out there")]));
    drain(&mut commands);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(drain(&mut commands), ["Redact(!a)"]);
    assert_eq!(app.composer.text(), "");
}

/// Discarded, a message of ours that was not sent comes back as it would be typed
/// again: a notice as `/notice`, text that began with `/` escaped (else `//quit`,
/// sent as the text "/quit", would come back as the command). A picture, a sticker
/// or a poll puts nothing into the composer (what stands for them there is no
/// message), and Del again on the same one, before the timeline shows it gone, puts
/// nothing back a second time.
#[test]
fn a_discarded_message_comes_back_only_as_it_would_be_typed_again() {
    let unsent = |id: &str, body: &str| {
        let mut message = remote(id, "me", body);
        message.state = SendState::Failed;
        message.item = Some(ItemRef::Transaction(format!("txn{id}")));
        message
    };
    let picture = |sticker: bool| crate::model::ImageInfo {
        key: String::new(),
        source: crate::model::ImageSource::Demo,
        name: "photo.png".into(),
        caption: None,
        dimensions: None,
        size: None,
        mime: None,
        sticker,
        blurhash: None,
        animated: None,
    };
    let mut notice = unsent("1", "Heads up");
    notice.kind = MsgKind::Notice;
    let slash = unsent("2", "/quit");
    let mut image = unsent("3", "🖼  photo.png");
    image.image = Some(picture(false));
    let mut sticker = unsent("4", "[sticker] wave");
    sticker.image = Some(picture(true));
    let mut poll = unsent("5", "Lunch?\n1. Pizza\n2. Soup");
    poll.poll = Some(crate::model::PollInfo::default());
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![notice, slash, image, sticker, poll]));
    drain(&mut commands);
    let discard = |app: &mut App, index: usize| {
        app.timeline.selected = Some(index);
        app.perform(Action::Delete);
        app.composer.take()
    };

    assert_eq!(discard(&mut app, 0), "/notice Heads up");
    assert_eq!(discard(&mut app, 1), "//quit");
    for index in 2..5 {
        app.toast = None;
        assert_eq!(discard(&mut app, index), "", "{index}");
        assert!(app.toast.is_none(), "{index}");
    }
    assert_eq!(
        drain(&mut commands)
            .iter()
            .filter(|command| command.starts_with("Redact"))
            .count(),
        5
    );

    // Del twice on one (its text, back, changed meanwhile): deleted again, its text
    // back once. Not again above what it became.
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![unsent("6", "the words I wrote")]));
    drain(&mut commands);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "the words I wrote");
    app.composer.set_text("the words I wrote, and more");
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "the words I wrote, and more");
    assert_eq!(
        drain(&mut commands),
        ["Redact(!a)", "SaveDraft(!a, 17 bytes)", "Redact(!a)"]
    );
}

/// A change of ours that could not be sent, on our own message or someone else's
/// (our reaction, our deletion as a moderator): Enter tries it again and Del throws
/// it away, not the reason popup nor the "only your own" toast; the status line
/// names what Del throws away.
#[test]
fn failed_changes_are_tried_again_or_discarded() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut edited = remote("1", "me", "Fixed the typo");
    edited.edited = true;
    edited.edit_error = Some("not allowed in this room".into());
    let mut reacted = remote("2", "ann", "Ship it");
    reacted.reactions = vec![Reaction {
        key: "👍".into(),
        count: 1,
        own: true,
        failed: true,
    }];
    let mut deleted = remote("3", "ann", "Message deleted");
    deleted.kind = MsgKind::Redacted;
    deleted.delete_error = Some("not allowed in this room".into());
    let mut both = remote("4", "me", "Two things");
    both.edit_error = Some("not allowed in this room".into());
    both.reactions = reacted.reactions.clone();
    app.on_matrix(timeline(&app, vec![edited, reacted, deleted, both]));
    // Someone else's message would ask for a reason here.
    app.rooms[app.active].power.can_redact_other = true;
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    for (index, hint) in [
        (3, "discard"),
        (2, "keep message"),
        (1, "remove reaction"),
        (0, "discard edit"),
    ] {
        app.timeline.selected = Some(index);
        redraw(&mut app, &mut terminal);
        let screen = format!("{}", terminal.backend());
        let status = screen.lines().last().unwrap();
        assert!(status.contains("try again"), "{status}");
        assert!(status.contains(&format!("Del {hint}")), "{status}");
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Delete));
        assert_eq!(
            drain(&mut commands),
            ["Retry(!a)", "Discard(!a)"],
            "{index}"
        );
        assert!(app.modal.is_none(), "no reason popup");
        assert!(app.toast.is_none(), "no toast");
        assert_eq!(app.compose_mode, ComposeMode::Normal);
    }
    // Once nothing failed, Del on someone else's message asks for a reason again.
    app.rooms[app.active].messages[1].reactions[0].failed = false;
    app.timeline.selected = Some(1);
    app.on_event(key(KeyCode::Delete));
    assert!(app.modal.is_some());
    assert!(drain(&mut commands).is_empty());
}

/// Draws a frame and runs what follows a draw, like the event loop does.
fn frame(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    redraw(app, terminal);
    app.after_draw();
}

fn marked_read(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> usize {
    drain(commands)
        .iter()
        .filter(|c| c.starts_with("MarkRead"))
        .count()
}

#[test]
fn read_receipts_only_for_what_was_really_seen() {
    let (mut app, mut terminal, mut commands) = connected();
    let many = |n: usize| -> Vec<Message> {
        (0..n)
            .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
            .collect()
    };
    app.timeline.reached_start = true;
    drain(&mut commands);

    // Arriving alone marks nothing; being drawn at the newest message does, once.
    app.on_matrix(timeline(&app, many(50)));
    assert_eq!(marked_read(&mut commands), 0);
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);
    // The same messages again (a profile loaded, a reaction): nothing new to mark.
    app.on_matrix(timeline(&app, many(50)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);

    // Not while a popup covers the messages...
    app.on_event(key(KeyCode::F(1)));
    app.on_matrix(timeline(&app, many(51)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);
    // ...but as soon as it is closed.
    app.on_event(key(KeyCode::Esc));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // Not while the terminal window is in the background.
    app.on_event(InputEvent::FocusLost);
    app.on_matrix(timeline(&app, many(52)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);
    app.on_event(InputEvent::FocusGained);
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // Not while reading older messages; yes after scrolling back down.
    app.on_event(key(KeyCode::PageUp));
    frame(&mut app, &mut terminal);
    app.on_matrix(timeline(&app, many(53)));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 0);
    app.on_event(key(KeyCode::PageDown));
    app.on_event(key(KeyCode::PageDown));
    frame(&mut app, &mut terminal);
    assert_eq!(marked_read(&mut commands), 1);

    // Not when the room list hides the messages in a narrow window.
    let mut narrow = Terminal::new(TestBackend::new(50, 20)).unwrap();
    app.on_event(alt('1'));
    app.on_matrix(timeline(&app, many(54)));
    frame(&mut app, &mut narrow);
    assert_eq!(marked_read(&mut commands), 0);
}

#[test]
fn history_loading_cannot_spin() {
    let (mut app, mut terminal, mut commands) = connected();
    let paginations = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .iter()
            .filter(|c| c.starts_with("Paginate"))
            .count()
    };
    let generation = app.generation;
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hello")]));
    drain(&mut commands);
    // A view that is not full keeps asking, but gives up when requests bring
    // nothing to show.
    let mut asked = 0;
    for _ in 0..20 {
        frame(&mut app, &mut terminal);
        asked += paginations(&mut commands);
        app.on_matrix(MatrixEvent::Paginated {
            generation,
            reached_start: false,
        });
    }
    assert_eq!(asked, 5);
    // The user scrolling up asks once more.
    app.on_event(key(KeyCode::PageUp));
    frame(&mut app, &mut terminal);
    assert_eq!(paginations(&mut commands), 1);
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });

    // A full view asks only when the user scrolls to the top.
    let many: Vec<Message> = (0..80)
        .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
        .collect();
    app.on_matrix(timeline(&app, many.clone()));
    for _ in 0..5 {
        frame(&mut app, &mut terminal);
    }
    assert_eq!(paginations(&mut commands), 0);
    app.timeline.scroll = usize::MAX / 2;
    app.timeline.older_armed = true;
    frame(&mut app, &mut terminal);
    assert_eq!(paginations(&mut commands), 1);
    // Finishing does not start the next one by itself, even at the top.
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    for _ in 0..5 {
        frame(&mut app, &mut terminal);
    }
    assert_eq!(paginations(&mut commands), 0);

    // A snapshot that contains the start of the room ends all loading.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: many,
        reached_start: true,
        detached: None,
    });
    app.on_event(key(KeyCode::PageUp));
    frame(&mut app, &mut terminal);
    assert_eq!(paginations(&mut commands), 0);
}

#[test]
fn editing_keeps_the_draft_and_the_message_kind() {
    let (mut app, _terminal, mut commands) = connected();
    let mut emote = remote("2", "me", "waves");
    emote.kind = MsgKind::Emote;
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hi"), emote]));
    type_text(&mut app, "my draft");
    app.on_event(key(KeyCode::Up));
    drain(&mut commands);
    app.on_event(key(KeyCode::Char('e')));
    // An action is edited as an action, and editing is not announced as typing.
    assert_eq!(app.composer.text(), "/me waves");
    type_text(&mut app, "!");
    assert!(!drain(&mut commands).iter().any(|c| c.contains("true")));
    app.on_event(key(KeyCode::Backspace));
    // Cancelling brings the draft back.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "my draft");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    // So does sending the edit.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('e')));
    type_text(&mut app, " again");
    drain(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).contains(&"Edit(!a)".to_owned()));
    assert_eq!(app.composer.text(), "my draft");
}

#[test]
fn selection_never_lands_on_system_lines_and_clicks_do_not_yank_the_view() {
    let (mut app, mut terminal, _commands) = connected();
    let system = |id: &str| Message {
        id: id.into(),
        kind: MsgKind::System,
        body: "bob joined".into(),
        ..Message::default()
    };
    let mut messages: Vec<Message> = (0..60)
        .map(|i| remote(&i.to_string(), "ann", &format!("message {i}")))
        .collect();
    messages.push(system("s1"));
    app.on_matrix(timeline(&app, messages));
    redraw(&mut app, &mut terminal);

    // End / jump to newest picks the newest real message, not the system line.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::End));
    assert_eq!(app.timeline.selected, Some(59));

    // Reading older messages, a click on the pane's empty area or a system line
    // focuses it without scrolling back to the bottom.
    app.on_event(key(KeyCode::Esc));
    app.timeline.scroll = 30;
    redraw(&mut app, &mut terminal);
    let before = app.timeline.scroll;
    app.on_event(click(app.screen.width - 3, 0));
    assert_eq!(app.focus, Pane::Timeline);
    redraw(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, before);
}

#[test]
fn a_real_room_is_preferred_over_an_invitation_at_startup() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    // The invitation arrives first, the joined room a moment later.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!i",
        "Invited",
        RoomCategory::Invite,
        0,
    )]));
    assert_eq!(app.rooms[app.active].id, "!i");
    type_text(&mut app, "typed early");
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!a", "Alpha", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!a");
    assert!(drain(&mut commands).contains(&"OpenRoom(!a)".to_owned()));
    // What was typed meanwhile is not lost.
    assert_eq!(app.composer.text(), "typed early");
    // An invitation the user opened themselves stays open.
    app.open_room(0);
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!a", "Alpha", RoomCategory::Room, 0),
        summary("!b", "Beta", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
}

#[test]
fn auto_switch_from_pending_restores_draft_and_clears_when_empty() {
    let (mut app, _terminal) = drawn();
    let (handle, _commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    // Two pending rooms arrive; the first is auto-opened.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
    // If the second room has a draft and becomes joined, auto-switching to it
    // restores that draft instead of leaving it stranded on Room::draft.
    app.rooms[1].draft = "for k".to_owned();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!k");
    assert_eq!(app.composer.text(), "for k");
    assert!(app.rooms[app.active].draft.is_empty());

    // When early text was typed AND the auto-opened room already has its own draft,
    // both are merged into the composer (existing draft first, blank line, typed text)
    // so leaving and returning to the room loses neither.
    app.rooms.clear();
    app.composer.set_text("");
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Knock, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!i");
    type_text(&mut app, "typed early");
    app.rooms[1].draft = "for k".to_owned();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!i", "Invited", RoomCategory::Invite, 0),
        summary("!k", "Knocked", RoomCategory::Room, 0),
        summary("!other", "Other", RoomCategory::Room, 0),
    ]));
    assert_eq!(app.rooms[app.active].id, "!k");
    assert_eq!(app.composer.text(), "for k\n\ntyped early");
    assert!(app.rooms[app.active].draft.is_empty());
    // Leaving `!k` and coming back preserves both texts.
    app.open_room(2);
    assert_eq!(app.rooms[app.active].id, "!other");
    assert_eq!(app.rooms[1].draft, "for k\n\ntyped early");
    app.open_room(1);
    assert_eq!(app.composer.text(), "for k\n\ntyped early");

    // If the sole auto-opened pending invite vanishes, stale composer text is cleared.
    app.rooms.clear();
    app.composer.set_text("");
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!i",
        "Invited",
        RoomCategory::Invite,
        0,
    )]));
    assert_eq!(app.rooms[app.active].id, "!i");
    type_text(&mut app, "stale text");
    app.on_matrix(MatrixEvent::Rooms(vec![]));
    assert!(app.rooms.is_empty());
    assert!(
        app.composer.is_empty(),
        "vanishing auto-opened pending room must clear the composer"
    );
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
fn theme_file_changes_are_picked_up() {
    let dir = std::env::temp_dir().join(format!("matrix-rat-themes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = Config {
        theme: "generated".into(),
        ..Config::default()
    };
    // The generator has not run yet: the app starts on the default theme.
    let mut app = App::new(&config, dir.clone(), None);
    assert_eq!(app.theme.name, DEFAULT_THEME);
    let rev = app.theme_rev;

    std::fs::write(
        dir.join("generated.toml"),
        "[palette]\nprimary = \"#010203\"\n",
    )
    .unwrap();
    app.reload_theme();
    assert_eq!(app.theme.name, "generated");
    assert!(app.theme_rev > rev);
    assert_eq!(
        app.theme.style(crate::theme::Role::BorderFocused).fg,
        Some(app.theme.color(1, 2, 3))
    );

    // New colours under the same name are applied; a broken file keeps the old
    // theme and says so.
    std::fs::write(
        dir.join("generated.toml"),
        "[palette]\nprimary = \"#040506\"\n",
    )
    .unwrap();
    app.reload_theme();
    assert_eq!(
        app.theme.style(crate::theme::Role::BorderFocused).fg,
        Some(app.theme.color(4, 5, 6))
    );
    // The theme vanishing for a moment (a generator rewriting it) is not an error.
    app.toast = None;
    std::fs::remove_file(dir.join("generated.toml")).unwrap();
    app.reload_theme();
    assert!(app.toast.is_none());
    assert_eq!(app.theme.name, "generated");

    // A changed `theme` setting in the config file is followed.
    // Lives next to the themes directory, not inside it.
    let config_file = dir.with_extension("config.toml");
    std::fs::write(&config_file, "theme = \"terminal\"\n").unwrap();
    app.set_config_file(&config_file);
    app.reload_theme();
    assert_eq!(app.theme.name, "terminal");
    // F3 moves on from the theme in use, and finds newly written themes.
    std::fs::write(dir.join("zz-new.toml"), "[palette]\n").unwrap();
    app.perform(Action::CycleTheme);
    assert_eq!(app.theme.name, "zz-new");
    std::fs::write(&config_file, "theme = \"generated\"\n").unwrap();
    app.reload_theme();
    std::fs::write(
        dir.join("generated.toml"),
        "[palette]\nprimary = \"#040506\"\n",
    )
    .unwrap();
    app.reload_theme();
    assert_eq!(app.theme.name, "generated");

    app.toast = None;
    std::fs::write(dir.join("generated.toml"), "[palette\n").unwrap();
    app.reload_theme();
    assert_eq!(
        app.theme.style(crate::theme::Role::BorderFocused).fg,
        Some(app.theme.color(4, 5, 6))
    );
    assert!(app.toast.is_some());
    let _ = std::fs::remove_file(config_file);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn paired_themes_follow_scheme_changes_and_f3_updates_active_slot() {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-theme-pair-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let names = Theme::available(&crate::storage::FsStorage::default().with_themes(&themes_dir));
    let dark_name = names
        .iter()
        .find(|n| *n != "terminal")
        .cloned()
        .expect("built-in non-terminal theme");
    let light_name = names
        .iter()
        .find(|n| *n != "terminal" && *n != &dark_name)
        .cloned()
        .expect("second built-in theme");

    let file = dir.join("config.toml");
    std::fs::write(
        &file,
        format!(
            "theme = \"terminal\"\ntheme_dark = \"{dark_name}\"\ntheme_light = \"{light_name}\"\n"
        ),
    )
    .unwrap();
    let cfg = Config::load(&file).unwrap();

    let mut app = App::new_in_scheme(
        &cfg,
        themes_in(themes_dir),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    app.set_config_file(&file);
    assert_eq!(app.color_scheme, ColorScheme::Dark);
    assert_eq!(app.theme.name, dark_name);
    assert_eq!(app.wanted_theme, dark_name);

    // Live switch to Light picks the paired light theme.
    app.dirty = false;
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.color_scheme, ColorScheme::Light);
    assert_eq!(app.theme.name, light_name);
    assert!(app.dirty);

    // F3 / Setting::Theme updates only the active Light slot, preserving Dark and base.
    app.step_theme(1);
    let updated_light = app.theme.name.clone();
    assert_ne!(updated_light, light_name);
    let saved = Config::load(&file).unwrap();
    assert_eq!(saved.theme, "terminal");
    assert_eq!(saved.theme_dark.as_deref(), Some(dark_name.as_str()));
    assert_eq!(saved.theme_light.as_deref(), Some(updated_light.as_str()));

    // Live switches bounce cleanly between dark_name and updated_light.
    app.on_color_scheme(ColorScheme::Dark);
    assert_eq!(app.theme.name, dark_name);
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.theme.name, updated_light);

    // The theme of the other scheme, or the pair alone, changes: what a browser's page
    // keeps for its next start follows, so the revision moves with the theme in use
    // staying.
    let (rev, kept) = (app.theme_rev(), app.page_colors_in(ColorScheme::Dark));
    app.step_slot_theme(ColorScheme::Dark, 1);
    assert_eq!(app.theme.name, updated_light);
    assert_ne!(app.page_colors_in(ColorScheme::Dark), kept);
    assert!(app.theme_rev() > rev);
    let rev = app.theme_rev();
    app.base_theme = updated_light.clone();
    app.toggle_theme_pairing();
    assert!(!app.has_theme_pair());
    assert_eq!(app.theme.name, updated_light);
    assert!(app.theme_rev() > rev);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unpaired_theme_ignores_live_scheme_changes() {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-theme-unpaired-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let file = dir.join("config.toml");

    std::fs::write(&file, "theme = \"terminal\"\n").unwrap();
    let cfg = Config::load(&file).unwrap();
    let mut term_app = App::new_in_scheme(
        &cfg,
        themes_in(themes_dir.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    term_app.set_config_file(&file);
    assert_eq!(term_app.theme.name, "terminal");
    term_app.on_color_scheme(ColorScheme::Light);
    assert_eq!(term_app.color_scheme, ColorScheme::Light);
    assert_eq!(term_app.theme.name, "terminal");
    assert_eq!(term_app.wanted_theme, "terminal");

    // What a browser's page keeps for its next start: the theme on screen for the
    // scheme it is in, for the other one the theme that would take over.
    let colors = |name: &str| Theme::builtin(name).unwrap().page_colors();
    let mut page_app = App::new_in_scheme(
        &Config::default(),
        themes_in(themes_dir.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    for scheme in [ColorScheme::Dark, ColorScheme::Light, ColorScheme::Dark] {
        page_app.on_color_scheme(scheme);
        let kept = |scheme| page_app.page_colors_in(scheme);
        assert_eq!(kept(ColorScheme::Dark), Some(colors(DEFAULT_THEME)));
        assert_eq!(kept(ColorScheme::Light), Some(colors(DEFAULT_LIGHT_THEME)));
        assert_eq!(kept(scheme), Some(page_app.page_colors()));
    }
    // One theme for both, and one that cannot be read.
    page_app.base_theme = DEFAULT_LIGHT_THEME.to_owned();
    page_app.set_theme(DEFAULT_LIGHT_THEME);
    for scheme in [ColorScheme::Dark, ColorScheme::Light] {
        let kept = page_app.page_colors_in(scheme);
        assert_eq!(kept, Some(colors(DEFAULT_LIGHT_THEME)));
    }
    page_app.theme_light = Some("not there".to_owned());
    assert_eq!(page_app.page_colors_in(ColorScheme::Light), None);

    // A generator theme name that has not been written yet keeps waiting across scheme switches
    // and still writes to `theme` when cycled while unpaired.
    let gen_file = dir.join("gen.toml");
    std::fs::write(&gen_file, "theme = \"generated\"\n").unwrap();
    let gen_cfg = Config::load(&gen_file).unwrap();
    let mut gen_app = App::new_in_scheme(
        &gen_cfg,
        themes_in(themes_dir),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    gen_app.set_config_file(&gen_file);
    assert_eq!(gen_app.wanted_theme, "generated");
    gen_app.on_color_scheme(ColorScheme::Light);
    assert_eq!(gen_app.wanted_theme, "generated");
    gen_app.step_theme(1);
    let reloaded = Config::load(&gen_file).unwrap();
    assert_eq!(reloaded.theme, gen_app.wanted_theme);
    assert!(reloaded.theme_dark.is_none());
    // From a name not in the list, F3 lands on the first theme, rat-dark; chosen while
    // light, it is kept with `theme_light` (else it would turn into rat-light).
    assert_eq!(gen_app.wanted_theme, DEFAULT_THEME);
    assert_eq!(reloaded.theme_light.as_deref(), Some(DEFAULT_THEME));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rat_dark_turns_into_rat_light_in_light_mode_unless_told_otherwise() {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-theme-default-pair-{}-{nanos}",
        std::process::id()
    ));
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let app_for = |config: &str, scheme: ColorScheme| {
        let file = dir.join("config.toml");
        std::fs::write(&file, config).unwrap();
        let cfg = Config::load(&file).unwrap();
        let mut app = App::new_in_scheme(
            &cfg,
            themes_in(themes_dir.clone()),
            test_probes(),
            None,
            scheme,
        );
        app.set_config_file(&file);
        (app, file)
    };

    // Nothing said: rat-dark, and rat-light while light, also when it changes live.
    let (mut app, _) = app_for("", ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");
    app.on_color_scheme(ColorScheme::Dark);
    assert_eq!(app.theme.name, "rat-dark");
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");

    // rat-dark named: the same.
    let (app, _) = app_for("theme = \"rat-dark\"\n", ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");

    // Another theme, or `theme_light`, wins.
    let (app, _) = app_for("theme = \"gruvbox-dark\"\n", ColorScheme::Light);
    assert_eq!(app.theme.name, "gruvbox-dark");
    let (app, _) = app_for("theme_light = \"solarized-light\"\n", ColorScheme::Light);
    assert_eq!(app.theme.name, "solarized-light");

    // rat-dark chosen while light stays, then and after a restart.
    let (mut app, file) = app_for("theme = \"nord\"\n", ColorScheme::Light);
    app.apply_theme("rat-dark".to_owned());
    assert_eq!(app.theme.name, "rat-dark");
    let saved = Config::load(&file).unwrap();
    assert_eq!(saved.theme, "rat-dark");
    assert_eq!(saved.theme_light.as_deref(), Some("rat-dark"));
    let cfg = Config::load(&file).unwrap();
    let again = App::new_in_scheme(
        &cfg,
        themes_in(themes_dir.clone()),
        test_probes(),
        None,
        ColorScheme::Light,
    );
    assert_eq!(again.theme.name, "rat-dark");

    // Chosen while dark, it pairs as before: nothing extra is saved.
    let (mut app, file) = app_for("theme = \"nord\"\n", ColorScheme::Dark);
    app.apply_theme("rat-dark".to_owned());
    assert!(Config::load(&file).unwrap().theme_light.is_none());
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");

    let _ = std::fs::remove_dir_all(dir);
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

/// The setting that removes the metadata of pictures: off until it is turned on, kept
/// in the configuration, and named for what it does in the menu and the palette.
#[test]
fn removing_picture_metadata_is_off_until_it_is_turned_on() {
    let file = std::env::temp_dir().join(format!(
        "matrix-rat-metadata-setting-{}.toml",
        std::process::id()
    ));
    std::fs::write(&file, "# mine\nmouse = false\n").unwrap();
    let started = || {
        let config = Config::load(&file).unwrap();
        let mut app = App::new(&config, std::path::PathBuf::new(), None);
        app.set_config_file(&file);
        app
    };
    let mut app = started();
    let setting = Setting::RemovePictureMetadata;
    assert_eq!(app.setting_value(setting), "off");
    assert_eq!(setting.kind(), SettingKind::Switch);
    app.perform(Action::Setting(setting));
    assert_eq!(app.setting_value(setting), "on");
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Remove picture metadata: on")
    );
    assert!(Config::load(&file).unwrap().remove_picture_metadata);
    assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));
    // The next start.
    let mut next = started();
    assert_eq!(next.setting_value(setting), "on");
    next.perform(Action::Setting(setting));
    assert!(!Config::load(&file).unwrap().remove_picture_metadata);

    // A value that is not understood: on, and said so. Turned off here, it is mended.
    std::fs::write(&file, "remove_picture_metadata = \"yes\"\n").unwrap();
    let mut wrong = started();
    assert_eq!(wrong.setting_value(setting), "on");
    assert_eq!(
        wrong.toast.as_ref().map(|(text, _)| text.as_str()),
        Some(
            "Config: the value of `remove_picture_metadata` is not understood; it counts \
             as on"
        )
    );
    wrong.perform(Action::Setting(setting));
    let config = Config::load(&file).unwrap();
    assert!(!config.remove_picture_metadata && config.ignored.is_empty());
    let _ = std::fs::remove_file(&file);
}

/// The settings of the demo, open at `setting`, where everything can be changed: a
/// theme for dark terminals, a page that records and plays, notifications allowed.
fn at_setting(platform: Platform, setting: Setting) -> App {
    let mut app = App::demo();
    app.screen = Rect::new(0, 0, 110, 75);
    app.set_platform(platform);
    app.set_audio_formats(crate::audio::Formats::ALL);
    app.set_voice_recording_supported(true);
    app.on_notification_permission(crate::notify::NotificationPermission::Granted);
    app.theme_dark = Some(app.theme.name.clone());
    let menu = SettingsMenu::select_on(setting, app.has_theme_pair(), platform);
    assert_eq!(menu.current(), setting, "no row on {platform:?}");
    app.modal = Some(Modal::Settings(menu));
    app
}

/// The row of `setting` as it is drawn.
fn setting_row(app: &mut App, setting: Setting) -> String {
    let (width, height) = (app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    redraw(app, &mut terminal);
    let index = Setting::ALL.iter().position(|s| *s == setting).unwrap();
    let rect = app.hits.rect_of(ui::hit::HitId::Setting(index, 0)).unwrap();
    let buffer = terminal.backend().buffer();
    rect.positions().map(|at| buffer[at].symbol()).collect()
}

/// Every setting there is, as what it says it is ([`Setting::kind`]): how its row is
/// drawn, and what Enter, Space and the arrows do on it.
#[test]
fn every_setting_is_drawn_and_answers_its_keys_as_its_kind_says() {
    let settings = |app: &App| match &app.modal {
        Some(Modal::Settings(menu)) => {
            Some(menu.editing.as_ref().map(|text| text.as_str().to_owned()))
        }
        _ => None,
    };
    let mut seen = 0;
    for platform in [Platform::Terminal, Platform::Browser] {
        for setting in Setting::ALL {
            if !setting.available_on(platform) {
                continue;
            }
            seen += 1;
            let at = format!("{setting:?} on {platform:?}");
            let pressed = |codes: &[KeyCode]| {
                let mut app = at_setting(platform, setting);
                for code in codes {
                    app.on_event(key(*code));
                }
                app
            };
            let row = |codes: &[KeyCode]| setting_row(&mut pressed(codes), setting);
            let value = |codes: &[KeyCode]| pressed(codes).setting_value(setting);
            let (enter, space) = (KeyCode::Enter, KeyCode::Char(' '));
            let (left, right) = (KeyCode::Left, KeyCode::Right);
            let first = value(&[]);
            match setting.kind() {
                SettingKind::Switch => {
                    let on = |codes: &[KeyCode]| match (
                        row(codes).contains("● "),
                        row(codes).contains("○ "),
                    ) {
                        (true, false) => true,
                        (false, true) => false,
                        _ => panic!("{at}: {}", row(codes)),
                    };
                    // Goes through the browser and the server, which the demo has not
                    // (`app::push`).
                    if setting == Setting::PushWhenClosed {
                        assert!(!on(&[]));
                        continue;
                    }
                    for code in [enter, space, left] {
                        assert_ne!(on(&[code]), on(&[]), "{at}: {code:?}");
                        assert_eq!(value(&[code, code]), first, "{at}: {code:?}");
                        for codes in [&[][..], &[code][..]] {
                            // What is on says it in other words here.
                            let says = match setting {
                                Setting::SearchHistory => "3 months",
                                Setting::Notifications if platform.is_browser() => "allowed",
                                _ => "on",
                            };
                            let says = if on(codes) { says } else { "off" };
                            assert_eq!(value(codes), says, "{at}: {codes:?}");
                        }
                    }
                }
                SettingKind::Choice => {
                    let drawn = row(&[]);
                    assert!(drawn.contains('◂') && drawn.contains('▸'), "{at}: {drawn}");
                    assert_ne!(value(&[right]), first, "{at}");
                    assert_eq!(value(&[right, left]), first, "{at}");
                    for code in [enter, space] {
                        // A number has no next one: only the arrows step it.
                        let next = match setting {
                            Setting::SidebarWidth | Setting::TextSize => first.clone(),
                            _ => value(&[right]),
                        };
                        assert_eq!(value(&[code]), next, "{at}: {code:?}");
                    }
                }
                SettingKind::Text(typed) => {
                    for code in [enter, space] {
                        let app = pressed(&[code]);
                        assert_eq!(settings(&app), Some(Some(app.setting_text(typed))), "{at}");
                    }
                    for code in [left, right] {
                        assert_eq!(settings(&pressed(&[code])), Some(None), "{at}");
                    }
                    // What is typed is that setting's and no other's.
                    let app = pressed(&[enter, KeyCode::Char('x'), enter]);
                    assert_eq!(settings(&app), Some(None), "{at}");
                    for other in Setting::ALL {
                        if let SettingKind::Text(other) = other.kind() {
                            let mut wanted = pressed(&[]).setting_text(other);
                            if other == typed {
                                wanted.push('x');
                            }
                            assert_eq!(app.setting_text(other), wanted, "{at}: {other:?}");
                        }
                    }
                }
                kind @ (SettingKind::Page | SettingKind::State) => {
                    assert_eq!(first == "Enter to view", kind == SettingKind::Page, "{at}");
                    for code in [left, right] {
                        let app = pressed(&[code]);
                        assert_eq!(settings(&app), Some(None), "{at}: {code:?}");
                        assert!(app.toast.is_none(), "{at}: {code:?}");
                    }
                    for code in [enter, space] {
                        let app = pressed(&[code]);
                        match setting {
                            // There is no more to it than its row.
                            Setting::Connection => {
                                assert_eq!(settings(&app), Some(None));
                                assert!(app.toast.is_none());
                            }
                            // Or it is said why not: the demo has no account.
                            _ => assert!(
                                settings(&app).is_none() || app.toast.is_some(),
                                "{at}: {code:?}"
                            ),
                        }
                    }
                }
            }
        }
    }
    // Each at least once, most on both.
    assert!(seen > Setting::ALL.len());
}

/// The same settings chosen in the palette: a value changes at once, the rest opens.
#[test]
fn every_setting_chosen_in_the_palette_does_what_its_kind_says() {
    for platform in [Platform::Terminal, Platform::Browser] {
        for setting in Setting::ALL {
            if !setting.available_on(platform) {
                continue;
            }
            let at = format!("{setting:?} on {platform:?}");
            let mut app = at_setting(platform, setting);
            app.modal = None;
            let first = app.setting_value(setting);
            app.perform(Action::Setting(setting));
            let open = match &app.modal {
                Some(Modal::Settings(menu)) => Some((menu.current(), menu.editing.is_some())),
                _ => None,
            };
            match setting.kind() {
                // What came of it is said later (`app::push`).
                SettingKind::Switch if setting == Setting::PushWhenClosed => {}
                SettingKind::Switch | SettingKind::Choice => {
                    assert_eq!(open, None, "{at}");
                    assert_ne!(app.setting_value(setting), first, "{at}");
                }
                SettingKind::Text(_) => assert_eq!(open, Some((setting, true)), "{at}"),
                // Read in its row.
                SettingKind::State if setting == Setting::Connection => {
                    assert_eq!(open, Some((setting, false)));
                }
                SettingKind::Page | SettingKind::State => {
                    assert_eq!(open, None, "{at}");
                    assert!(app.modal.is_some() || app.toast.is_some(), "{at}");
                }
            }
        }
    }
}

/// What the file says is there from the start: with one that changes every setting,
/// each says something else than without a file.
#[test]
fn every_setting_of_the_file_is_the_apps_from_the_start() {
    let started = |config: &Config, platform: Platform| {
        assert!(config.ignored.is_empty());
        let mut app = App::new_in_scheme(
            config,
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::NothingHere),
            None,
            ColorScheme::Dark,
        );
        app.set_platform(platform);
        app.set_audio_formats(crate::audio::Formats::ALL);
        app.set_voice_recording_supported(true);
        app.on_notification_permission(crate::notify::NotificationPermission::Granted);
        app
    };
    let changed = crate::config::EVERY_SETTING_CHANGED.replace("\"desktop\"", "\"off\"");
    let changed = Config::parse(&changed).unwrap();
    for platform in [Platform::Terminal, Platform::Browser] {
        let before = started(&Config::default(), platform);
        let after = started(&changed, platform);
        for setting in Setting::ALL {
            let of_the_file = match setting.kind() {
                SettingKind::Switch | SettingKind::Choice | SettingKind::Text(_) => true,
                SettingKind::Page | SettingKind::State => false,
            };
            if !of_the_file || !setting.available_on(platform) {
                continue;
            }
            // Its row says what the server offers.
            if setting == Setting::PushWhenClosed {
                assert_eq!((before.push.wanted, after.push.wanted), (false, true));
                continue;
            }
            assert_ne!(
                before.setting_value(setting),
                after.setting_value(setting),
                "{setting:?} on {platform:?}"
            );
        }
    }
}

#[test]
fn settings_menu_by_keyboard_and_mouse() {
    let dir = std::env::temp_dir().join(format!("matrix-rat-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    std::fs::write(&file, "# mine\nsidebar_width = 30\n").unwrap();
    let (mut app, mut terminal) = drawn();
    app.set_config_file(&file);

    app.on_event(key(KeyCode::F(2)));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    redraw(&mut app, &mut terminal);
    find(&terminal, "Appearance");
    // Theme is selected first: → picks the next one and saves it.
    let before = app.theme.name.clone();
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.theme.name, before);
    assert_eq!(Config::load(&file).unwrap().theme, app.theme.name);
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.theme.name, before);

    // Slot rows start hidden behind "Follow dark/light", so Down skips straight to width.
    find(&terminal, "Follow dark/light");
    assert!(!format!("{}", terminal.backend()).contains("Dark theme"));
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.setting_value(Setting::ThemePairing), "off");
    app.on_event(key(KeyCode::Down));
    assert_eq!(
        app.sidebar.width,
        app.setting_value(Setting::SidebarWidth)
            .parse::<u16>()
            .unwrap()
    );
    app.on_event(key(KeyCode::Up));

    // Enabling pairing reveals Dark theme and Light theme slots.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.setting_value(Setting::ThemePairing), "on");
    redraw(&mut app, &mut terminal);
    find(&terminal, "Dark theme");
    find(&terminal, "Light theme");

    // Dark theme and Light theme slots cycle through (unset) + themes and clean
    // up config keys when returned to (unset) or when Follow dark/light is turned off.
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.setting_value(Setting::ThemeDark), "(unset)");
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.setting_value(Setting::ThemeDark), "(unset)");
    assert!(Config::load(&file).unwrap().theme_dark.is_some());
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.setting_value(Setting::ThemeDark), "(unset)");
    assert!(Config::load(&file).unwrap().theme_dark.is_none());
    app.on_event(key(KeyCode::Right));
    assert!(Config::load(&file).unwrap().theme_dark.is_some());

    app.on_event(key(KeyCode::Down));
    assert_eq!(app.setting_value(Setting::ThemeLight), "(unset)");
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.setting_value(Setting::ThemeLight), "(unset)");
    assert!(Config::load(&file).unwrap().theme_light.is_some());
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.setting_value(Setting::ThemeLight), "(unset)");
    assert!(Config::load(&file).unwrap().theme_light.is_none());

    // Turning Follow dark/light off removes configured slot keys, restores base Theme,
    // and hides the two slot rows again.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char(' ')));
    assert_eq!(app.setting_value(Setting::ThemePairing), "off");
    assert_eq!(app.theme.name, before);
    assert!(Config::load(&file).unwrap().theme_dark.is_none());
    redraw(&mut app, &mut terminal);
    assert!(!format!("{}", terminal.backend()).contains("Dark theme"));

    // Width, then the switches.
    app.on_event(key(KeyCode::Down));
    let width = app.sidebar.width;
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.sidebar.width, width + 2);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.sidebar.width, width + 2);
    // Room previews: a second line per room in the list.
    app.on_event(key(KeyCode::Down));
    let rows = app.sidebar_rows().len();
    app.on_event(key(KeyCode::Enter));
    assert!(app.room_previews);
    assert!(app.sidebar_rows().len() > rows);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.sidebar_rows().len(), rows);
    // The rooms bar: off, and on again.
    app.on_event(key(KeyCode::Down));
    assert!(app.rooms_bar);
    app.on_event(key(KeyCode::Enter));
    assert!(!app.rooms_bar);
    assert!(!Config::load(&file).unwrap().rooms_bar);
    app.on_event(key(KeyCode::Enter));
    assert!(app.rooms_bar);
    // Link previews: off, unencrypted rooms, all rooms, round; arrows go both ways.
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Unencrypted);
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::All);
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::All);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
    // Date style: 16 Dec, 16.12.25, 2025-12-16, 12/16/25, off, round; arrows go
    // both ways; the file has it.
    {
        use crate::dates::DateStyle;
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.date_style, DateStyle::DayMonth);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.date_style, DateStyle::Dotted);
        assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::Dotted);
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.date_style, DateStyle::Off);
        assert_eq!(app.setting_value(Setting::DateStyle), "off");
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.date_style, DateStyle::DayMonth);
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.date_style, DateStyle::Off);
        assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::Off);
        app.on_event(key(KeyCode::Right));
        assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::DayMonth);
    }
    // Skin tone sits right under Date style in Appearance and saves live.
    {
        use crate::emoji::SkinTone;
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.skin_tone, SkinTone::Default);
        assert_eq!(app.setting_value(Setting::SkinTone), "👋 Default");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.skin_tone, SkinTone::Light);
        assert_eq!(app.setting_value(Setting::SkinTone), "👋🏻 Light");
        assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Light);
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.skin_tone, SkinTone::Default);
        assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Default);
    }
    // Big emoji: on, off, on again.
    app.on_event(key(KeyCode::Down));
    assert!(app.big_emoji);
    app.on_event(key(KeyCode::Enter));
    assert!(!app.big_emoji);
    assert_eq!(app.setting_value(Setting::BigEmoji), "off");
    assert!(!Config::load(&file).unwrap().big_emoji);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(app.big_emoji);
    assert!(Config::load(&file).unwrap().big_emoji);
    // Animated pictures: auto, on click, off, round.
    {
        use crate::config::AnimatedImages;
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.setting_value(Setting::AnimatedImages), "auto");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.animated_images, AnimatedImages::Click);
        assert_eq!(app.setting_value(Setting::AnimatedImages), "on click");
        assert_eq!(
            Config::load(&file).unwrap().animated_images,
            AnimatedImages::Click
        );
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.animated_images, AnimatedImages::Off);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.animated_images, AnimatedImages::Auto);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            Config::load(&file).unwrap().animated_images,
            AnimatedImages::Auto
        );
    }
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(!app.mouse);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(app.mouse);

    // By mouse: a click on a row flips its switch.
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Read receipts");
    app.on_event(click(col, row));
    assert!(!app.read_receipts);
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "▸");
    let theme = app.theme.name.clone();
    app.on_event(click(col, row));
    assert_ne!(app.theme.name, theme);

    let saved = Config::load(&file).unwrap();
    assert_eq!(saved.sidebar_width, width + 2);
    assert!(saved.mouse && !saved.read_receipts);
    assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));

    // Logging out asks twice; the demo has no account, so it only says so. The
    // last rows are below the edge of a window this low: the menu scrolls to them.
    while !matches!(&app.modal, Some(Modal::Settings(menu)) if menu.current() == Setting::Logout) {
        app.on_event(key(KeyCode::Up));
    }
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Log out");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    assert!(app.toast.is_some());

    // "Key bindings" opens the key-bindings editor; the backdrop closes popups.
    // (Up from "Log out": ignored users, key backup, sessions, encryption, profile,
    // what the app found, keys.)
    for _ in 0..7 {
        app.on_event(key(KeyCode::Up));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Keybinds(_))) && !app.help_open);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_event(key(KeyCode::F(2)));
    redraw(&mut app, &mut terminal);
    app.on_event(click(0, 0));
    assert!(app.modal.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ctrl_arrows_walk_through_the_rooms_from_anywhere() {
    let (mut app, mut terminal) = drawn();
    let order = app.visible_rooms();
    assert_eq!(app.active, order[0]);
    assert_eq!(app.focus, Pane::Composer);
    type_text(&mut app, "draft");
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(app.active, order[1]);
    assert_eq!(app.focus, Pane::Composer);
    assert!(app.composer.is_empty());
    // Back again: the draft waited in its room; the top wraps to the bottom.
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(app.composer.text(), "draft");
    app.on_event(key_mod(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!(app.active, *order.last().unwrap());
    assert_eq!(app.cursor_room(), Some(app.active));
    // From the room list the focus stays in the list.
    app.on_event(key_mod(KeyCode::Char('1'), KeyModifiers::ALT));
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!((app.active, app.focus), (order[0], Pane::Sidebar));
    redraw(&mut app, &mut terminal);
}

#[test]
fn do_not_disturb_holds_every_notification_back_and_says_that_it_is_on() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, mut terminal, _commands) = connected();
    let mut screen = |app: &mut App| {
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    };
    app.notify_mode = NotifyMode::Terminal;
    let notice = |highlight| {
        MatrixEvent::Notice(Notice {
            room_id: "!b".into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight,
            thread: None,
        })
    };
    // One is waiting when the switch is turned on: it is not shown later either.
    app.on_matrix(notice(false));
    assert_eq!(app.pending_notices.len(), 1);
    app.perform(Action::Setting(Setting::DoNotDisturb));
    assert!(app.do_not_disturb);
    assert!(app.pending_notices.is_empty());
    app.shown_notices.clear();
    app.on_matrix(notice(false));
    app.on_matrix(notice(true));
    assert!(app.pending_notices.is_empty());
    app.toast = None;
    assert!(screen(&mut app).contains("do not disturb"));

    // Off again: notifications come back, the mark goes.
    app.perform(Action::Setting(Setting::DoNotDisturb));
    app.shown_notices.clear();
    app.on_matrix(notice(false));
    assert_eq!(app.pending_notices.len(), 1);
    app.toast = None;
    assert!(!screen(&mut app).contains("do not disturb"));
}

/// A notification that comes some time after its message (its room's members were not
/// known) is shown as any other. If the room's count was told meanwhile the user knows
/// already: not a second time for the same message.
#[test]
fn a_late_notification_is_not_shown_again_for_what_the_count_has_told() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
    let late = |body: &str| {
        MatrixEvent::LateNotice(Notice {
            room_id: "!b".into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: body.into(),
            highlight: false,
            thread: None,
        })
    };
    let counted = |count: u64| {
        let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
        beta.server_notifications = count;
        MatrixEvent::Rooms(vec![summary("!a", "Alpha", RoomCategory::Room, 0), beta])
    };
    let shown = |app: &mut App| -> Vec<String> {
        // (The pause of the room is over.)
        app.shown_notices.clear();
        let (notices, ..) = app.take_notices();
        notices.into_iter().map(|notice| notice.body).collect()
    };
    // The members came at once: the count that waits goes, the message is shown.
    app.on_matrix(counted(1));
    app.on_matrix(late("one"));
    app.release_count_notices(Duration::ZERO);
    assert_eq!(shown(&mut app), ["one"]);
    app.detailed_notices.clear();
    // They took their time, and the count was told.
    app.on_matrix(counted(2));
    app.release_count_notices(Duration::ZERO);
    assert_eq!(shown(&mut app), ["2 new messages"]);
    app.on_matrix(late("two"));
    assert_eq!(shown(&mut app), [""; 0]);
    // One more message came, and its count waits still.
    app.on_matrix(counted(3));
    app.on_matrix(late("three"));
    app.release_count_notices(Duration::ZERO);
    assert_eq!(shown(&mut app), ["three"]);
    // Do not disturb holds a late one back as well.
    app.counted_notices.clear();
    app.do_not_disturb = true;
    app.on_matrix(late("four"));
    assert_eq!(shown(&mut app), [""; 0]);
}

#[test]
fn notifications_only_for_what_is_not_being_watched() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    let notice = |room: &str| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight: false,
            thread: None,
        })
    };
    // The open room, window focused: the message is on screen already.
    app.on_matrix(notice("!a"));
    assert!(app.pending_notices.is_empty());
    // Another room, or the same room with the window in the background.
    app.on_matrix(notice("!b"));
    app.on_event(InputEvent::FocusLost);
    app.on_matrix(notice("!a"));
    let (notices, mode, preview) = app.take_notices();
    assert_eq!(
        (notices.len(), mode, preview),
        (2, NotifyMode::Terminal, true)
    );
    assert!(app.pending_notices.is_empty());
    // A risen unread count is news too, shown after a short wait, once the
    // session has settled (right after login it is only the backlog arriving)...
    app.detailed_notices.clear();
    app.shown_notices.clear();
    app.session_started = Some(Instant::now());
    let mut early = summary("!b", "Beta", RoomCategory::Room, 1);
    early.server_notifications = 1;
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        early,
        summary("!i", "Invited", RoomCategory::Invite, 3),
    ]));
    app.release_count_notices(Duration::ZERO);
    assert!(app.pending_notices.is_empty());
    app.session_started = Instant::now().checked_sub(SESSION_SETTLE);
    let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
    let rooms = |beta: &RoomSummary| {
        MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            beta.clone(),
            summary("!i", "Invited", RoomCategory::Invite, 3),
        ])
    };
    beta.notifications = 2;
    beta.server_notifications = 2;
    app.on_matrix(rooms(&beta));
    assert!(app.pending_notices.is_empty());
    app.release_count_notices(Duration::ZERO);
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        (notices[0].room.as_str(), notices[0].body.as_str()),
        ("Beta", "2 new messages")
    );
    // ...the same count again is not, and a detailed notice replaces the plain one.
    app.on_matrix(rooms(&beta));
    beta.server_notifications = 3;
    app.on_matrix(rooms(&beta));
    // (The per-room pause is over by then.)
    app.shown_notices.clear();
    app.on_matrix(notice("!b"));
    app.release_count_notices(Duration::ZERO);
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, "hello");
    // A busy room gets one notification per pause, a flood from many rooms is cut
    // short, and neither limit is reset by the event loop taking them.
    app.shown_notices.clear();
    for _ in 0..20 {
        app.on_matrix(notice("!b"));
        app.take_notices();
    }
    assert_eq!(app.shown_notices.len(), 1);
    let mut shown = 1;
    for n in 0..20 {
        app.on_matrix(notice(&format!("!room{n}")));
        shown += app.take_notices().0.len();
    }
    assert_eq!(shown, NOTICE_MOST);
    // Not while scrolled back or behind the help: then it is not on screen.
    app.shown_notices.clear();
    app.on_event(InputEvent::FocusGained);
    app.help_open = true;
    app.on_matrix(notice("!a"));
    assert_eq!(app.take_notices().0.len(), 1);
    app.help_open = false;
    // Logging out forgets what was waiting.
    app.shown_notices.clear();
    app.on_matrix(notice("!b"));
    app.reset_session();
    assert!(app.pending_notices.is_empty());
    app.on_matrix(rooms(&beta));
    assert!(app.rooms.is_empty());
    app.notify_mode = NotifyMode::Off;
    app.on_matrix(notice("!b"));
    assert!(app.pending_notices.is_empty());
}

#[test]
fn opening_a_room_ends_its_notice_cooldown_without_lifting_burst_limit() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;

    let make_notice = |room: &str, body: &str| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: room.into(),
            sender: "bob".into(),
            body: body.into(),
            highlight: false,
            thread: None,
        })
    };

    // 1. Explicit `open_room` clears that room's `NOTICE_PER_ROOM` cooldown while
    // keeping other rooms' cooldowns intact.
    let (mut app, _terminal, _commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    app.on_matrix(make_notice("!b", "first"));
    app.on_matrix(make_notice("!c", "other first"));
    assert_eq!(app.take_notices().0.len(), 2);
    // Immediate repeat for `!b` is suppressed by `NOTICE_PER_ROOM`.
    app.on_matrix(make_notice("!b", "blocked"));
    assert!(app.take_notices().0.is_empty());
    // Opening `!b` and moving back to `!a` ends `!b`'s per-room cooldown, not `!c`'s.
    app.open_room(1);
    app.open_room(0);
    app.on_matrix(make_notice("!b", "after open"));
    app.on_matrix(make_notice("!c", "still cooled"));
    let shown = app.take_notices().0;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].room_id, "!b");
    assert_eq!(shown[0].body, "after open");
    // Without opening `!b` again, the next immediate message is back on cooldown.
    app.on_matrix(make_notice("!b", "blocked again"));
    assert!(app.take_notices().0.is_empty());

    // 2. Initial auto-open in `apply_rooms` (e.g. a notice arriving before the first
    // room list on a fresh/takeover session) ends that room's cooldown; a later
    // `Rooms` update keeping the same room open does NOT clear cooldown.
    let (mut fresh, _fresh_terminal) = drawn();
    let (handle, _fresh_commands) = MatrixHandle::for_test();
    fresh.rooms.clear();
    fresh.matrix = Some(handle);
    fresh.sync = Some(SyncStatus::Synced);
    fresh.notify_mode = NotifyMode::Terminal;
    fresh.window_focused = false;
    fresh.on_matrix(make_notice("!a", "before room list"));
    assert_eq!(fresh.take_notices().0.len(), 1);
    let room_list = || {
        MatrixEvent::Rooms(vec![
            summary("!a", "Alpha", RoomCategory::Room, 0),
            summary("!b", "Beta", RoomCategory::Room, 0),
        ])
    };
    fresh.on_matrix(room_list());
    assert_eq!(fresh.open_room_id(), Some("!a"));
    fresh.on_matrix(make_notice("!a", "new after auto-open"));
    let shown = fresh.take_notices().0;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].body, "new after auto-open");
    // Subsequent room-list updates with `!a` still open must keep `!a` on cooldown.
    fresh.on_matrix(room_list());
    fresh.on_matrix(make_notice("!a", "rate limited"));
    assert!(fresh.take_notices().0.is_empty());

    // 3. Regaining focus while viewing `open_room_at_main_bottom` clears cooldown;
    // regaining focus while covered (help open) does not.
    fresh.help_open = true;
    fresh.on_event(InputEvent::FocusGained);
    fresh.on_event(InputEvent::FocusLost);
    fresh.help_open = false;
    fresh.on_matrix(make_notice("!a", "still blocked after covered focus"));
    assert!(fresh.take_notices().0.is_empty());
    fresh.on_event(InputEvent::FocusGained);
    fresh.on_event(InputEvent::FocusLost);
    fresh.on_matrix(make_notice("!a", "after seeing room"));
    assert_eq!(fresh.take_notices().0.len(), 1);

    // 3b. L5: clicking a notification for the already-open room while window_focused
    // is true dismisses the covering overlay AND clears `!a`'s cooldown.
    fresh.on_event(InputEvent::FocusGained);
    fresh.help_open = true;
    fresh.on_matrix(make_notice("!a", "covered notice"));
    assert_eq!(fresh.take_notices().0.len(), 1);
    fresh.on_matrix(MatrixEvent::NoticeClicked {
        room_id: "!a".to_owned(),
        event: None,
    });
    assert!(!fresh.help_open);
    // Re-cover immediately: because clicking the notice cleared `!a`'s cooldown, the
    // next notice for `!a` is NOT suppressed.
    fresh.help_open = true;
    fresh.on_matrix(make_notice("!a", "after notice click"));
    assert_eq!(fresh.take_notices().0.len(), 1);
    fresh.help_open = false;

    // 4. Opening a room NEVER weakens the global `NOTICE_MOST`/`NOTICE_WINDOW` cap.
    app.shown_notices.clear();
    for n in 0..NOTICE_MOST {
        app.on_matrix(make_notice("!b", &format!("burst {n}")));
        assert_eq!(app.take_notices().0.len(), 1, "notice {n} within burst cap");
        app.open_room(1);
        app.open_room(0);
    }
    assert_eq!(app.shown_notices.len(), NOTICE_MOST);
    // Even after opening `!b` (and even in a brand-new room `!d`), the global burst
    // cap still holds.
    app.on_matrix(make_notice("!b", "over cap same room"));
    app.on_matrix(make_notice("!d", "over cap other room"));
    assert!(app.take_notices().0.is_empty());
}

#[test]
fn spaces_narrow_the_room_list() {
    use crate::matrix::SpaceSummary;
    let (mut app, mut terminal, _commands) = connected();
    let space = |id: &str, name: &str, level: u8, rooms: &[&str]| SpaceSummary {
        id: id.into(),
        name: name.into(),
        level,
        rooms: rooms.iter().map(|r| (*r).to_owned()).collect(),
        ..Default::default()
    };
    // No spaces: no header line, and the key says so.
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert!(app.space.is_none() && app.toast.is_some());
    app.on_matrix(MatrixEvent::Spaces(vec![
        space("!work", "Work", 0, &["!team"]),
        space("!team", "Team", 1, &["!a"]),
        space("!fun", "Fun", 0, &["!b"]),
    ]));
    let names = |app: &App| -> Vec<String> {
        app.visible_rooms()
            .into_iter()
            .map(|i| app.rooms[i].name.clone())
            .collect()
    };
    assert_eq!(names(&app), ["Invited", "Alpha", "Beta"]);
    // A top-level space shows the rooms of the spaces inside it too; invitations
    // stay visible everywhere.
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert_eq!(app.space_name().as_deref(), Some("Work"));
    assert_eq!(names(&app), ["Invited", "Alpha"]);
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "▸");
    // The arrow in the list steps on: Team, then Fun, then all rooms again.
    app.on_event(click(col, row));
    assert_eq!(app.space_name().as_deref(), Some("Work › Team"));
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert_eq!(app.space_name().as_deref(), Some("Fun"));
    assert_eq!(names(&app), ["Invited", "Beta"]);
    app.on_event(key_mod(KeyCode::Char('s'), KeyModifiers::ALT));
    assert!(app.space.is_none());
    // A space that disappears while selected gives the whole list back.
    app.select_space(Some(2));
    app.on_matrix(MatrixEvent::Spaces(vec![space(
        "!work",
        "Work",
        0,
        &["!a"],
    )]));
    assert!(app.space.is_none());
    assert_eq!(names(&app).len(), 3);

    // A space inside two others is listed twice; stepping still visits every
    // entry and comes back to all rooms, forwards and backwards.
    app.on_matrix(MatrixEvent::Spaces(vec![
        space("!one", "One", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!two", "Two", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!three", "Three", 0, &["!b"]),
    ]));
    let mut seen = Vec::new();
    for _ in 0..6 {
        app.perform(Action::SpaceNext);
        seen.push(app.space_name().unwrap_or_else(|| "All".into()));
    }
    assert_eq!(
        seen,
        ["One", "One › Shared", "Two", "Two › Shared", "Three", "All"]
    );
    app.perform(Action::SpacePrev);
    assert_eq!(app.space_name().as_deref(), Some("Three"));
    app.perform(Action::SpacePrev);
    assert_eq!(app.space_name().as_deref(), Some("Two › Shared"));
    // An update keeps that very entry selected, and an empty space says so.
    app.on_matrix(MatrixEvent::Spaces(vec![
        space("!one", "One", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!two", "Two", 0, &[]),
        space("!shared", "Shared", 1, &["!a"]),
        space("!empty", "Empty", 0, &[]),
    ]));
    assert_eq!(app.space_name().as_deref(), Some("Two › Shared"));
    app.select_space(Some(4));
    app.rooms.retain(|room| !room.is_pending());
    redraw(&mut app, &mut terminal);
    find(&terminal, "no rooms here");

    // While all rooms are shown, an update leaves the cursor where it is.
    app.select_space(None);
    app.sidebar.cursor = 1;
    app.on_matrix(MatrixEvent::Spaces(vec![space("!one", "One", 0, &[])]));
    assert_eq!(app.sidebar.cursor, 1);
}

#[test]
fn logging_out_needs_a_second_enter() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::F(2)));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    let asked = |commands: &mut _| {
        let sent = drain(commands);
        matches!(sent.as_slice(), [catches, queued]
            if catches.contains("CatchesAfterLogout") && queued == "AskQueued")
    };
    assert!(asked(&mut commands));
    // Moving away withdraws the question.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(asked(&mut commands));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Logout"]);
    assert!(app.modal.is_none());
    // The old session's rooms are gone at once, so nothing more is sent for them.
    assert!(app.rooms.is_empty());
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(drain(&mut commands).is_empty());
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
fn desktop_notification_icons_tile_fetch_upgrade_invite_and_logout_wipe() {
    use crate::images::Decoded;
    use crate::notify::{NotifyIcon, NotifyMode};
    use crate::shell::terminal::icon_cache::IconCache;

    let (mut app, _terminal, mut commands) = connected();
    let _ = drain(&mut commands);
    let temp_dir = std::env::temp_dir().join(format!(
        "matrix-rat-app-notify-icons-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    // The shell's: it writes the files of the icons the app resolved.
    let cache = IconCache::new(temp_dir.clone());
    app.notify_mode = NotifyMode::Desktop;

    let mut beta = summary("!b", "#beta", RoomCategory::Room, 0);
    beta.avatar = Some("mxc://example.org/beta".into());
    let mut invite = summary("!i", "InviteRoom", RoomCategory::Invite, 0);
    invite.avatar = Some("mxc://example.org/invite".into());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        beta,
        invite,
    ]));
    let _ = drain(&mut commands);

    let make_notice = |room_id: &str, room: &str| {
        MatrixEvent::Notice(crate::matrix::Notice {
            room_id: room_id.into(),
            room: room.into(),
            sender: "ann".into(),
            body: "hello".into(),
            highlight: false,
            thread: None,
        })
    };

    // 1. Joined room without cached avatar: immediate Tile + background FetchAvatar.
    app.on_matrix(make_notice("!b", "#beta"));
    let ready = app.take_notices_with_icons();
    assert_eq!(
        (ready.items.len(), ready.mode, ready.preview),
        (1, NotifyMode::Desktop, true)
    );
    assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'B', .. }));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::FetchAvatar { url }) if url == "mxc://example.org/beta"
    ));
    assert!(drain(&mut commands).is_empty());
    let tile_path = cache.ensure_file(&ready.items[0].1, cache.epoch()).unwrap();
    assert!(tile_path.exists());

    // 2. Deliver avatar -> next notice uses the real Picture and writes PNG to cache.
    app.on_matrix(MatrixEvent::Avatar {
        url: "mxc://example.org/beta".into(),
        result: Ok(Decoded {
            pixels: std::sync::Arc::new(image::DynamicImage::new_rgba8(96, 96)),
            original: (96, 96),
            moves: false,
        }),
    });
    app.shown_notices.clear();
    app.on_matrix(make_notice("!b", "#beta"));
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(
        &ready.items[0].1,
        NotifyIcon::Picture { key, .. } if key == "mxc://example.org/beta"
    ));
    let pic_path = cache.ensure_file(&ready.items[0].1, cache.epoch()).unwrap();
    assert!(pic_path.exists());

    // 3. Invitation room: never fetches avatar, uses letter tile only.
    app.shown_notices.clear();
    app.on_matrix(make_notice("!i", "InviteRoom"));
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'I', .. }));
    assert!(drain(&mut commands).is_empty());

    // 4. Logout: the shell is asked to clear the icon files (which also invalidates
    // the old epoch, see the shell's test).
    let _ = app.take_os_requests();
    app.reset_session();
    assert_eq!(app.take_os_requests(), [OsRequest::ClearNoticeIcons]);
    cache.clear();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn hidden_preview_and_terminal_mode_skip_icon_fetch() {
    use crate::notify::{NotifyIcon, NotifyMode};

    let (mut app, _terminal, mut commands) = connected();
    let _ = drain(&mut commands);

    let mut beta = summary("!b", "Beta", RoomCategory::Room, 0);
    beta.avatar = Some("mxc://example.org/never-fetch".into());
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 0),
        beta,
    ]));
    let _ = drain(&mut commands);

    let make_notice = || {
        MatrixEvent::Notice(crate::matrix::Notice {
            room_id: "!b".into(),
            room: "Beta".into(),
            sender: "ann".into(),
            body: "secret".into(),
            highlight: false,
            thread: None,
        })
    };

    // Preview off in Desktop mode: Generic icon, no FetchAvatar.
    app.notify_mode = NotifyMode::Desktop;
    app.notification_preview = false;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
    assert!(drain(&mut commands).is_empty());

    // Terminal mode even with preview on: Generic icon, no FetchAvatar.
    app.shown_notices.clear();
    app.notification_preview = true;
    app.notify_mode = NotifyMode::Terminal;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
    assert!(drain(&mut commands).is_empty());

    // `auto` is what the probes said it is here: the terminal's, as above...
    app.shown_notices.clear();
    app.notify_mode = NotifyMode::Auto;
    app.notify_auto = NotifyMode::Terminal;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert!(matches!(ready.items[0].1, NotifyIcon::Generic));
    assert!(drain(&mut commands).is_empty());
    // ...or the desktop's, whose notices show the room's picture: only now is it
    // asked for.
    app.shown_notices.clear();
    app.notify_auto = NotifyMode::Desktop;
    app.on_matrix(make_notice());
    let ready = app.take_notices_with_icons();
    assert!(matches!(ready.items[0].1, NotifyIcon::Tile { ch: 'B', .. }));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::FetchAvatar { url }) if url == "mxc://example.org/never-fetch"
    ));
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

#[test]
fn sidebar_filter_edits_mid_text_handles_graphemes_and_clicks_to_place() {
    let (mut app, mut terminal, _commands) = connected();
    let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
    let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

    app.set_focus(Pane::Sidebar);
    type_text(&mut app, "cafe");
    app.on_event(key(KeyCode::Char('\u{0301}'))); // combining acute -> "cafe\u{0301}"
    type_text(&mut app, " 👍🏽 alp");
    app.on_event(ctrl_key(KeyCode::Left));
    app.on_event(ctrl('a'));
    app.on_event(key(KeyCode::Delete)); // drops 'c'
    app.on_event(key(KeyCode::Char('C')));
    app.on_event(ctrl('e'));
    app.on_event(ctrl('w')); // drops "alp"
    assert_eq!(app.sidebar.filter, "Cafe\u{0301} 👍🏽 ");
    // One Backspace after space removes ' ', next single Backspace removes whole 👍🏽.
    app.on_event(key(KeyCode::Backspace));
    app.on_event(key(KeyCode::Backspace));
    assert_eq!(app.sidebar.filter, "Cafe\u{0301} ");

    // Redraw and click at column 2 of the filter text (between 'a' and 'f').
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, " / Cafe\u{0301}");
    app.on_event(click(col + 3 + 2, row));
    app.on_event(key(KeyCode::Char('X')));
    assert_eq!(app.sidebar.filter, "CaXfe\u{0301} ");
}

/// Connected to a fake worker: `!a` Alpha (open, with two messages), `!b` Beta
/// and an invitation.
fn with_worker() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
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

fn commands_sent(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        seen.push(command.describe());
    }
    seen
}

fn clicked(room_id: &str) -> MatrixEvent {
    MatrixEvent::NoticeClicked {
        room_id: room_id.into(),
        event: None,
    }
}

/// The window is raised by the event loop, asked by the app: in tests, which
/// may run inside a desktop that would obey, nothing is asked at all.
#[test]
fn a_clicked_notification_asks_for_the_window_to_come_to_the_front() {
    let (mut app, _commands) = with_worker();
    app.on_matrix(clicked("!b"));
    assert_eq!(app.take_os_requests(), []);
    app.notification_click_command = Some("raise-me".to_owned());
    app.on_matrix(clicked("!a"));
    let asked = app.take_os_requests();
    assert_eq!(asked, [OsRequest::RaiseWindow("raise-me".to_owned())]);
    // Nothing of the command in debug output.
    assert_eq!(format!("{asked:?}"), "[RaiseWindow]");
    // A room that is gone raises nothing.
    app.on_matrix(clicked("!gone"));
    assert_eq!(app.take_os_requests(), []);
}

#[test]
fn a_clicked_notification_opens_its_room_like_the_room_list_does() {
    let (mut app, mut commands) = with_worker();
    assert_eq!(clicked("!b").describe(), "NoticeClicked(!b)");
    // Something half written, and a message selected, in the open room.
    type_text(&mut app, "half a thought");
    app.on_matrix(clicked("!b"));
    assert_eq!(app.active, 1);
    assert_eq!(app.focus, Pane::Composer);
    // The draft stays with its room, in the store as well.
    assert_eq!(app.composer.text(), "");
    assert_eq!(app.rooms[0].draft, "half a thought");
    assert_eq!(
        commands_sent(&mut commands),
        [
            "Typing(!a, true)",
            "Typing(!a, false)",
            "SaveDraft(!a, 14 bytes)",
            "FetchMembers(!b)",
            "OpenRoom(!b)"
        ]
    );

    // What was only being looked at makes way: the palette, a menu, the help.
    app.perform(Action::OpenPalette);
    assert!(app.modal.is_some());
    app.on_matrix(clicked("!a"));
    assert!(app.modal.is_none());
    assert_eq!(app.active, 0);
    assert_eq!(app.composer.text(), "half a thought");
    commands_sent(&mut commands);
    app.perform(Action::ToggleHelp);
    app.on_matrix(clicked("!b"));
    assert!(!app.help_open);
    assert_eq!(app.active, 1);
    // A search across rooms is ended properly.
    app.perform(Action::SearchEverywhere);
    commands_sent(&mut commands);
    app.on_matrix(clicked("!a"));
    assert!(app.modal.is_none());
    assert!(commands_sent(&mut commands).contains(&"CancelSearch".to_owned()));

    // A room that a space hides is shown in the list as well.
    app.on_matrix(MatrixEvent::Spaces(vec![crate::matrix::SpaceSummary {
        id: "!s".into(),
        name: "Space".into(),
        level: 0,
        rooms: vec!["!a".into()],
        ..Default::default()
    }]));
    app.select_space(Some(0));
    assert!(app.space.is_some());
    app.on_matrix(clicked("!b"));
    assert_eq!(app.active, 1);
    assert!(app.space.is_none());
    assert_eq!(app.cursor_room(), Some(1));
}

#[test]
fn a_click_for_the_open_room_or_a_room_that_is_gone_changes_nothing() {
    let (mut app, mut commands) = with_worker();
    // The open room: the place in the messages, a selection and a thread stay.
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.scroll = 3;
    let selected = app.timeline.selected;
    assert!(selected.is_some());
    let generation = app.generation;
    app.on_matrix(clicked("!a"));
    assert_eq!(
        (app.active, app.focus, app.timeline.scroll),
        (0, Pane::Timeline, 3)
    );
    assert_eq!(app.timeline.selected, selected);
    assert_eq!(app.generation, generation);
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    commands_sent(&mut commands);
    app.on_matrix(clicked("!a"));
    assert!(app.thread_open());
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());

    // A room that has left the list since (or never was in it): nothing, and a
    // popup that is open stays.
    app.perform(Action::OpenPalette);
    app.on_matrix(clicked("!gone"));
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    assert_eq!(app.active, 0);
    assert!(app.thread_open());
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
}

#[test]
fn a_click_ends_a_jump_that_is_under_way_and_a_view_of_older_messages() {
    let slice = |generation: u64, room: &str| MatrixEvent::Timeline {
        room_id: room.into(),
        generation,
        messages: vec![Message {
            id: "old".into(),
            item: Some(ItemRef::Event("$old".into())),
            sender: "ann".into(),
            body: "long ago".into(),
            ..Message::default()
        }],
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$old".into(),
            thread_root: None,
            reached_end: false,
        }),
    };
    // The generation of the jump that was asked for last.
    let asked = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        let mut found = None;
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::OpenEvent { generation, .. } = command {
                found = Some(generation);
            }
        }
        found.expect("no jump was asked for")
    };

    // A jump into the other room is on its way; the notification of the open
    // room is clicked. The jump is called off, and its late answer changes
    // nothing.
    let (mut app, mut commands) = with_worker();
    app.jump_to_event("!b".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(clicked("!a"));
    assert_eq!(
        commands_sent(&mut commands),
        [format!("CancelOpenEvent(generation {jump})")]
    );
    app.on_matrix(slice(jump, "!b"));
    assert_eq!(app.active, 0);
    assert!(!app.timeline.detached);

    // The same with a click for another room: that room is opened, as from the
    // room list, and shows its newest messages.
    app.jump_to_event("!b".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(clicked("!b"));
    assert_eq!(
        commands_sent(&mut commands),
        [
            format!("CancelOpenEvent(generation {jump})"),
            "FetchMembers(!b)".to_owned(),
            "OpenRoom(!b)".to_owned()
        ]
    );
    app.on_matrix(slice(jump, "!b"));
    assert!(!app.timeline.detached);
    assert!(app.messages().is_empty());

    // The view shows an older part of a room (a jump arrived). A click for
    // another room opens that one as usual.
    app.jump_to_event("!a".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(slice(jump, "!a"));
    assert!(app.timeline.detached);
    assert_eq!(app.active, 0);
    commands_sent(&mut commands);
    app.on_matrix(clicked("!b"));
    assert_eq!(app.active, 1);
    assert!(!app.timeline.detached);
    assert_eq!(
        commands_sent(&mut commands),
        ["FetchMembers(!b)", "OpenRoom(!b)"]
    );
    // A click for the room itself goes back to its newest messages.
    app.jump_to_event("!b".into(), "$old".into(), None);
    let jump = asked(&mut commands);
    app.on_matrix(slice(jump, "!b"));
    assert!(app.timeline.detached);
    commands_sent(&mut commands);
    app.on_matrix(clicked("!b"));
    assert!(!app.timeline.detached);
    assert_eq!(commands_sent(&mut commands), ["OpenRoom(!b)"]);
}

#[test]
fn a_click_is_ignored_while_a_question_has_to_be_answered() {
    // The recovery key is asked for.
    let (mut app, mut commands) = with_worker();
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    app.on_matrix(clicked("!b"));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    assert_eq!(app.active, 0);
    // A device verification is under way.
    app.modal = Some(Modal::Verify(crate::verify::VerifyPopup::flow()));
    app.on_matrix(clicked("!b"));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    assert_eq!(app.active, 0);
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());

    // The session ended and the login form is up; the rooms of the old session
    // are not gone into, and neither are those of the next one before it is in.
    let (mut app, mut commands) = with_worker();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    app.on_matrix(clicked("!b"));
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    app.modal = None;
    app.on_matrix(clicked("!b"));
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
}

fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    format!("{}", terminal.backend())
}

fn toast_text(app: &App) -> Option<&str> {
    app.toast.as_ref().map(|(text, _)| text.as_str())
}

fn detached_timeline(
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

#[test]
fn unloaded_detached_jump_banner_and_return_to_live_paths() {
    let (mut app, mut terminal, mut commands) = connected();
    app.rooms[0].messages = (40..50)
        .map(|i| remote(&i.to_string(), "ann", &format!("live {i}")))
        .collect();
    drain(&mut commands);

    // Jump to an unloaded message in the active room.
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!a, generation {generation})")]
    );

    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    assert!(app.timeline.detached);
    assert!(!app.timeline.reached_end);
    assert_eq!(app.timeline.selected, Some(5));
    assert_eq!(app.focus, Pane::Timeline);
    redraw(&mut app, &mut terminal);
    let text = screen_text(&terminal);
    assert!(text.contains("viewing older messages"), "{text}");

    // End (JumpToNewest) clears detached mode and asks for the live timeline.
    app.on_event(key(KeyCode::End));
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
    app.on_matrix(timeline(&app, vec![remote("50", "ann", "live 50")]));
    assert!(!app.timeline.detached);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("viewing older messages"));

    // Clicking the detached banner returns to live too.
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "viewing older messages");
    app.on_event(click(col + 1, row));
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");

    // Sending a text message while detached returns to the live timeline.
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    app.set_focus(Pane::Composer);
    type_text(&mut app, "back to present");
    app.on_event(key(KeyCode::Enter));
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
    assert!(cmds.iter().any(|c| c == "Send(!a)"), "{cmds:?}");

    // Sending attachments while detached returns to live too.
    let note =
        std::env::temp_dir().join(format!("matrix-rat-jump-note-{}.txt", std::process::id()));
    std::fs::write(&note, b"hello attachment").unwrap();
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..10)
        .map(|i| remote(&i.to_string(), "bob", &format!("old {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    app.attach.pending.insert(
        ("!a".to_owned(), None),
        vec![crate::upload::Chosen {
            source: note.clone().into(),
            name: "note.txt".to_owned(),
            size: 16,
        }],
    );
    redraw(&mut app, &mut terminal);
    app.set_focus(Pane::Composer);
    app.on_event(key(KeyCode::Enter));
    let _ = std::fs::remove_file(&note);
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "OpenRoom(!a)"), "{cmds:?}");
    assert!(
        cmds.iter().any(|c| c == "SendFiles(!a, 1 files)"),
        "{cmds:?}"
    );

    // Returning to live inside a detached thread sends OpenThread instead of OpenRoom.
    app.jump_to_event("!a".into(), "$ev2".into(), Some("$root".into()));
    let generation = app.next_gen;
    drain(&mut commands);
    let thread_slice = vec![
        remote("1", "bob", "older reply 1"),
        remote("2", "bob", "older reply 2"),
    ];
    app.on_matrix(detached_timeline(
        "!a",
        generation,
        "$ev2",
        Some("$root"),
        false,
        thread_slice,
    ));
    assert!(app.thread_open());
    assert!(app.timeline.detached);
    app.after_a_pause();
    app.on_event(key(KeyCode::End));
    assert!(app.thread_open());
    assert!(!app.timeline.detached);
    let cmds = drain(&mut commands);
    assert!(
        cmds.iter().any(|c| c == "OpenThread(!a, $root)"),
        "{cmds:?}"
    );
}

#[test]
fn return_to_live_and_timeline_reset_remap_compose_and_selection_by_event_id() {
    let with_id = |id: &str, event: &str, sender: &str, body: &str| Message {
        id: id.into(),
        item: Some(ItemRef::Event(event.into())),
        sender: sender.into(),
        own: sender == "me",
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };

    // 1. Reply and selection started in a detached slice (prefix `t2-`) survive
    //    "back to live" when the live timeline (`t1-`) carries the same event id.
    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].messages = vec![with_id("t1-0", "$ev_live", "ann", "live")];
    drain(&mut commands);

    app.jump_to_event("!a".into(), "$ev_target".into(), None);
    let jump_gen = app.next_gen;
    drain(&mut commands);
    app.on_matrix(detached_timeline(
        "!a",
        jump_gen,
        "$ev_target",
        None,
        false,
        vec![
            with_id("t2-0", "$ev_earlier", "bob", "earlier"),
            with_id("t2-1", "$ev_target", "bob", "target"),
        ],
    ));
    assert!(app.timeline.detached);
    assert_eq!(app.timeline.selected, Some(1));
    app.compose_mode = ComposeMode::Reply(1);

    // Return to live; the live list has different timeline ids (`t1-*`) and `$ev_target`
    // now sits at index 0.
    app.return_to_live();
    drain(&mut commands);
    app.on_matrix(timeline(
        &app,
        vec![
            with_id("t1-0", "$ev_target", "bob", "target"),
            with_id("t1-1", "$ev_newest", "ann", "newest"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    assert_eq!(app.timeline.selected, Some(0));

    // 2. Edit started in a detached slice cancels cleanly when the event is absent
    //    from the live timeline, even if local ids happen to collide.
    app.jump_to_event("!a".into(), "$ev_old_mine".into(), None);
    let jump_gen = app.next_gen;
    drain(&mut commands);
    app.on_matrix(detached_timeline(
        "!a",
        jump_gen,
        "$ev_old_mine",
        None,
        false,
        vec![with_id("0", "$ev_old_mine", "me", "old mine")],
    ));
    app.composer.set_text("unsent draft");
    app.begin_edit(0, "old mine");
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));

    app.return_to_live();
    drain(&mut commands);
    app.toast = None;
    app.on_matrix(timeline(
        &app,
        vec![with_id("0", "$ev_other_mine", "me", "other mine")],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "unsent draft");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("Edit cancelled")),
        "expected cancel toast, got {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );

    // 3. A timeline rebuilt after `TimelineReset` (new prefix `t3-`) also keeps reply
    //    and selection on the same event id (with a newer message after it so index 1
    //    cannot pass via the last-message fallback).
    app.compose_mode = ComposeMode::Reply(0);
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(0);
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![
            with_id("t3-0", "$ev_before", "ann", "before"),
            with_id("t3-1", "$ev_other_mine", "me", "other mine"),
            with_id("t3-2", "$ev_after", "bob", "after"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Reply(1));
    assert_eq!(app.timeline.selected, Some(1));
}

#[test]
fn timeline_reset_keeps_transaction_target_and_toasts_on_cancel() {
    let remote_msg = |id: &str, event: &str, body: &str| Message {
        id: id.into(),
        item: Some(ItemRef::Event(event.into())),
        sender: "ann".into(),
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };
    let sending_msg = |id: &str, txn: &str, body: &str| Message {
        id: id.into(),
        item: Some(ItemRef::Transaction(txn.into())),
        sender: "me".into(),
        own: true,
        state: SendState::Sending,
        time: "10:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    };

    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].messages = vec![
        sending_msg("t1-0", "txn-sending", "still sending"),
        remote_msg("t1-1", "$ev_after", "after"),
    ];
    app.timeline.generation = Some(app.generation);
    app.composer.set_text("saved draft");
    app.begin_edit(0, "still sending");
    type_text(&mut app, " revised");
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(0);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    drain(&mut commands);

    // TimelineReset + rebuilt timeline (`t2-*`): edit, edited text, and selection all
    // stay on `txn-sending` at index 1 (not last index 2).
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![
            remote_msg("t2-0", "$ev_before", "before"),
            sending_msg("t2-1", "txn-sending", "still sending"),
            remote_msg("t2-2", "$ev_after", "after"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Edit(1));
    assert_eq!(app.composer.text(), "still sending revised");
    assert_eq!(app.timeline.selected, Some(1));

    // Reply on the same `Transaction` target also survives a reset.
    app.cancel_compose();
    app.compose_mode = ComposeMode::Reply(1);
    app.timeline.selected = Some(1);
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![
            sending_msg("t3-0", "txn-sending", "still sending"),
            remote_msg("t3-1", "$ev_after", "after"),
        ],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    assert_eq!(app.timeline.selected, Some(0));

    // When the reply target vanishes across a reset, cancelling shows a toast.
    app.toast = None;
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation: app.generation,
    });
    app.on_matrix(timeline(
        &app,
        vec![remote_msg("t4-0", "$ev_after", "after")],
    ));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(msg, _)| msg.contains("Reply cancelled")),
        "expected reply-cancel toast, got {:?}",
        app.toast.as_ref().map(|(m, _)| m)
    );
}

#[test]
fn jump_failure_toasts_without_touching_active_view() {
    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].messages = vec![remote("1", "ann", "first"), remote("2", "bob", "second")];
    app.timeline.selected = Some(1);
    app.timeline.scroll = 4;
    app.composer.set_text("draft in progress");
    let saved_gen = app.generation;
    drain(&mut commands);

    app.jump_to_event("!b".into(), "$missing".into(), None);
    let jump_gen = app.next_gen;
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!b, generation {jump_gen})")]
    );

    // Stale JumpFailed for another generation is ignored.
    app.on_matrix(MatrixEvent::JumpFailed {
        generation: jump_gen.saturating_sub(1),
        reason: "stale failure".into(),
    });
    assert!(app.toast.is_none());
    assert!(app.pending_jump.is_some());

    app.on_matrix(MatrixEvent::JumpFailed {
        generation: jump_gen,
        reason: "Message not found".into(),
    });
    assert!(app.pending_jump.is_none());
    assert_eq!(toast_text(&app), Some("Message not found"));
    assert_eq!(app.active, 0);
    assert_eq!(app.generation, saved_gen);
    assert_eq!(app.rooms[0].messages.len(), 2);
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(app.timeline.scroll, 4);
    assert_eq!(app.composer.text(), "draft in progress");
}

#[test]
fn detached_view_blocks_read_receipts_and_keeps_live_unreads_intact() {
    let (mut app, mut terminal, mut commands) = connected();
    app.rooms[0].messages = vec![remote("10", "ann", "recent")];
    redraw(&mut app, &mut terminal);
    drain(&mut commands);

    app.jump_to_event("!a".into(), "$ev2".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice = (0..5)
        .map(|i| remote(&i.to_string(), "bob", &format!("slice {i}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev2", None, false, slice,
    ));
    redraw(&mut app, &mut terminal);
    app.after_draw();

    // Reading a historical slice never marks the live room read.
    let cmds = drain(&mut commands);
    assert!(!cmds.iter().any(|c| c.contains("MarkRead")), "{cmds:?}");
    assert!(app.timeline.marked_read.is_none());

    // Sidebar unread counters continue updating while detached.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a", "Alpha", RoomCategory::Room, 3),
        summary("!b", "Beta", RoomCategory::Room, 2),
    ]));
    assert_eq!(app.rooms[0].unread, 3);
    assert_eq!(app.rooms[1].unread, 2);

    // Returning to live and redrawing resumes read receipts cleanly.
    app.on_event(key(KeyCode::End));
    drain(&mut commands);
    app.on_matrix(timeline(&app, vec![remote("11", "ann", "newest")]));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    let cmds = drain(&mut commands);
    assert!(cmds.iter().any(|c| c == "MarkRead(!a)"), "{cmds:?}");
}

#[test]
fn detached_forward_pagination_anchors_view_and_stops_at_end() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);

    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice: Vec<Message> = (0..25)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));

    // Scroll down to the bottom of the slice (`scroll == 0`), triggering forward pagination.
    for _ in 0..8 {
        app.on_event(key(KeyCode::PageDown));
    }
    assert_eq!(app.timeline.scroll, 0);
    frame(&mut app, &mut terminal);
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);
    assert!(app.timeline.loading_newer);
    redraw(&mut app, &mut terminal);
    assert!(screen_text(&terminal).contains("loading newer messages"));

    // Deliver newer messages; viewport anchor keeps bottom visible line above the new messages.
    let mut expanded: Vec<Message> = (0..32)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: expanded.clone(),
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$ev5".into(),
            thread_root: None,
            reached_end: false,
        }),
    });
    app.on_matrix(MatrixEvent::PaginatedForwards {
        generation: app.generation,
        reached_end: false,
    });
    assert!(!app.timeline.loading_newer);
    redraw(&mut app, &mut terminal);
    let text = screen_text(&terminal);
    assert!(
        app.timeline.scroll > 0,
        "anchor should hold above newer items"
    );
    assert!(text.contains("msg 24"), "{text}");

    // Scroll down again to reach the bottom, then hit the end of the timeline.
    for _ in 0..8 {
        app.on_event(key(KeyCode::PageDown));
    }
    assert_eq!(app.timeline.scroll, 0);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);

    expanded.push(remote("32", "bob", "msg 32"));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation: app.generation,
        messages: expanded,
        reached_start: false,
        detached: Some(crate::matrix::DetachedTimeline {
            target_event: "$ev5".into(),
            thread_root: None,
            reached_end: true,
        }),
    });
    app.on_matrix(MatrixEvent::PaginatedForwards {
        generation: app.generation,
        reached_end: true,
    });
    assert!(app.timeline.reached_end);
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.contains("PaginateForwards"))
    );
}

/// A page of newer messages of a detached slice that could not be loaded is not its
/// end: the pill goes, and scrolling down asks again.
#[test]
fn a_failed_page_of_newer_messages_is_not_the_end_of_the_slice() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice: Vec<Message> = (0..25)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    for _ in 0..8 {
        app.on_event(key(KeyCode::PageDown));
    }
    frame(&mut app, &mut terminal);
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);

    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: true,
    });
    assert!(!app.timeline.loading_newer && !app.timeline.reached_end);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("loading newer messages"));
    app.on_event(key(KeyCode::PageDown));
    redraw(&mut app, &mut terminal);
    app.after_draw();
    assert_eq!(drain(&mut commands), ["PaginateForwards(!a)"]);
}

/// A short slice whose newer page fails asks once, not again and again by itself:
/// filling it starts again when the sync is back, or after a restart.
#[test]
fn a_short_slice_whose_newer_page_fails_asks_once_until_the_sync_is_back() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.jump_to_event("!a".into(), "$ev5".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    let slice: Vec<Message> = (0..3)
        .map(|i| remote(&i.to_string(), "bob", &format!("msg {i:02}")))
        .collect();
    app.on_matrix(detached_timeline(
        "!a", generation, "$ev5", None, false, slice,
    ));
    let forwards = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .iter()
            .filter(|c| c.starts_with("PaginateForwards"))
            .count()
    };
    let mut asked = 0;
    for _ in 0..6 {
        frame(&mut app, &mut terminal);
        asked += forwards(&mut commands);
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: true,
        });
    }
    frame(&mut app, &mut terminal);
    asked += forwards(&mut commands);
    assert!(!app.timeline.view_full, "the slice is short");
    assert_eq!(asked, 1, "one request, not one after each failure");

    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    frame(&mut app, &mut terminal);
    assert_eq!(
        forwards(&mut commands),
        1,
        "asked again when the sync is back"
    );

    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: true,
    });
    app.clear_in_flight_for_restart();
    assert_eq!(
        app.timeline.empty_forward_batches, 0,
        "a restart starts afresh"
    );
    // The refusal of a request that went out before the restart comes late: it
    // stops nothing (no request is in flight).
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation: app.generation,
        newer: true,
    });
    assert_eq!(app.timeline.empty_forward_batches, 0, "a late refusal");
}

#[test]
fn opening_links_handles_event_room_user_broken_and_http() {
    let (mut app, _terminal, mut commands) = connected();
    app.rooms[0].alias = Some("#alpha:example.org".into());
    app.rooms[0].messages = vec![remote("1", "ann", "already here")];
    app.rooms[1].id = "!b:example.org".into();
    drain(&mut commands);

    // 1. Joined event by room ID -> OpenEvent.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org/%24old"));
    let jump1_gen = app.next_gen;
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!b:example.org, generation {jump1_gen})")]
    );
    assert!(app.take_opened().is_empty());

    // 2. Joined event by room alias ($ev1 loaded in room 0 -> selects locally and cancels prior jump).
    assert!(app.try_open_matrix_link("matrix:r/alpha:example.org/e/ev1"));
    assert_eq!(
        drain(&mut commands),
        [format!("CancelOpenEvent(generation {jump1_gen})")]
    );
    assert_eq!(app.timeline.selected, Some(0));

    // 3. Event in an unjoined room -> toast, never OpenEvent or browser.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21unknown:example.org/%24ev"));
    assert_eq!(
        toast_text(&app),
        Some("Join this room before jumping to a message in it")
    );
    assert!(drain(&mut commands).is_empty());
    assert!(app.take_opened().is_empty());

    // 4. Joined room link -> switches room.
    assert!(app.try_open_matrix_link("https://matrix.to/#/%21b:example.org"));
    assert_eq!(app.active, 1);
    drain(&mut commands);

    // 5. Unjoined room with ?via= -> Stage::Preview (never joins sight unseen).
    assert!(
        app.try_open_matrix_link(
            "https://matrix.to/#/%23public:example.org?via=one.org&via=two.org"
        )
    );
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.stage, crate::manage::Stage::Preview);
            assert_eq!(popup.preview_target, "#public:example.org");
            assert_eq!(
                popup.preview_via,
                vec!["one.org".to_owned(), "two.org".to_owned()]
            );
            assert!(popup.preview_loading);
        }
        other => panic!("expected Preview modal, got {other:?}"),
    }
    assert_eq!(
        drain(&mut commands),
        vec!["Manage(Preview(request 1, via 2 servers))".to_owned()]
    );
    app.modal = None;

    // 6. User link -> UserInfo modal for that user.
    assert!(app.try_open_matrix_link("matrix:u/carol:example.org"));
    match &app.modal {
        Some(Modal::UserInfo(popup)) => {
            assert_eq!(popup.user_id, "@carol:example.org");
        }
        other => panic!("expected UserInfo modal, got {other:?}"),
    }
    app.modal = None;

    // 7. Broken Matrix link -> toast, never launches browser.
    assert!(app.try_open_matrix_link("https://matrix.to/#/not-valid"));
    assert!(app.toast.is_some());
    assert!(app.take_opened().is_empty());

    // 8. Normal HTTP link inside a selected message -> opens external browser.
    let web = remote("2", "ann", "see https://example.com/docs");
    app.rooms[app.active].messages.push(web);
    app.timeline.selected = Some(app.rooms[app.active].messages.len() - 1);
    app.set_focus(Pane::Timeline);
    app.perform(Action::Open);
    assert_eq!(app.take_opened(), ["https://example.com/docs"]);
}

#[test]
fn jump_to_reply_supports_loaded_unloaded_quote_click_menu_and_non_replies() {
    let (mut app, mut terminal, mut commands) = connected();
    let m0 = remote("0", "ann", "root question");
    let mut m1 = remote("1", "bob", "loaded reply");
    m1.reply_to = Some(("ann".into(), "root question".into()));
    m1.reply_event = Some("$ev0".into());
    let mut m2 = remote("2", "bob", "unloaded reply");
    m2.reply_to = Some(("ann".into(), "an earlier message".into()));
    m2.reply_event = Some("$ev_old".into());
    app.rooms[0].messages = vec![m0, m1, m2];
    drain(&mut commands);

    // Loaded reply via `p` key selects target locally.
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(1);
    app.on_event(key(KeyCode::Char('p')));
    assert_eq!(app.timeline.selected, Some(0));
    assert!(drain(&mut commands).is_empty());

    // Clicking the quote line jumps to m0 too.
    app.timeline.selected = Some(1);
    redraw(&mut app, &mut terminal);
    let (col, quote_row) = find(&terminal, "┃ ann: root question");
    app.on_event(click(col, quote_row));
    assert_eq!(app.timeline.selected, Some(0));

    // Message context menu offers "Go to replied message" for replies.
    app.timeline.selected = Some(1);
    app.perform(Action::ContextMenu);
    match &app.modal {
        Some(Modal::Menu(menu)) => {
            assert!(
                menu.items
                    .iter()
                    .any(|item| item.label == "Go to replied message"),
                "{:?}",
                menu.items
                    .iter()
                    .map(|item| &item.label)
                    .collect::<Vec<_>>()
            );
        }
        other => panic!("expected message menu, got {other:?}"),
    }
    app.modal = None;

    // Unloaded reply via `p` dispatches OpenEvent.
    app.timeline.selected = Some(2);
    app.on_event(key(KeyCode::Char('p')));
    assert_eq!(
        drain(&mut commands),
        [format!("OpenEvent(!a, generation {})", app.next_gen)]
    );

    // Non-reply message via `p` shows a clear toast.
    app.cancel_pending_jump();
    app.timeline.selected = Some(0);
    app.on_event(key(KeyCode::Char('p')));
    assert_eq!(toast_text(&app), Some("That message is not a reply"));
}

#[test]
fn a_start_link_to_a_room_that_arrives_late_opens_the_room_not_a_preview() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.user_id = Some("@me:example.org".into());
    app.startup_room_wait = Duration::from_secs(3600);
    app.startup_target = Some("!late:example.org".into());

    // Synced, with a first list that does not have the room yet: nothing is decided.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!a:example.org",
        "Alpha",
        RoomCategory::Room,
        0,
    )]));
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    app.on_tick();
    assert!(app.startup_target.is_some());
    assert!(app.modal.is_none());

    // The room arrives: it is opened.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!late:example.org", "Late", RoomCategory::Room, 0),
    ]));
    assert!(app.startup_target.is_none());
    assert!(app.modal.is_none());
    assert_eq!(app.room_id().as_deref(), Some("!late:example.org"));
    drain(&mut commands);

    // A popup in the way stops the wait; it starts again afterwards.
    app.startup_target = Some("!behind:example.org".into());
    app.startup_missing_since = None;
    app.on_tick();
    assert!(app.startup_missing_since.is_some());
    app.perform(Action::OpenEmoji);
    assert!(app.modal.is_some());
    app.on_tick();
    assert!(app.startup_missing_since.is_none());
    app.modal = None;
    app.startup_target = None;

    // A room that never arrives is previewed once the wait is over.
    app.startup_target = Some("!never:example.org".into());
    app.startup_missing_since = None;
    app.on_tick();
    assert!(app.startup_target.is_some());
    app.startup_room_wait = Duration::ZERO;
    app.on_tick();
    assert!(app.startup_target.is_none());
    assert!(app.modal.is_some());
}

#[test]
fn cli_startup_target_waits_for_sync_and_recovery_and_fires_once() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.rooms.clear();
    app.matrix = Some(handle);
    app.startup_target = Some("https://matrix.to/#/%21b:example.org/%24start".into());

    // NeedLogin must not drop startup_target.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.startup_target.is_some());
    assert!(drain(&mut commands).is_empty());

    // LoggedIn + Recovery(NeedsKey) opens recovery and keeps target deferred.
    app.modal = None;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Recovery(
        crate::matrix::RecoveryStatus::NeedsKey,
    ));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    let pre_cmds = drain(&mut commands);
    assert!(
        !pre_cmds.iter().any(|c| c.starts_with("OpenEvent")),
        "{pre_cmds:?}"
    );

    // Unlocking recovery executes startup_target once and clears it.
    app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
    assert!(app.modal.is_none());
    assert!(app.startup_target.is_none());
    let cmds = drain(&mut commands);
    assert_eq!(
        cmds,
        [format!(
            "OpenEvent(!b:example.org, generation {})",
            app.next_gen
        )]
    );

    // Further room updates never re-trigger the consumed startup_target.
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    assert!(drain(&mut commands).is_empty());

    // Startup link in demo mode works without a worker.
    let mut demo = App::demo();
    demo.startup_target = Some("https://matrix.to/#/@alice:example.org".into());
    demo.maybe_open_startup_target();
    assert!(demo.startup_target.is_none());
    assert!(matches!(
        &demo.modal,
        Some(Modal::UserInfo(popup)) if popup.user_id == "@alice:example.org"
    ));
}

#[test]
fn detached_banner_counts_new_messages_and_ignores_notices_when_detached() {
    use crate::matrix::Notice;
    use crate::notify::NotifyMode;
    let (mut app, mut terminal, mut commands) = connected();
    app.notify_mode = NotifyMode::Terminal;
    app.rooms[0].messages = vec![remote("1", "ann", "live msg")];
    drain(&mut commands);

    let notice = |room: &str, thread: Option<&str>| {
        MatrixEvent::Notice(Notice {
            room_id: room.into(),
            room: "Alpha".into(),
            sender: "bob".into(),
            body: "ping".into(),
            highlight: false,
            thread: thread.map(str::to_owned),
        })
    };

    // Live view at bottom & focused: notice suppressed because message is on screen.
    app.on_matrix(notice("!a", None));
    assert!(app.take_notices().0.is_empty());

    // Jump to an unloaded message: detached slice opens at generation `g`.
    app.jump_to_event("!a".into(), "$old1".into(), None);
    let generation = app.next_gen;
    drain(&mut commands);
    app.on_matrix(detached_timeline(
        "!a",
        generation,
        "$old1",
        None,
        false,
        vec![
            remote("1", "bob", "old one"),
            Message {
                item: Some(crate::model::ItemRef::Event("$old1".into())),
                ..remote("2", "bob", "old target")
            },
        ],
    ));
    assert!(app.timeline.detached);
    assert_eq!(app.timeline.scroll, 0);

    // Even with scroll == 0 and window focused, a new live message triggers a notice
    // when viewing a detached slice (`!detached` is required for watching).
    app.on_matrix(notice("!a", None));
    assert_eq!(app.take_notices().0.len(), 1);

    // Stale generation DetachedNew is ignored; matching generation updates banner.
    app.on_matrix(MatrixEvent::DetachedNew {
        generation: generation - 1,
        count: 9,
    });
    assert_eq!(app.timeline.detached_new, 0);
    app.on_matrix(MatrixEvent::DetachedNew {
        generation,
        count: 3,
    });
    assert_eq!(app.timeline.detached_new, 3);
    redraw(&mut app, &mut terminal);
    find(&terminal, "viewing older messages · 3 new · End");

    // Pagination within the same detached slice preserves detached_new.
    app.on_matrix(detached_timeline(
        "!a",
        generation,
        "$old1",
        None,
        false,
        vec![remote("0", "bob", "older still")],
    ));
    assert_eq!(app.timeline.detached_new, 3);

    // Works identically inside a detached thread.
    app.jump_to_event("!a".into(), "$reply_old".into(), Some("$root".into()));
    let tgen = app.next_gen;
    app.on_matrix(detached_timeline(
        "!a",
        tgen,
        "$reply_old",
        Some("$root"),
        false,
        vec![Message {
            item: Some(crate::model::ItemRef::Event("$reply_old".into())),
            ..remote("3", "bob", "old reply")
        }],
    ));
    app.on_matrix(MatrixEvent::DetachedNew {
        generation: tgen,
        count: 2,
    });
    redraw(&mut app, &mut terminal);
    find(&terminal, "viewing older messages · 2 new · End");

    // Returning to live clears detached_new.
    app.perform(Action::JumpToNewest);
    assert_eq!(app.timeline.detached_new, 0);
}

#[test]
fn room_list_quick_filters_combine_and_reset_on_esc_and_logout() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut dm_fav = summary("!dmfav", "Alice", RoomCategory::Favourite, 1);
    dm_fav.direct = true;
    let mut dm_read = summary("!dm", "Dan", RoomCategory::Person, 0);
    dm_read.direct = true;
    let mut low_unread = summary("!low", "LowNews", RoomCategory::LowPriority, 4);
    low_unread.direct = false;
    let ch_unread = summary("!unread", "Rust", RoomCategory::Room, 2);
    let ch_open = summary("!open", "OpenChannel", RoomCategory::Room, 0);
    app.on_matrix(MatrixEvent::Rooms(vec![
        dm_fav, ch_open, dm_read, ch_unread, low_unread,
    ]));
    app.open_room(1); // OpenChannel (`!open`, read group room)
    drain(&mut commands);

    let names = |app: &App| -> Vec<String> {
        app.visible_rooms()
            .into_iter()
            .map(|i| app.rooms[i].name.clone())
            .collect()
    };
    assert_eq!(
        names(&app),
        ["Alice", "Dan", "OpenChannel", "Rust", "LowNews"]
    );

    // Alt-O ("Unread only"): keeps unread rooms + OpenChannel (active).
    app.on_event(key_mod(KeyCode::Char('o'), KeyModifiers::ALT));
    assert!(app.sidebar.unread_only);
    assert_eq!(names(&app), ["Alice", "OpenChannel", "Rust", "LowNews"]);

    // Alt-D ("People only"): combined AND filter -> direct unread (Alice) + OpenChannel (active).
    app.on_event(key_mod(KeyCode::Char('d'), KeyModifiers::ALT));
    assert!(app.sidebar.people_only);
    assert_eq!(names(&app), ["Alice", "OpenChannel"]);

    // Toggle Unread off via clicking chip -> People only (Alice in Favourites + Dan + OpenChannel).
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "● Unread");
    app.on_event(click(col + 2, row));
    assert!(!app.sidebar.unread_only);
    assert_eq!(names(&app), ["Alice", "Dan", "OpenChannel"]);

    // Combine with space + text filter.
    app.on_matrix(MatrixEvent::Spaces(vec![crate::matrix::SpaceSummary {
        id: "!sp".into(),
        name: "Friends".into(),
        level: 0,
        rooms: vec!["!dmfav".into(), "!open".into()],
        ..Default::default()
    }]));
    app.select_space(Some(0));
    assert_eq!(names(&app), ["Alice", "OpenChannel"]);
    app.sidebar.filter.set("ali");
    assert_eq!(names(&app), ["Alice"]);
    app.sidebar.filter.clear();

    // Command palette toggles People off cleanly.
    app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
    type_text(&mut app, "Filter: People");
    app.on_event(key(KeyCode::Enter));
    assert!(!app.sidebar.people_only);

    // Narrow sidebar (inner.width < 18): compact indicator instead of chip strip.
    app.sidebar.width = 16;
    app.perform(Action::FilterUnread);
    app.perform(Action::FilterPeople);
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(!screen.contains("● Unread"), "{screen}");
    find(&terminal, " UP");

    // Esc in sidebar resets quick filters and typed filter.
    app.sidebar.filter.set("rust");
    app.set_focus(Pane::Sidebar);
    app.on_event(key(KeyCode::Esc));
    assert!(app.sidebar.filter.is_empty());
    assert!(!app.sidebar.unread_only);
    assert!(!app.sidebar.people_only);

    // Unicode room names still filter case-insensitively and empty filter returns full order.
    app.select_space(None);
    app.rooms[0].name = "Übung".to_owned();
    app.sidebar.filter.set("üb");
    assert_eq!(names(&app), ["Übung"]);
    app.sidebar.filter.clear();
    assert_eq!(
        names(&app),
        ["Übung", "Dan", "OpenChannel", "Rust", "LowNews"]
    );

    // Session-only: reset_session clears quick filters, and Config ignores them.
    app.perform(Action::FilterUnread);
    app.perform(Action::FilterPeople);
    app.reset_session();
    assert!(!app.sidebar.unread_only);
    assert!(!app.sidebar.people_only);
    let cfg = Config::parse("unread_only = true\npeople_only = true\n").unwrap();
    let fresh = App::new(&cfg, PathBuf::new(), None);
    assert!(!fresh.sidebar.unread_only);
    assert!(!fresh.sidebar.people_only);
}

/// Forty rooms, for what depends on the place in a long list.
fn many_rooms(name: &str) -> MatrixEvent {
    let rooms = (0..40).map(|n| {
        let id = format!("!{name}{n}");
        summary(&id, &format!("{name} {n:02}"), RoomCategory::Room, 0)
    });
    MatrixEvent::Rooms(rooms.collect())
}

/// What was looked for among the rooms of a session is nothing to the next one, which
/// would list only what it matches.
#[test]
fn the_filter_of_the_room_list_goes_with_its_session() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
    type_text(&mut app, "alpha");
    assert_eq!(app.visible_rooms().len(), 1);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(!screen.contains("alpha"), "{screen}");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@other:example.org".into(),
    });
    app.on_matrix(many_rooms("Harbour"));
    assert_eq!(app.visible_rooms().len(), 40);
}

/// Nor is the place in its list, far down as it may have been.
#[test]
fn the_next_session_begins_at_the_top_of_its_room_list() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_matrix(many_rooms("Garden"));
    app.set_focus(Pane::Sidebar);
    for _ in 0..35 {
        app.on_event(key(KeyCode::Down));
    }
    redraw(&mut app, &mut terminal);
    assert!(app.sidebar.cursor > 0 && app.sidebar.scroll > 0);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@other:example.org".into(),
    });
    app.on_matrix(many_rooms("Harbour"));
    assert_eq!(app.cursor_room(), app.open_index());
    redraw(&mut app, &mut terminal);
    find(&terminal, "Harbour 00");
}

#[test]
fn space_unread_counts_subspaces_muted_shared_other_indicator_and_palette() {
    use crate::matrix::SpaceSummary;
    let (mut app, mut terminal, _commands) = connected();
    let r_parent = summary("!rp", "ParentRoom", RoomCategory::Room, 2);
    let mut r_sub = summary("!rs", "SubRoom", RoomCategory::Room, 3);
    r_sub.mention = true;
    let mut r_muted = summary("!rm", "MutedRoom", RoomCategory::Room, 9);
    r_muted.muted = true;
    r_muted.mention = true;
    let r_shared = summary("!rsh", "SharedRoom", RoomCategory::Room, 4);
    let mut r_marked = summary("!rmk", "MarkedRoom", RoomCategory::LowPriority, 0);
    r_marked.marked_unread = true;
    let mut r_direct_low = summary("!dl", "Dana", RoomCategory::LowPriority, 0);
    r_direct_low.direct = true;
    r_direct_low.marked_unread = true;

    app.on_matrix(MatrixEvent::Rooms(vec![
        r_parent,
        r_sub,
        r_muted,
        r_shared,
        r_marked,
        r_direct_low,
    ]));
    app.on_matrix(MatrixEvent::Spaces(vec![
        // Parent Work lists !rp AND !rs directly; Team also lists !rs and !rm and !rsh -> !rs must not double-count, !rm is muted!
        SpaceSummary {
            id: "!work".into(),
            name: "Work".into(),
            level: 0,
            rooms: vec!["!rp".into(), "!rs".into()],
            ..Default::default()
        },
        SpaceSummary {
            id: "!team".into(),
            name: "Team".into(),
            level: 1,
            rooms: vec!["!rs".into(), "!rm".into(), "!rsh".into()],
            ..Default::default()
        },
        // Second top-level space Play shares !rsh and contains marked-unread !rmk.
        SpaceSummary {
            id: "!play".into(),
            name: "Play".into(),
            level: 0,
            rooms: vec!["!rsh".into(), "!rmk".into()],
            ..Default::default()
        },
    ]));

    // Work (level 0): !rp(2) + !rs(3,@) + !rsh(4) = 9, mention = true (!rm muted excluded, !rs counted once!).
    assert_eq!(
        app.space_unread(0),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 9,
            mention: true,
        }
    );
    // Team (sub-space): !rs(3,@) + !rsh(4) = 7, mention = true.
    assert_eq!(
        app.space_unread(1),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 7,
            mention: true,
        }
    );
    // Play (level 0): !rsh(4) + !rmk(marked, 0) = 4, unread = true, mention = false (!rsh counts in BOTH Work and Play!).
    assert_eq!(
        app.space_unread(2),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 4,
            mention: false,
        }
    );

    // Selecting Work: other_spaces_unread sees !rmk (marked_unread, 0 notifications -> unread: true), ignores Team rooms already in Work!
    app.select_space(Some(0));
    assert_eq!(
        app.other_spaces_unread(),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 0,
            mention: false,
        }
    );
    redraw(&mut app, &mut terminal);
    find(&terminal, "◂ Work 9 ▸ •");

    // Selecting Play: other spaces (!rp 2 + !rs 3,@) -> 5 unread + mention indicator "+5".
    app.select_space(Some(2));
    assert_eq!(
        app.other_spaces_unread(),
        crate::model::SpaceUnread {
            unread: true,
            notifications: 5,
            mention: true,
        }
    );
    redraw(&mut app, &mut terminal);
    find(&terminal, "◂ Play 4 ▸ +5");

    // All rooms: no "other" indicator.
    app.select_space(None);
    assert!(!app.other_spaces_unread().unread);

    // Command palette shows spaces with unread counts and switches to Work › Team.
    app.on_event(key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
    redraw(&mut app, &mut terminal);
    type_text(&mut app, "Work Team");
    redraw(&mut app, &mut terminal);
    find(&terminal, "7 unread · @");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.space_name().as_deref(), Some("Work › Team"));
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
fn settings_enter_while_selected_offscreen_only_reveals_it() {
    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.modal = Some(Modal::Settings(SettingsMenu::for_platform(
        false,
        crate::platform::Platform::Browser,
    )));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let initial_theme = app.theme.name.clone();
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.current() == Setting::Theme && menu.selected_visible
    ));

    // Swipe down so Theme scrolls out of view; Enter only reveals it without changing it.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 20,
    });
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if !menu.selected_visible
    ));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.theme.name, initial_theme);
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.selected_visible
    ));

    // Same for Right: first press reveals, second press changes.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 20,
    });
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if !menu.selected_visible
    ));
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.theme.name, initial_theme);
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.selected_visible
    ));
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.theme.name, initial_theme);

    // Log out offscreen: first Enter only reveals it, second asks, third logs out.
    let (handle, mut rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.modal = Some(Modal::Settings(SettingsMenu::select_on(
        Setting::Logout,
        false,
        crate::platform::Platform::Browser,
    )));
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.current() == Setting::Logout && menu.selected_visible
    ));
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: -200,
    });
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if !menu.selected_visible
    ));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), None);
    assert!(rx.try_recv().is_err());
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.selected_visible
    ));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(question::About::Logout));
    let mut sent_logout = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, MatrixCmd::Logout) {
            sent_logout = true;
        }
    }
    assert!(!sent_logout, "first visible Enter must only ask");
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Enter));
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, MatrixCmd::Logout) {
            sent_logout = true;
        }
    }
    assert!(sent_logout, "second visible Enter did not send Logout");
}

#[test]
fn settings_swipe_scrolls_by_visual_row_without_wrapping() {
    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.modal = Some(Modal::Settings(SettingsMenu::for_platform(
        false,
        crate::platform::Platform::Browser,
    )));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let draw_text = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        redraw(app, terminal);
        let buf = terminal.backend().buffer();
        (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let initial = draw_text(&mut app, &mut terminal);
    assert!(initial.contains("Theme"), "{initial}");

    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 1,
    });
    let _ = draw_text(&mut app, &mut terminal);
    match &app.modal {
        Some(Modal::Settings(menu)) => assert_eq!(menu.scroll, 1),
        other => panic!("expected settings modal: {other:?}"),
    }

    // Swiping far down clamps at the bottom and never wraps back to Theme.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 200,
    });
    let bottom = draw_text(&mut app, &mut terminal);
    assert!(bottom.contains("Log out"), "{bottom}");
    assert!(!bottom.contains("Appearance"), "{bottom}");

    // Pressing Down reveals the selected setting again.
    app.on_event(key(KeyCode::Down));
    let after_down = draw_text(&mut app, &mut terminal);
    let selected_label = match &app.modal {
        Some(Modal::Settings(menu)) => {
            assert!(
                menu.scroll < 10,
                "expected scroll near top, got {}",
                menu.scroll
            );
            menu.current().label()
        }
        other => panic!("expected settings modal: {other:?}"),
    };
    assert!(after_down.contains(selected_label), "{after_down}");

    // Swiping far up clamps cleanly at 0.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: -200,
    });
    let _ = draw_text(&mut app, &mut terminal);
    match &app.modal {
        Some(Modal::Settings(menu)) => assert_eq!(menu.scroll, 0),
        other => panic!("expected settings modal: {other:?}"),
    }
}

#[test]
fn setting_text_edit_only_writes_download_dir_for_download_dir() {
    let mut app = App::demo();
    app.download_dir = "/tmp/original-downloads".to_owned();

    // Editing DownloadDir writes download_dir as before.
    app.perform_setting(Setting::DownloadDir);
    let Some(Modal::Settings(menu)) = &mut app.modal else {
        panic!("expected settings modal");
    };
    assert_eq!(
        menu.editing.as_ref().map(LineEdit::as_str),
        Some("/tmp/original-downloads")
    );
    menu.editing = Some(LineEdit::from("/tmp/new-downloads"));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.download_dir, "/tmp/new-downloads");
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.editing.is_none()
    ));

    // Submitting text on a non-text setting must not fall through into download_dir.
    let mut menu = SettingsMenu::select(Setting::Theme, app.has_theme_pair());
    menu.editing = Some(LineEdit::from("/tmp/wrong-setting"));
    app.modal = Some(Modal::Settings(menu));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.download_dir, "/tmp/new-downloads");
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.editing.is_none()
    ));
}

#[test]
fn nudge_sync_sends_command_only_when_connected_and_logged_in() {
    let mut app = App::demo();
    // Demo (no worker): no-op.
    app.nudge_sync();

    let (handle, mut commands) = MatrixHandle::for_test();
    app.connect_for_test(handle);
    app.nudge_sync();
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::NudgeSync)));

    // Logged out: no-op.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.is_logged_out());
    app.nudge_sync();
    assert!(commands.try_recv().is_err());
}

#[test]
fn has_dismissible_overlay_tracks_overlays_and_excludes_idle_login() {
    let mut app = App::demo();
    assert!(!app.has_dismissible_overlay());

    // Help counts as dismissible.
    app.help_open = true;
    assert!(app.has_dismissible_overlay());
    app.help_open = false;
    assert!(!app.has_dismissible_overlay());

    // Toast modal counts as dismissible.
    app.open_modal(Modal::Toast(crate::modal::ToastPopup::new("hello")));
    assert!(app.has_dismissible_overlay());
    app.close_modal();
    assert!(!app.has_dismissible_overlay());

    // Idle login screen is not dismissible (Android Back leaves the tab normally).
    app.open_modal(Modal::Login(LoginForm::new(None)));
    assert!(!app.has_dismissible_overlay());

    // Reauth logout offer or in-flight login IS dismissible so Back cancels it.
    let target = crate::matrix::ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@me:example.org".into(),
        device_id: "DEVICE".into(),
        kind: crate::matrix::ReauthKind::Password,
        client_id: None,
    };
    app.open_modal(Modal::Login(LoginForm::reauth(target, String::new())));
    assert!(!app.has_dismissible_overlay());
    app.set_window_asks(Some(question::About::LogoutAtLogin));
    assert!(app.has_dismissible_overlay());

    let mut busy = LoginForm::new(None);
    busy.busy = Some("Signing in…".to_owned());
    app.open_modal(Modal::Login(busy));
    assert!(app.has_dismissible_overlay());

    // Composer completion popup counts as dismissible.
    app.modal = None;
    app.focus = Pane::Composer;
    app.complete.active = Some(crate::complete::Completion {
        kind: crate::complete::Kind::Command,
        range: 0..1,
        items: vec![],
        selected: 0,
    });
    assert!(app.has_dismissible_overlay());
}

/// The terminal asks the worker to see to the sync when its window comes back after
/// a while away (gently: a sync that answered within a long poll is left as it is),
/// and when the clocks say the machine slept or the app was stopped (the worker's
/// timers, its watchdog's too, stood still meanwhile); not for a short blur, a steady
/// clock, or a wall clock set back.
#[test]
fn the_terminal_sees_to_the_sync_after_time_away_and_after_a_sleep() {
    let (mut app, _terminal, mut commands) = connected();
    let count = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        let seen = drain(commands);
        let of = |name: &str| seen.iter().filter(|command| *command == name).count();
        (of("NudgeSyncAfterFocus"), of("NudgeSync"))
    };
    count(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.on_event(InputEvent::FocusGained);
    assert_eq!(count(&mut commands), (0, 0), "a short blur");
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(31));
    assert!(app.focus_lost_at.is_some());
    app.on_event(InputEvent::FocusGained);
    assert_eq!(count(&mut commands), (1, 0), "back after half a minute");

    let mono = Instant::now();
    let wall = crate::time::SystemTime::now();
    let ms = Duration::from_millis;
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + ms(250));
    assert_eq!(count(&mut commands), (0, 0), "a steady clock");
    // The machine slept ten minutes: the monotonic clock stood still.
    app.clock_tick(mono + ms(500), wall + Duration::from_secs(600));
    assert_eq!(count(&mut commands), (0, 1), "after a sleep");
    // The app was stopped for a minute: both clocks went on, no tick came.
    app.clock_tick(mono + ms(60_500), wall + Duration::from_secs(660));
    assert_eq!(count(&mut commands), (0, 1), "after a stop");
    // The wall clock was set back an hour.
    app.clock_tick(mono + ms(60_750), wall);
    assert_eq!(count(&mut commands), (0, 0), "a clock set back");
}

/// The browser has its own (page shown again, back online): neither the focus nor the
/// clocks nudge there, and the clocks are not even read. Logged out, nothing is sent.
#[test]
fn the_sync_is_left_alone_by_the_browser_a_logged_out_app_and_a_stopped_worker() {
    let (mut app, _terminal, mut commands) = connected();
    let ms = Duration::from_millis;
    app.set_platform(crate::platform::Platform::Browser);
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.on_tick();
    assert!(
        app.clock_seen.is_none(),
        "the browser reads no clock for this"
    );
    let (mono, wall) = (Instant::now(), crate::time::SystemTime::now());
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "the browser"
    );

    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "logged out"
    );

    let (mut app, _terminal, mut commands) = connected();
    app.worker_state = WorkerState::Stopped;
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "the worker stopped"
    );

    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::SessionRestarting);
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "the session starting again"
    );
}

#[test]
fn pause_and_resume_sync_send_commands_only_when_connected_and_logged_in() {
    let mut app = App::demo();
    app.pause_sync();
    app.resume_sync();

    let (handle, mut commands) = MatrixHandle::for_test();
    app.connect_for_test(handle);
    app.pause_sync();
    app.resume_sync();
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::PauseSync)));
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::ResumeSync)));

    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.is_logged_out());
    app.pause_sync();
    app.resume_sync();
    assert!(commands.try_recv().is_err());
}

#[test]
fn active_room_call_renders_sidebar_mark_timeline_banner_and_opens_link() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    let mut s = summary("!call:example.org", "Standup", RoomCategory::Room, 0);
    s.call_participants = 2;
    app.on_matrix(MatrixEvent::Rooms(vec![s]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!call:example.org".into(),
        generation: app.generation,
        messages: vec![Message {
            id: "m1".into(),
            sender: "alice".into(),
            body: "hello".into(),
            day: "Today".into(),
            time: "10:00".into(),
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}

    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(screen.contains("● call"), "{screen}");
    assert!(screen.contains("call in progress · 2 people"), "{screen}");
    assert!(screen.contains("Open call"), "{screen}");
    let baseline_page = app.timeline.page;

    // Clicking `Open call` sends OpenCallLink.
    let open_rect = app
        .hits
        .rect_of(HitId::Do(Action::OpenCall))
        .expect("Open call button hit");
    app.on_event(mouse(
        MouseEventKind::Down(MouseButton::Left),
        open_rect.x + 1,
        open_rect.y,
    ));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!call:example.org"
    ));

    // Pressing `V` in Timeline also triggers OpenCall.
    app.set_focus(Pane::Timeline);
    app.on_event(key(KeyCode::Char('V')));
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!call:example.org"
    ));

    // Verified matrix.to link emits OsRequest::Open; unsafe or error result shows safe toast.
    app.on_matrix(MatrixEvent::CallLink {
        room_id: "!call:example.org".into(),
        result: Ok("https://matrix.to/#/!call:example.org".into()),
    });
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::Open(
            "https://matrix.to/#/!call:example.org".to_owned()
        )]
    );
    app.on_matrix(MatrixEvent::CallLink {
        room_id: "!call:example.org".into(),
        result: Ok("javascript:alert(1)".into()),
    });
    assert!(app.take_os_requests().is_empty());
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Could not open call link")
    );

    // When the call ends, timeline viewport gains back the 1 banner row.
    let end_summary = summary("!call:example.org", "Standup", RoomCategory::Room, 0);
    app.on_matrix(MatrixEvent::Rooms(vec![end_summary]));
    redraw(&mut app, &mut terminal);
    let screen_after = screen_text(&terminal);
    assert!(!screen_after.contains("call in progress"));
    assert_eq!(app.timeline.page, baseline_page + 1);
}

#[test]
fn ringing_call_notice_banner_decline_and_cross_device_stop() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.notify_mode = crate::notify::NotifyMode::Terminal;
    app.window_focused = false;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    while commands.try_recv().is_ok() {}

    let ring = crate::matrix::RingingCall {
        room_id: "!b:example.org".into(),
        room_name: "Beta".into(),
        caller: "Bob".into(),
        event_id: "$ring1:example.org".into(),
    };
    app.on_matrix(MatrixEvent::CallRinging(ring));
    assert!(app.ringing_call.is_some());
    let palette = crate::palette::Palette::open(app.palette_context());
    assert!(palette.entries.iter().any(|e| {
        e.target == crate::palette::Target::Action(Action::OpenCall)
            && e.title == "Open call in browser"
            && e.enabled
    }));
    assert!(palette.entries.iter().any(|e| {
        e.target == crate::palette::Target::Action(Action::DeclineCall)
            && e.title == "Decline call"
            && e.enabled
    }));

    // Unfocused + notifications enabled + not DND -> emits OS/browser notice.
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].room_id, "!b:example.org");
    assert_eq!(notices[0].sender, "Bob");
    assert_eq!(notices[0].body, "Incoming call");

    // Open room is Alpha (`!a`), so cross-room ringing banner shows `in Beta`.
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(
        screen.contains("Incoming call from Bob in Beta"),
        "{screen}"
    );
    assert!(app.hits.rect_of(HitId::Do(Action::OpenCall)).is_some());
    let decline_rect = app
        .hits
        .rect_of(HitId::Do(Action::DeclineCall))
        .expect("Decline hit");

    // Clicking Decline clears ringing optimistically and sends MatrixCmd::DeclineCall.
    app.on_event(mouse(
        MouseEventKind::Down(MouseButton::Left),
        decline_rect.x + 1,
        decline_rect.y,
    ));
    assert!(app.ringing_call.is_none());
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::DeclineCall {
            ref room_id,
            ref event_id,
        }) if room_id == "!b:example.org" && event_id == "$ring1:example.org"
    ));
    app.on_matrix(MatrixEvent::CallDeclineResult {
        room_id: "!b:example.org".into(),
        event_id: "$ring1:example.org".into(),
        result: Ok(()),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Call declined")
    );

    // Focused window suppresses OS notice; CallStoppedRinging clears ringing from another device.
    app.window_focused = true;
    app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
        room_id: "!a:example.org".into(),
        room_name: "Alpha".into(),
        caller: "Carol".into(),
        event_id: "$ring2:example.org".into(),
    }));
    assert!(app.take_notices().0.is_empty());
    redraw(&mut app, &mut terminal);
    let same_room_screen = screen_text(&terminal);
    assert!(
        same_room_screen.contains("Incoming call from Carol"),
        "{same_room_screen}"
    );
    assert!(
        !same_room_screen.contains("Incoming call from Carol in Alpha"),
        "{same_room_screen}"
    );
    app.on_matrix(MatrixEvent::CallStoppedRinging {
        room_id: "!a:example.org".into(),
        event_id: "$ring2:example.org".into(),
    });
    assert!(app.ringing_call.is_none());

    // Focused with chat closed (room list on phone) shows a toast; OpenCall stops ringing.
    app.chat_closed = true;
    app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
        room_id: "!b:example.org".into(),
        room_name: "Beta".into(),
        caller: "Dave".into(),
        event_id: "$ring2b:example.org".into(),
    }));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Dave in Beta")
    );
    app.perform(Action::OpenCall);
    assert!(app.ringing_call.is_none());
    assert!(matches!(
        commands.try_recv(),
        Ok(MatrixCmd::OpenCallLink { ref room_id }) if room_id == "!b:example.org"
    ));
    app.chat_closed = false;

    // Logout / account reset also clears ringing_call.
    app.on_matrix(MatrixEvent::CallRinging(crate::matrix::RingingCall {
        room_id: "!a:example.org".into(),
        room_name: "Alpha".into(),
        caller: "Carol".into(),
        event_id: "$ring3:example.org".into(),
    }));
    assert!(app.ringing_call.is_some());
    app.reset_session();
    assert!(app.ringing_call.is_none());
}

#[test]
fn incoming_call_toast_fires_whenever_banner_is_hidden_and_wide_banner_renders_buttons() {
    let mk_ring = |id: &str| crate::matrix::RingingCall {
        room_id: "!b:example.org".into(),
        room_name: "Beta".into(),
        caller: "Bob".into(),
        event_id: id.into(),
    };
    let setup = || {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        app.notify_mode = crate::notify::NotifyMode::Terminal;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
            summary("!b:example.org", "Beta", RoomCategory::Room, 0),
        ]));
        while commands.try_recv().is_ok() {}
        app
    };

    // 1. One-pane sidebar focused -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 40, 24);
    app.set_focus(Pane::Sidebar);
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r1")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 2. Picture viewer open -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.set_focus(Pane::Timeline);
    app.images.open_viewer(&crate::model::ImageInfo {
        key: crate::model::DEMO_IMAGE.into(),
        source: crate::model::ImageSource::Demo,
        name: "pic.png".into(),
        caption: None,
        dimensions: Some((100, 100)),
        size: Some(10),
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r2")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 3. Help overlay open -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.set_focus(Pane::Timeline);
    app.help_open = true;
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r3")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 4. Modal open -> toast shown.
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.set_focus(Pane::Timeline);
    app.perform(Action::OpenPalette);
    assert!(app.modal.is_some());
    assert!(!app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r4")));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );

    // 5. Wide visible timeline -> banner drawn with Open call & Decline, no toast.
    let mut app = setup();
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    redraw(&mut app, &mut terminal);
    assert!(app.chat_in_sight());
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r5")));
    assert!(app.toast.is_none());
    redraw(&mut app, &mut terminal);
    let screen = screen_text(&terminal);
    assert!(
        screen.contains("Incoming call from Bob in Beta"),
        "{screen}"
    );
    assert!(screen.contains(" Open call "), "{screen}");
    assert!(screen.contains(" Decline "), "{screen}");

    // 6. Unfocused -> OS notice emitted (and toast fires too when banner is hidden).
    let mut app = setup();
    app.screen = Rect::new(0, 0, 120, 30);
    app.window_focused = false;
    app.help_open = true;
    app.on_matrix(MatrixEvent::CallRinging(mk_ring("$r6")));
    let (notices, ..) = app.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, "Incoming call");
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Incoming call from Bob in Beta")
    );
}

#[test]
fn narrow_phone_call_banners_keep_buttons_clickable_and_viewport_aligned() {
    for width in [36u16, 40u16] {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_focus(Pane::Composer);
        app.rooms[0].call_participants = 2;

        let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
        redraw(&mut app, &mut terminal);
        let active_screen = screen_text(&terminal);
        assert!(
            active_screen.contains("Open call"),
            "width={width}: {active_screen}"
        );
        let open_rect = app
            .hits
            .rect_of(HitId::Do(Action::OpenCall))
            .expect("Open call clickable on phone");
        assert!(open_rect.width >= 9, "{open_rect:?}");

        app.ringing_call = Some(crate::matrix::RingingCall {
            room_id: "!other:example.org".into(),
            room_name: "Very Long Room Name".into(),
            caller: "Alice Longname".into(),
            event_id: "$ev:example.org".into(),
        });
        redraw(&mut app, &mut terminal);
        let ring_screen = screen_text(&terminal);
        assert!(
            ring_screen.contains("Open call"),
            "width={width}: {ring_screen}"
        );
        assert!(
            ring_screen.contains("Decline"),
            "width={width}: {ring_screen}"
        );
        let ring_open = app
            .hits
            .rect_of(HitId::Do(Action::OpenCall))
            .expect("Open call clickable when ringing on phone");
        let ring_decline = app
            .hits
            .rect_of(HitId::Do(Action::DeclineCall))
            .expect("Decline clickable when ringing on phone");
        assert!(ring_open.right() <= width, "{ring_open:?}");
        assert!(ring_decline.right() <= width, "{ring_decline:?}");
        assert_eq!(app.timeline.scroll, 0);
        let banner_y = ring_open.y;
        app.on_event(mouse(MouseEventKind::ScrollUp, 4, banner_y + 2));
        assert!(app.timeline.scroll > 0);
    }
}

#[test]
fn previous_room_tracks_history_skips_left_reopens_closed_and_redacts_debug() {
    let mut app = App::demo();
    app.rooms = vec![
        Room::new("!alpha:example.org", "Alpha", RoomKind::Room),
        Room::new("!beta:example.org", "Beta", RoomKind::Room),
        Room::new("!gamma:example.org", "Gamma", RoomKind::Room),
    ];
    app.active = 0;

    // No previous room yet -> plain toast.
    app.perform(Action::LastRoom);
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("No previous room")
    );
    assert_eq!(app.open_index(), Some(0));

    // A -> B -> LastRoom -> A -> LastRoom -> B.
    app.show_room(1);
    assert_eq!(app.open_index(), Some(1));
    app.perform(Action::LastRoom);
    assert_eq!(app.open_index(), Some(0));
    // Also via Alt-P keybinding.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::ALT,
    )));
    assert_eq!(app.open_index(), Some(1));

    // Debug redacts all room IDs in history.
    let dbg = format!("{app:?}");
    assert!(dbg.contains("room_history: 2"), "{dbg}");
    assert!(!dbg.contains("!alpha:example.org"), "{dbg}");
    assert!(!dbg.contains("!beta:example.org"), "{dbg}");

    // A -> B -> C, then B removed (left) -> LastRoom skips B and opens A.
    app.show_room(2);
    assert_eq!(app.open_index(), Some(2));
    app.rooms.remove(1);
    // `active` shifted from 2 to 1 after removing index 1.
    app.active = 1;
    app.perform(Action::LastRoom);
    assert_eq!(
        app.room().map(|r| r.id.as_str()),
        Some("!alpha:example.org")
    );

    // close_chat -> LastRoom reopens the closed room.
    app.perform(Action::CloseChat);
    assert!(app.chat_closed);
    assert_eq!(app.open_index(), None);
    app.perform(Action::LastRoom);
    assert!(!app.chat_closed);
    assert_eq!(
        app.room().map(|r| r.id.as_str()),
        Some("!alpha:example.org")
    );

    // reset_session clears room history.
    app.reset_session();
    assert!(app.room_history.is_empty());
    assert_eq!(app.last_room_index(), None);
}

#[test]
fn previous_room_bounded_at_32_and_palette_reflects_has_last_room() {
    let mut app = App::demo();
    assert!(!app.palette_context().has_last_room);
    for i in 0..40 {
        app.record_room_history(format!("!r{i}:example.org"));
    }
    assert_eq!(app.room_history.len(), 32);
    assert_eq!(
        app.room_history.first().map(String::as_str),
        Some("!r8:example.org")
    );
    assert_eq!(
        app.room_history.last().map(String::as_str),
        Some("!r39:example.org")
    );

    // Palette entry disabled when no previous room, enabled once one exists.
    let pal_none = crate::palette::Palette::open(app.palette_context());
    let entry_none = pal_none
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::LastRoom))
        .expect("LastRoom in palette");
    assert!(!entry_none.enabled);

    app.show_room(1);
    let pal_some = crate::palette::Palette::open(app.palette_context());
    let entry_some = pal_some
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::LastRoom))
        .expect("LastRoom in palette");
    assert!(entry_some.enabled);
    assert_eq!(entry_some.hint.as_deref(), Some("Alt-P"));
}

#[test]
fn browser_evicts_inactive_room_messages_beyond_lru_cap() {
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.platform = crate::platform::Platform::Browser;
    let msg = |i: usize| {
        vec![Message {
            id: format!("m{i}"),
            sender: "alice".to_owned(),
            body: format!("msg {i}"),
            ..Message::default()
        }]
    };
    app.rooms = (0..6)
        .map(|i| {
            Room::new(
                &format!("!r{i}:example.org"),
                &format!("R{i}"),
                RoomKind::Room,
            )
        })
        .collect();
    app.active = 0;
    app.rooms[0].messages = msg(0);

    // Visit 0 -> 1 -> 2 -> 3 -> 4 -> 5 sequentially, populating each room's timeline
    // as it opens (matching real `MatrixEvent::Timeline` delivery).
    for idx in 1..6 {
        app.open_room(idx);
        app.rooms[idx].messages = msg(idx);
        if idx == 1 {
            // Give room 1 an active in-flight upload so it must be spared while sending.
            app.rooms[1].messages.push(Message {
                id: "u1".to_owned(),
                sender: "me".to_owned(),
                state: SendState::Sending,
                upload: Some((50, 100)),
                ..Message::default()
            });
        }
    }

    // Open room (5) + two most recent (4, 3) stay populated; room 1 drops regular
    // messages and keeps ONLY its active upload message (`H3-5`); rooms 0 and 2 were
    // evicted and shrunk to capacity 0.
    assert!(app.rooms[0].messages.is_empty());
    assert_eq!(app.rooms[0].messages.capacity(), 0);
    assert_eq!(
        app.rooms[1]
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1"]
    );
    assert!(app.rooms[2].messages.is_empty());
    assert_eq!(app.rooms[2].messages.capacity(), 0);
    assert!(!app.rooms[3].messages.is_empty());
    assert!(!app.rooms[4].messages.is_empty());
    assert!(!app.rooms[5].messages.is_empty());

    // `close_chat` runs eviction too (leaving 3 most recent in history populated).
    app.rooms[0].messages = msg(0);
    app.close_chat();
    assert!(app.rooms[0].messages.is_empty());
    assert!(!app.rooms[5].messages.is_empty());
    assert!(!app.rooms[4].messages.is_empty());
    assert!(!app.rooms[3].messages.is_empty());

    // Jumping to another room via `switch_room_state` also evicts past the cap.
    app.switch_room_state(0, true);
    app.rooms[0].messages = msg(0);
    // Active is 0, history tail is 5, 4, 3 -> keep {0, 5, 4}; room 3 gets evicted.
    assert!(!app.rooms[0].messages.is_empty());
    assert!(!app.rooms[5].messages.is_empty());
    assert!(!app.rooms[4].messages.is_empty());
    assert!(app.rooms[3].messages.is_empty());

    // Native terminals do NOT evict inactive room messages (`H3-6`).
    let mut native = App::demo();
    let (nh, _nc) = MatrixHandle::for_test();
    native.matrix = Some(nh);
    native.platform = crate::platform::Platform::Terminal;
    native.rooms = (0..8)
        .map(|i| {
            Room::new(
                &format!("!n{i}:example.org"),
                &format!("N{i}"),
                RoomKind::Room,
            )
        })
        .collect();
    native.active = 0;
    native.rooms[0].messages = msg(0);
    for idx in 1..8 {
        native.open_room(idx);
        native.rooms[idx].messages = msg(idx);
    }
    for (idx, room) in native.rooms.iter().enumerate() {
        assert!(
            !room.messages.is_empty(),
            "terminal should retain cached room {idx}"
        );
    }

    // Demo mode (`matrix.is_none()`) never evicts inactive rooms.
    let mut demo = App::demo();
    demo.platform = crate::platform::Platform::Browser;
    let initial_non_empty: Vec<bool> = demo.rooms.iter().map(|r| !r.messages.is_empty()).collect();
    for idx in 0..demo.rooms.len() {
        demo.open_room(idx);
    }
    let after_non_empty: Vec<bool> = demo.rooms.iter().map(|r| !r.messages.is_empty()).collect();
    assert_eq!(initial_non_empty, after_non_empty);
}

#[test]
fn jump_to_date_action_and_date_event_handling() {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        RoomSummary {
            id: "!a:example.org".into(),
            name: "Alpha".into(),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        },
        RoomSummary {
            id: "!inv:example.org".into(),
            name: "Invite".into(),
            category: crate::matrix::RoomCategory::Invite,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        },
    ]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:example.org".into(),
        generation: app.generation,
        messages: vec![Message {
            id: "m1".into(),
            item: Some(ItemRef::Event("$ev1:example.org".into())),
            sender: "Alice".into(),
            body: "hello".into(),
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    while commands.try_recv().is_ok() {}

    // Refuses while editing.
    app.compose_mode = ComposeMode::Edit(0);
    app.perform(Action::JumpToDate);
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Finish or cancel the edit first")
    );
    app.compose_mode = ComposeMode::Normal;

    // Refuses in an invite room (not joined).
    app.show_room(1);
    app.perform(Action::JumpToDate);
    assert_ne!(app.composer.text(), "/goto ");
    app.show_room(0);
    while commands.try_recv().is_ok() {}

    // Stashes non-empty non-slash draft + marks, sets `/goto `, Esc restores draft + marks.
    app.composer.set_text("hello Bob");
    app.complete.marks =
        vec![crate::complete::MentionMark::user("Bob", "@bob:example.org").with_at(Some(6))];
    app.set_focus(Pane::Timeline);
    app.perform(Action::JumpToDate);
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.composer.text(), "/goto ");
    assert!(app.complete.marks.is_empty());

    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "hello Bob");
    assert_eq!(app.complete.marks.len(), 1);

    // Palette lists JumpToDate even unbound.
    let pal = crate::palette::Palette::open(app.palette_context());
    let jump_entry = pal
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::JumpToDate))
        .expect("JumpToDate in palette");
    assert!(jump_entry.enabled);
    assert_eq!(jump_entry.title, "Jump to date");
    assert_eq!(jump_entry.hint, None);

    // Submit `/goto 2024-01-15`: sends EventByTimestamp, clears composer, restores draft.
    app.perform(Action::JumpToDate);
    app.composer.set_text("/goto 2024-01-15");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "hello Bob");
    assert_eq!(app.complete.marks.len(), 1);
    let (req_id, sent_room) = match commands.try_recv() {
        Ok(MatrixCmd::EventByTimestamp {
            request, room_id, ..
        }) => (request, room_id),
        other => panic!("expected EventByTimestamp, got {other:?}"),
    };
    assert_eq!(sent_room, "!a:example.org");
    assert!(format!("{app:?}").contains("pending_date_jump: true"));

    // Stale request is ignored.
    app.on_matrix(MatrixEvent::DateEvent {
        request: req_id + 99,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::NotFound),
    });
    assert!(app.pending_date_jump.is_some());

    // Ok(event_id) jumps to the event (selects loaded event or sends OpenEvent).
    app.on_matrix(MatrixEvent::DateEvent {
        request: req_id,
        room_id: "!a:example.org".into(),
        result: Ok("$ev1:example.org".into()),
    });
    assert!(app.pending_date_jump.is_none());
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(0));

    // NotFound, Unsupported, and Failed toasts.
    app.pending_date_jump = Some((500, "!a:example.org".into()));
    app.on_matrix(MatrixEvent::DateEvent {
        request: 500,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::NotFound),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("No messages on or after that date")
    );

    app.pending_date_jump = Some((502, "!a:example.org".into()));
    app.on_matrix(MatrixEvent::DateEvent {
        request: 502,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::Unsupported),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Homeserver does not support jumping that far back by date")
    );

    app.pending_date_jump = Some((501, "!a:example.org".into()));
    app.on_matrix(MatrixEvent::DateEvent {
        request: 501,
        room_id: "!a:example.org".into(),
        result: Err(crate::matrix::DateJumpError::Failed),
    });
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Could not look up that date")
    );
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

/// A4-4: When the worker restarts a session (emitting `Error` then a second
/// `LoggedIn` + `Rooms`), `App` clears all in-flight request guards and modal busy
/// flags, preserves composer drafts and open rooms, emits a fresh `OpenRoom` with a
/// bumped generation, and re-issues active modal watches (`Manage`, `Devices`,
/// `Keywords`, `Identity`).
#[test]
fn session_restart_clears_in_flight_guards_reopens_room_and_reissues_watches() {
    let (handle, mut cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        test_probes(),
        Some(handle),
        ColorScheme::Dark,
    );

    let room_summary = |id: &str, encrypted: bool| crate::matrix::RoomSummary {
        id: id.to_owned(),
        name: "Room A".to_owned(),
        category: crate::matrix::RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted,
        call_participants: 0,
        lineage: Default::default(),
    };

    // Initial login and open encrypted room `!a:x`.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![room_summary("!a:x", true)]));
    app.identity_watch();
    let gen_before = app.generation;

    // Type an unsent draft and wedge every in-flight guard + open a busy RoomInfo modal.
    app.composer.set_text("unsent draft text");
    app.saving.insert("file-key".to_owned());
    app.timeline.loading_older = true;
    app.timeline.loading_newer = true;
    app.pending_jump = Some(crate::app::global_search::PendingJump {
        room_id: "!a:x".to_owned(),
        event_id: "$e1".to_owned(),
        thread_root: None,
        generation: 99,
    });
    app.devices.recovery_request = Some(7);
    app.verify.setting_up = true;
    app.open_archive();
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.archive_runs(), "archive guard should be armed");
    assert!(app.reload_loses().archive);
    // Switch modal to a busy RoomInfo for `!a:x`.
    let mut info = crate::manage::InfoPopup::new("!a:x", "Room A", RoomKind::Room);
    info.busy = Some("Saving…");
    app.open_modal(Modal::RoomInfo(Box::new(info)));
    while cmds.try_recv().is_ok() {}

    // Session error followed by second LoggedIn + Rooms.
    app.on_matrix(MatrixEvent::Error("temporary failure".to_owned()));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![room_summary("!a:x", true)]));

    // Every in-flight guard cleared, draft preserved.
    assert!(app.saving.is_empty());
    assert!(!app.timeline.loading_older);
    assert!(!app.timeline.loading_newer);
    assert!(app.pending_jump.is_none());
    assert!(!app.archive_runs());
    assert!(app.devices.recovery_request.is_none());
    assert!(!app.verify.setting_up);
    assert_eq!(app.composer.text(), "unsent draft text");
    assert!(app.generation > gen_before);
    match &app.modal {
        Some(Modal::RoomInfo(popup)) => assert!(popup.busy.is_none()),
        other => panic!("expected RoomInfo modal preserved without busy, got {other:?}"),
    }

    let mut emitted = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        emitted.push(cmd);
    }
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::OpenRoom { room_id, generation }
                if room_id == "!a:x" && *generation == app.generation
        )),
        "expected fresh OpenRoom for !a:x on restart: {emitted:?}"
    );
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::Manage(crate::matrix::ManageCmd::Info { room_id }) if room_id == "!a:x"
        )),
        "expected ManageCmd::Info watch re-issued on restart: {emitted:?}"
    );
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::Identity(crate::matrix::IdentityCmd::Watch(Some(w)))
                if w.room_id == "!a:x"
        )),
        "expected IdentityCmd::Watch re-issued on restart: {emitted:?}"
    );

    // Also verify Devices and Keywords modal watches re-issue on restart.
    app.open_modal(Modal::Sessions(Box::default()));
    while cmds.try_recv().is_ok() {}
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut dev_cmds = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        dev_cmds.push(cmd);
    }
    assert!(
        dev_cmds.iter().any(|c| matches!(
            c,
            MatrixCmd::Devices(crate::matrix::DevicesCmd::Watch(Some(_)))
        )),
        "expected DevicesCmd::Watch re-issued on restart: {dev_cmds:?}"
    );

    app.open_modal(Modal::Keywords(crate::keywords::KeywordsPopup::new(None)));
    while cmds.try_recv().is_ok() {}
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut kw_cmds = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        kw_cmds.push(cmd);
    }
    assert!(
        kw_cmds.iter().any(|c| matches!(
            c,
            MatrixCmd::Keywords(crate::matrix::KeywordsCmd::Watch(Some(_)))
        )),
        "expected KeywordsCmd::Watch re-issued on restart: {kw_cmds:?}"
    );
}
