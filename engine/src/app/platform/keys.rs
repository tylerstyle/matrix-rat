//! Keys. The browser has uses of its own for many of them, so the app says of each whether it takes
//! it now ([`App::binds`]); one whose action the browser does not have is left to it. And the
//! editor for the key bindings does not name mpv there, as the page plays by itself.

use super::{key, render, rich_app};
use crate::action::{Action, Dir, Pane};
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::Context;
use crate::modal::{Modal, Setting};
use crate::platform::Platform;

#[test]
fn browser_on_key_omits_ctrl_c_quit_hint_and_does_not_swallow_popup_global_chords() {
    let ctrl = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));

    // --- Ctrl-C on empty draft: Quit hint on Terminal, silent on Browser ---
    let mut term = App::demo();
    term.set_platform(Platform::Terminal);
    term.on_event(ctrl('c'));
    assert_eq!(
        term.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Press Ctrl-Q to quit")
    );

    let mut web = App::demo();
    web.set_platform(Platform::Browser);
    web.on_event(ctrl('c'));
    assert!(
        web.toast.is_none(),
        "Ctrl-C on empty draft must not suggest quitting in Browser: {:?}",
        web.toast
    );
    // Ctrl-C still clears a non-empty draft on Browser.
    web.composer.set_text("hello");
    web.on_event(ctrl('c'));
    assert!(web.composer.is_empty());
    assert!(web.toast.is_none());

    // --- Popup-global Quit/Suspend chords behind a modal ---
    // Bind Quit to Ctrl-U (which clears a LineEdit query inside a modal) so we can
    // prove Terminal intercepts it globally while Browser lets the modal handle it.
    let mut term_modal = App::demo();
    term_modal.set_platform(Platform::Terminal);
    term_modal.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    );
    term_modal.perform(Action::OpenPalette);
    let Some(Modal::Palette(ref mut p)) = term_modal.modal else {
        panic!("palette did not open");
    };
    p.query.set("hello");
    term_modal.on_event(ctrl('u'));
    assert!(term_modal.should_quit());
    let Some(Modal::Palette(ref p)) = term_modal.modal else {
        panic!("palette closed unexpectedly");
    };
    assert_eq!(p.query.as_str(), "hello");

    let mut web_modal = App::demo();
    web_modal.set_platform(Platform::Browser);
    web_modal.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    );
    web_modal.perform(Action::OpenPalette);
    let Some(Modal::Palette(ref mut p)) = web_modal.modal else {
        panic!("palette did not open");
    };
    p.query.set("hello");
    web_modal.on_event(ctrl('u'));
    assert!(!web_modal.should_quit());
    let Some(Modal::Palette(ref p)) = web_modal.modal else {
        panic!("palette closed unexpectedly");
    };
    assert_eq!(
        p.query.as_str(),
        "",
        "Ctrl-U bound to Quit must reach the modal instead of being swallowed on Browser"
    );

    // Same for Suspend (Ctrl-Z default) behind a modal, and Quit behind Help.
    let mut term_susp = App::demo();
    term_susp.set_platform(Platform::Terminal);
    term_susp.perform(Action::OpenSettings);
    term_susp.on_event(ctrl('z'));
    assert!(term_susp.suspend_requested);

    let mut web_susp = App::demo();
    web_susp.set_platform(Platform::Browser);
    web_susp.keymap.apply_rebind(
        Context::Global,
        Action::Suspend,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    );
    web_susp.perform(Action::OpenPalette);
    let Some(Modal::Palette(ref mut p)) = web_susp.modal else {
        panic!("palette did not open");
    };
    p.query.set("keep");
    web_susp.on_event(ctrl('u'));
    assert!(!web_susp.suspend_requested);
    let Some(Modal::Palette(ref p)) = web_susp.modal else {
        panic!("palette closed unexpectedly");
    };
    assert_eq!(
        p.query.as_str(),
        "",
        "Ctrl-U bound to Suspend must reach the modal instead of being swallowed on Browser"
    );

    // Behind the help overlay: Quit bound to `Ctrl-Enter` (any Enter closes Help) quits on
    // Terminal, and falls through to close Help on Browser.
    let (code, mods) = (KeyCode::Enter, KeyModifiers::CONTROL);
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = App::demo();
        app.set_platform(platform);
        app.keymap
            .apply_rebind(Context::Global, Action::Quit, code, mods);
        app.help_open = true;
        app.on_event(InputEvent::Key(KeyEvent::new(code, mods)));
        assert_eq!(app.should_quit(), !platform.is_browser());
        assert_eq!(app.help_open, !platform.is_browser());
    }
}

