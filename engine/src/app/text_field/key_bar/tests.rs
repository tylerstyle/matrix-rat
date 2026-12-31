use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::text_field::tests::cases::login;
use crate::app::text_field::tests::{Via, bar, edit, phone, sent};
use crate::complete::Member;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::keybar::BarKey;
use crate::matrix::MatrixCmd;
use crate::modal::{Modal, SettingKind, SettingsMenu};
use crate::model::Message;

/// The edits of a message sent since the last look; anything else sent is forgotten.
fn edits(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|command| matches!(command, MatrixCmd::Edit { .. }))
        .count()
}

/// In the message box the key bar's `↵` does what the phone keyboard's Enter does there
/// (Settings → Enter on phones): a line break at the caret by default, a send when the
/// setting says so. `Alt` then `↵` is a line break either way, and a keyboard's own
/// Enter still sends.
#[test]
fn the_bars_enter_in_the_message_box_follows_enter_on_phones() {
    use crate::config::PhoneEnter;
    use crate::keybar::LatchState;

    for via in [Via::Shell, Via::Click] {
        // New line (the default): a line break where the caret is, nothing sent.
        let (mut app, mut commands) = phone();
        assert!(!app.phone_enter_sends());
        edit(&mut app, "hello world", 5);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(
            (app.composer.text(), app.composer.cursor()),
            ("hello\n world", 6),
            "{via:?}"
        );
        assert_eq!(app.focus, Pane::Composer, "{via:?}");
        assert_eq!(sent(&mut commands), 0, "{via:?}");
        // Alt then ↵: a line break as well, and Alt is spent.
        bar(&mut app, BarKey::Alt, via);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(
            (app.composer.text(), app.composer.cursor()),
            ("hello\n\n world", 7),
            "{via:?}"
        );
        assert_eq!(app.key_bar_latch().alt, LatchState::Off, "{via:?}");
        assert_eq!(sent(&mut commands), 0, "{via:?}");
        // A keyboard's Enter is not the bar's: it sends, as ever.
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(sent(&mut commands), 1, "{via:?}");
        assert!(app.composer.is_empty(), "{via:?}");

        // Send: ↵ sends, and Alt then ↵ is still a line break.
        app.phone_enter = PhoneEnter::Send;
        edit(&mut app, "ab", 1);
        bar(&mut app, BarKey::Alt, via);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(app.composer.text(), "a\nb", "{via:?}");
        assert_eq!(sent(&mut commands), 0, "{via:?}");
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(sent(&mut commands), 1, "{via:?}");
        assert!(app.composer.is_empty(), "{via:?}");
        assert_eq!(app.focus, Pane::Composer, "{via:?}");
    }
}

/// `Ctrl` then `↵` is Ctrl-Enter, whatever "Enter on phones" says. Bound to Send here
/// as well as Enter, it sends where `↵` alone breaks the line; with the default keys it
/// is bound to nothing in the message box, and does nothing.
#[test]
fn ctrl_then_the_bars_enter_is_ctrl_enter() {
    use crate::keybar::LatchState;

    let config = crate::config::Config::parse(
        r#"
            [keys.composer]
            send = ["enter", "ctrl-enter"]
            "#,
    )
    .unwrap();
    for via in [Via::Shell, Via::Click] {
        let (mut app, mut commands) = phone();
        app.keymap = crate::keymap::Keymap::from_config(&config).0;
        edit(&mut app, "ab", 2);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(app.composer.text(), "ab\n", "{via:?}");
        assert_eq!(sent(&mut commands), 0, "{via:?}");
        bar(&mut app, BarKey::Ctrl, via);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(sent(&mut commands), 1, "{via:?}");
        assert!(app.composer.is_empty(), "{via:?}");
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Off, "{via:?}");

        let (mut app, mut commands) = phone();
        edit(&mut app, "ab", 2);
        bar(&mut app, BarKey::Ctrl, via);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(app.composer.text(), "ab", "{via:?}");
        assert_eq!(sent(&mut commands), 0, "{via:?}");
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Off, "{via:?}");
    }
}

