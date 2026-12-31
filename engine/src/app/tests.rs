use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::action::Action;
use crate::app::question::About;
use crate::config::Config;
use crate::format::Outgoing;
use crate::identity::Warning;
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::lineedit::LineEdit;
use crate::matrix::{MatrixEvent, RoomCategory, RoomSummary};
use crate::modal::{LoginForm, Setting, SettingsMenu};
use crate::model::{ItemRef, OWN_NAME, RoomKind};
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

pub(super) fn alt(c: char) -> InputEvent {
    key_mod(KeyCode::Char(c), KeyModifiers::ALT)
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

/// The guard time of the recovery key popup that opened by itself is over (rather
/// than waited for).
pub(super) fn arm_recovery(app: &mut App) {
    if let Some(Modal::Recovery(form)) = &mut app.modal {
        form.armed_at = Instant::now().checked_sub(crate::verify::GUARD);
    }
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
    // Something was not sent in a thread, and what is sent now waits.
    app.on_matrix(MatrixEvent::QueueWaits {
        room_id: "!hidden-room:private.example".into(),
        held_up: Some(crate::matrix::HeldUp::NotSent(Some(
            crate::matrix::NotSent {
                thread: Some("$launch-root".into()),
                item: ItemRef::Event("$launch".into()),
            },
        ))),
    });
    app.sends_wait.leads_to = Some(ItemRef::Event("$launch".into()));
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