#[test]
fn browser_binds_matches_available_actions_and_active_context() {
    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let alt = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    let plain = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);

    let mut term = rich_app(Platform::Terminal);
    let mut web = rich_app(Platform::Browser);
    let _ = render(&mut term, 100, 30);
    let _ = render(&mut web, 100, 30);

    // Default visible chords are bound on both platforms.
    for ev in [
        ctrl('p'),
        ctrl('f'),
        ctrl('k'),
        KeyEvent::new(KeyCode::Left, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Up, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
        plain(KeyCode::F(1)),
        plain(KeyCode::F(2)),
        plain(KeyCode::F(4)),
        alt('e'),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        plain(KeyCode::Char('a')),
        plain(KeyCode::Enter),
        plain(KeyCode::Tab),
        plain(KeyCode::Esc),
        plain(KeyCode::Up),
    ] {
        assert!(term.binds(ev), "expected Terminal to bind {ev:?}");
        assert!(web.binds(ev), "expected Browser to bind {ev:?}");
    }

    // Actions hidden on Browser (SearchEverywhere, Quit, Suspend, RecordVoice)
    // are bound on Terminal and left to the browser on Browser.
    for ev in [ctrl('g'), ctrl('q'), ctrl('z'), alt('m')] {
        assert!(term.binds(ev), "expected Terminal to bind {ev:?}");
        assert!(!web.binds(ev), "expected Browser not to bind {ev:?}");
    }

    // Unbound browser chords stay the browser's on both platforms.
    for ev in [
        ctrl('r'),
        ctrl('l'),
        ctrl('v'),
        ctrl('t'),
        KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('='), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('-'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('0'), KeyModifiers::CONTROL),
        plain(KeyCode::F(5)),
        plain(KeyCode::F(11)),
        plain(KeyCode::F(12)),
        plain(KeyCode::Insert),
        KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT),
        plain(KeyCode::PrintScreen),
        plain(KeyCode::Pause),
    ] {
        assert!(!term.binds(ev), "expected Terminal not to bind {ev:?}");
        assert!(!web.binds(ev), "expected Browser not to bind {ev:?}");
    }

    // Ctrl-C: empty draft shows the quit hint on Terminal (true), does nothing on
    // Browser (false); non-empty draft clears the draft on both (true).
    assert!(term.binds(ctrl('c')));
    assert!(!web.binds(ctrl('c')));
    web.composer.insert("hello");
    assert!(web.binds(ctrl('c')));
    web.composer.take();

    // Context sensitivity: line-editing chords apply in Composer/Sidebar, not Timeline.
    web.set_focus(Pane::Composer);
    assert!(web.binds(ctrl('a')));
    assert!(web.binds(ctrl('e')));
    assert!(web.binds(ctrl('w')));
    assert!(web.binds(alt('b')));
    assert!(web.binds(alt('f')));
    assert!(!web.binds(ctrl('u')));

    web.set_focus(Pane::Sidebar);
    assert!(web.binds(ctrl('u')));
    assert!(web.binds(ctrl('a')));

    web.set_focus(Pane::Timeline);
    assert!(!web.binds(ctrl('a')));
    assert!(!web.binds(ctrl('e')));
    assert!(!web.binds(ctrl('w')));
    assert!(!web.binds(ctrl('u')));

    // Modals: only their own chords, line-edit chords (when focused on text), and plain keys.
    web.perform(Action::OpenPalette);
    assert!(web.binds(ctrl('p')));
    assert!(web.binds(ctrl('n')));
    assert!(web.binds(alt('p')));
    assert!(web.binds(ctrl('u')));
    assert!(!web.binds(ctrl('f')));
    assert!(!web.binds(ctrl('g')));
    assert!(!web.binds(ctrl('r')));
    assert!(!web.binds(plain(KeyCode::F(5))));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    web.perform(Action::OpenSettings);
    assert!(web.binds(plain(KeyCode::F(2))));
    // Up in its list.
    assert!(web.binds(ctrl('p')));
    assert!(!web.binds(ctrl('g')));
    assert!(!web.binds(plain(KeyCode::F(5))));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    web.perform(Action::Search);
    assert!(matches!(web.modal, Some(Modal::Search(_))));
    assert!(web.binds(ctrl('f')));
    assert!(web.binds(ctrl('u')));
    // The palette and the settings take its place (not the browser's print dialog).
    assert!(web.binds(ctrl('p')));
    assert!(web.binds(plain(KeyCode::F(2))));
    assert!(!web.binds(ctrl('r')));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    // Keybinds capture mode accepts every key so the user can rebind to it.
    web.perform(Action::Setting(Setting::Keys));
    web.on_event(InputEvent::Key(plain(KeyCode::Enter)));
    assert!(web.is_keybinds_capturing());
    assert!(web.binds(plain(KeyCode::F(5))));
    assert!(web.binds(ctrl('r')));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    // Custom rebinds follow the same availability filter, including when a hidden action
    // shadows a composer line-editing chord (on_key matches the keymap before edit_composer).
    web.set_focus(Pane::Composer);
    web.keymap.apply_rebind(
        Context::Global,
        Action::OpenPalette,
        KeyCode::F(5),
        KeyModifiers::NONE,
    );
    assert!(web.binds(plain(KeyCode::F(5))));
    web.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::F(6),
        KeyModifiers::NONE,
    );
    assert!(!web.binds(plain(KeyCode::F(6))));
    web.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::Char('w'),
        KeyModifiers::CONTROL,
    );
    assert!(!web.binds(ctrl('w')));
    term.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::F(6),
        KeyModifiers::NONE,
    );
    assert!(term.binds(plain(KeyCode::F(6))));

    // Modal-specific chords: context menu toggle, keywords Ctrl-P/N.
    web.open_menu_by_key();
    assert!(matches!(web.modal, Some(Modal::Menu(_))));
    assert!(web.binds(plain(KeyCode::Menu)));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    web.perform(Action::Setting(Setting::Keywords));
    assert!(matches!(web.modal, Some(Modal::Keywords(_))));
    assert!(web.binds(ctrl('p')));
    assert!(web.binds(ctrl('n')));
    assert!(!web.binds(ctrl('r')));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));
}