/// With the completion open in the message box the key bar's `↵` takes the one chosen,
/// as Enter does, under either setting: nothing is sent and the line does not break.
#[test]
fn the_bars_enter_takes_the_completion_under_either_setting() {
    use crate::config::PhoneEnter;

    for phone_enter in PhoneEnter::ALL {
        for via in [Via::Shell, Via::Click] {
            let (mut app, mut commands) = phone();
            app.phone_enter = phone_enter;
            let room_id = app.rooms[0].id.clone();
            app.on_room_members(
                room_id,
                vec![Member {
                    user_id: "@alice:example.org".into(),
                    display_name: "Alice".into(),
                }],
                true,
            );
            edit(&mut app, "hi @Ali", 7);
            assert!(app.complete.active.is_some());
            bar(&mut app, BarKey::Enter, via);
            let case = format!("{phone_enter:?} {via:?}");
            assert!(app.complete.active.is_none(), "{case}");
            assert_eq!(app.composer.text(), "hi Alice ", "{case}");
            assert_eq!(sent(&mut commands), 0, "{case}");
        }
    }
}

/// Saving an edit is what Enter does while editing: the key bar's `↵` breaks the line
/// by default, and saves the edit when "Enter on phones" says send.
#[test]
fn the_bars_enter_saves_an_edit_only_when_enter_on_phones_sends() {
    use crate::app::ComposeMode;
    use crate::config::PhoneEnter;
    use crate::model::ItemRef;

    for via in [Via::Shell, Via::Click] {
        let (mut app, mut commands) = phone();
        let room = app.open_index().expect("a room is open");
        let own = app.rooms[room]
            .messages
            .iter()
            .rposition(Message::editable)
            .expect("a message of our own");
        app.rooms[room].messages[own].item = Some(ItemRef::Event("$own".into()));
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(own));
        edit(&mut app, "fixed", 5);
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(app.composer.text(), "fixed\n", "{via:?}");
        assert_eq!(app.compose_mode, ComposeMode::Edit(own), "{via:?}");
        assert_eq!(edits(&mut commands), 0, "{via:?}");
        app.phone_enter = PhoneEnter::Send;
        bar(&mut app, BarKey::Enter, via);
        assert_eq!(edits(&mut commands), 1, "{via:?}");
        assert_eq!(app.compose_mode, ComposeMode::Normal, "{via:?}");
    }
}

/// Everywhere else the key bar's `↵` is Enter, under either setting: a Settings row
/// changes (Enter on phones itself), the room list opens a room, a message gets a
/// reply, and a popup's one-line fields step on and log in.
#[test]
fn elsewhere_the_bars_enter_is_enter() {
    use crate::app::ComposeMode;
    use crate::config::PhoneEnter;
    use crate::modal::Setting;
    use crate::platform::Platform;

    for via in [Via::Shell, Via::Click] {
        let (mut app, _commands) = phone();
        app.modal = Some(Modal::Settings(SettingsMenu::select_on(
            Setting::PhoneEnter,
            false,
            Platform::Browser,
        )));
        bar(&mut app, BarKey::Enter, via);
        assert!(app.phone_enter_sends(), "{via:?}");
        bar(&mut app, BarKey::Enter, via);
        assert!(!app.phone_enter_sends(), "{via:?}");
        assert!(matches!(app.modal, Some(Modal::Settings(_))), "{via:?}");

        for phone_enter in PhoneEnter::ALL {
            let case = format!("{phone_enter:?} {via:?}");
            // The room list: the room under its cursor opens.
            let (mut app, mut commands) = phone();
            app.phone_enter = phone_enter;
            app.focus = Pane::Sidebar;
            edit(&mut app, "design", 6);
            let want = app.cursor_room().unwrap();
            assert_ne!(Some(want), app.open_index());
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.open_index(), Some(want), "{case}");
            assert_eq!(app.focus, Pane::Composer, "{case}");
            assert_eq!(sent(&mut commands), 0, "{case}");

            // A message: a reply to it, the draft kept.
            let (mut app, mut commands) = phone();
            app.phone_enter = phone_enter;
            app.composer.set_text("draft");
            app.perform(Action::SelectOlder);
            assert_eq!(app.focus, Pane::Timeline);
            let selected = app.timeline.selected.expect("a message selected");
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.compose_mode, ComposeMode::Reply(selected), "{case}");
            assert_eq!(app.composer.text(), "draft", "{case}");
            assert_eq!(sent(&mut commands), 0, "{case}");

            // A popup's one-line fields: on to the next one, and the last one logs in.
            let (mut app, mut commands) = phone();
            app.phone_enter = phone_enter;
            app.modal = Some(Modal::Login(login(0)));
            bar(&mut app, BarKey::Enter, via);
            assert_eq!(app.text_focus().unwrap().label(), "Username", "{case}");
            app.modal = Some(Modal::Login(login(2)));
            bar(&mut app, BarKey::Enter, via);
            assert!(
                matches!(&app.modal, Some(Modal::Login(form)) if form.busy.is_some()),
                "{case}"
            );
            let logins = std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|command| matches!(command, MatrixCmd::LoginPassword { .. }))
                .count();
            assert_eq!(logins, 1, "{case}");
        }
    }
}