#[test]
fn the_browsers_key_bindings_editor_names_no_mpv() {
    // The terminal's words name the player that pauses and seeks.
    let mut term = rich_app(Platform::Terminal);
    term.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(term_editor)) = &term.modal else {
        panic!("Terminal keybinds editor did not open");
    };
    assert!(
        term_editor
            .rows()
            .iter()
            .any(|row| row.description == "Pause or resume audio (mpv)"),
        "{:?}",
        term_editor.rows()
    );

    // The page plays itself: no row of the browser's list names mpv.
    let mut web = rich_app(Platform::Browser);
    web.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(editor)) = web.modal.as_mut() else {
        panic!("Browser keybinds editor did not open");
    };
    for row in editor.rows() {
        assert!(!row.description.contains("mpv"), "{row:?}");
    }
    let pause = editor
        .rows()
        .iter()
        .position(|row| row.action == Action::PauseAudio)
        .expect("pause is offered in the browser");
    assert_eq!(editor.rows()[pause].description, "Pause or resume audio");
    let back = editor
        .rows()
        .iter()
        .position(|row| row.action == Action::SeekAudio(Dir::Left))
        .expect("seeking is offered in the browser");
    editor.selected = pause;
    let (_, shown) = render(&mut web, 100, 40);
    assert!(!shown.contains("mpv"), "{shown}");

    // Asking for a key, and the word once it is bound.
    key(&mut web, KeyCode::Enter);
    let (_, shown) = render(&mut web, 100, 40);
    assert!(shown.contains("Press a key for"), "{shown}");
    assert!(!shown.contains("mpv"), "{shown}");
    key(&mut web, KeyCode::F(12));
    let Some(Modal::Keybinds(editor)) = web.modal.as_mut() else {
        panic!("the editor closed");
    };
    let (said, error) = editor.feedback.clone().expect("a word on the binding");
    assert!(!error, "{said}");
    assert!(said.ends_with(" to Pause or resume audio"), "{said}");

    // The key taken by another action: that one is named in the browser's words too.
    editor.selected = back;
    key(&mut web, KeyCode::Enter);
    key(&mut web, KeyCode::F(12));
    let Some(Modal::Keybinds(editor)) = &web.modal else {
        panic!("the editor closed");
    };
    assert!(
        matches!(
            editor.stage,
            crate::keymap::EditorStage::Conflict {
                displaced: Action::PauseAudio,
                ..
            }
        ),
        "{:?}",
        editor.stage
    );
    let (_, shown) = render(&mut web, 100, 40);
    assert!(
        shown.contains("is used by Pause or resume audio"),
        "{shown}"
    );
    assert!(!shown.contains("mpv"), "{shown}");
}