/// A step of an arrow of the bar that is held, as the page makes it.
fn goes_on(app: &mut App, key: BarKey) -> Option<KeyEvent> {
    let event = app.repeat_bar_key(key)?;
    let InputEvent::Key(step) = event else {
        panic!("{key:?} is no key when it goes on");
    };
    app.on_event(event);
    Some(step)
}

/// It is a key that is held, as a keyboard has them. What counts once has no such steps.
#[test]
fn an_arrow_of_the_bar_goes_on_and_no_other_key_does() {
    let (mut app, mut commands) = phone();
    edit(&mut app, "hello", 5);
    bar(&mut app, BarKey::Left, Via::Shell);
    for left in (0..4).rev() {
        let step = goes_on(&mut app, BarKey::Left).unwrap();
        assert_eq!(step.kind, KeyEventKind::Repeat);
        assert_eq!(app.composer.cursor(), left);
    }
    // There is nothing before the first letter: it stays there.
    goes_on(&mut app, BarKey::Left);
    assert_eq!((app.composer.text(), app.composer.cursor()), ("hello", 0));
    for key in BarKey::FIXED
        .into_iter()
        .chain([BarKey::Paste, BarKey::Record])
    {
        let (mut app, _commands) = phone();
        let latch = app.key_bar_latch();
        let went_on = goes_on(&mut app, key).is_some();
        assert_eq!(went_on, key.is_arrow(), "{key:?}");
        assert_eq!(app.key_bar_latch(), latch, "{key:?}");
    }
    assert_eq!(sent(&mut commands), 0);
}

/// `Ctrl` or `Alt` that was tapped before is for the first step, one that is locked for all.
#[test]
fn a_tapped_modifier_is_for_the_first_step_of_a_held_arrow() {
    let (mut app, _commands) = phone();
    for (locked, later) in [(false, KeyModifiers::NONE), (true, KeyModifiers::CONTROL)] {
        if locked {
            app.long_press_bar_key(BarKey::Ctrl);
        } else {
            app.press_bar_key(BarKey::Ctrl);
        }
        let Some(InputEvent::Key(first)) = app.press_bar_key(BarKey::Left) else {
            panic!("an arrow is a key");
        };
        assert_eq!(first.modifiers, KeyModifiers::CONTROL);
        for _ in 0..3 {
            let step = goes_on(&mut app, BarKey::Left).unwrap();
            assert_eq!((step.code, step.modifiers), (KeyCode::Left, later));
        }
    }
}

/// An arrow with `Alt` may be bound to what opens a window, and there an arrow alone changes what
/// the first row sets.
#[test]
fn a_held_arrow_does_nothing_in_the_window_that_its_first_step_opened() {
    let config = "[keys.global]\nsettings = \"alt-right\"\n";
    let config = crate::config::Config::parse(config).unwrap();
    let (mut app, _commands) = phone();
    app.keymap = crate::keymap::Keymap::from_config(&config).0;
    bar(&mut app, BarKey::Alt, Via::Shell);
    bar(&mut app, BarKey::Right, Via::Shell);
    let row = |app: &App| match &app.modal {
        Some(Modal::Settings(menu)) => menu.current(),
        other => panic!("the settings are not open: {other:?}"),
    };
    assert_eq!(row(&app).kind(), SettingKind::Choice);
    let (theme, first) = (app.wanted_theme.clone(), row(&app));
    for _ in 0..5 {
        goes_on(&mut app, BarKey::Right);
    }
    assert_eq!((&app.wanted_theme, row(&app)), (&theme, first));
    // Another press is meant for it.
    app.after_a_pause();
    bar(&mut app, BarKey::Right, Via::Shell);
    assert_ne!(app.wanted_theme, theme);
}

/// The field went, and with it the keyboard under the bar: see `App::key_bar_rests`.
#[test]
fn a_held_arrow_stops_where_the_bar_rests() {
    let (mut app, _commands) = phone();
    edit(&mut app, "hello", 5);
    bar(&mut app, BarKey::Left, Via::Shell);
    assert!(goes_on(&mut app, BarKey::Left).is_some());
    app.field_taken = Some(crate::time::Instant::now());
    assert!(app.key_bar_rests());
    assert_eq!(goes_on(&mut app, BarKey::Left), None);
    assert_eq!(app.composer.cursor(), 3);
}
