//! What a swipe has put out of sight in a low window, and what brings it back: whatever the user does
//! but scroll is for the field or the button with the focus, or gives it to another one, and that one is
//! to be seen then ([`crate::scroll::controls`]).

use super::{Fixture, LOW, controls, extra_sweep_fixtures, fixtures, open, popup_state, render};
use std::collections::{BTreeMap, BTreeSet};

use ratatui::layout::Rect;

use crate::action::Action;
use crate::app::App;
use crate::devices::{Click, KeysStage};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton,
    MouseEvent, MouseEventKind, ShellCommand,
};
use crate::keybar::BarKey;
use crate::lineedit::LineEdit;
use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
use crate::modal::{Modal, PollFormPopup, PollFormSlot};
use crate::platform::Platform;
use crate::recovery::{KEY_BUTTONS, KEY_GUARD, SaveForm, ShownKey};
use crate::time::Instant;
use crate::ui::hit::HitId;

type Size = (u16, u16);

fn window(name: &str) -> Fixture {
    let mut all = fixtures().into_iter().chain(extra_sweep_fixtures());
    let found = all.find(|window| window.name == name);
    found.unwrap_or_else(|| panic!("no window {name:?}"))
}

/// What the screen shows now.
fn screen(app: &mut App, (width, height): Size) -> String {
    render(app, width, height).backend().to_string()
}

fn swipe(app: &mut App, (width, height): Size, lines: i16) -> String {
    let (column, row) = (width / 2, height / 3);
    app.on_event(InputEvent::Scroll { column, row, lines });
    screen(app, (width, height))
}

/// A corner of the window: nothing is there to be clicked. (The key bar comes after it.)
fn frame(app: &App) -> (u16, u16) {
    let is_it = |(_, id): &&(Rect, HitId)| *id == HitId::Overlay;
    let (window, _) = app.hits.entries().iter().find(is_it).expect("a window");
    (window.x, window.y)
}

/// To the last row of the window (`1`), or to its first (`-1`).
fn swipe_to_end(app: &mut App, size: Size, lines: i16) -> String {
    for _ in 0..40 {
        swipe(app, size, lines);
    }
    screen(app, size)
}

fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

fn key(app: &mut App, code: KeyCode, kind: KeyEventKind) {
    app.on_event(InputEvent::Key(KeyEvent {
        kind,
        ..KeyEvent::new(code, KeyModifiers::NONE)
    }));
}

fn is_seen(app: &App, id: HitId) -> bool {
    app.hits.rect_of(id).is_some()
}

/// A tap in the middle of it, and the frame after that.
fn tap(app: &mut App, size: Size, id: HitId) -> String {
    let place = app.hits.rect_of(id).unwrap_or_else(|| panic!("no {id:?}"));
    let at = (place.x + place.width / 2, place.y);
    app.clicks_apart();
    mouse(app, MouseEventKind::Down(MouseButton::Left), at);
    mouse(app, MouseEventKind::Up(MouseButton::Left), at);
    screen(app, size)
}

/// Whether the text field with the focus, of which there is one, has a row.
fn field_is_seen(app: &App) -> bool {
    assert!(app.text_focus().is_some(), "{}", popup_state(app));
    app.text_focus_rect().is_some()
}

const fn devices(click: Click) -> HitId {
    HitId::Do(Action::Devices(click))
}

/// In the terminal the key is saved into a file that is named first: that page has the same buttons at
/// other places, and its field is what one types into. The way back is the button that led there.
#[test]
fn the_name_of_the_file_is_in_sight_as_the_recovery_key_is_to_be_saved() {
    let key = window("keys recovery key");
    let (mut away, mut back) = (0, 0);
    let sizes = [36, 41, 60, 100].map(|width| (5..12).map(move |height| (width, height)));
    for size in sizes.into_iter().flatten() {
        for steps in 0..5 {
            let mut app = open(&key, Platform::Terminal, size);
            for _ in 0..steps {
                swipe(&mut app, size, 1);
            }
            if !is_seen(&app, devices(Click::SaveKey)) {
                continue;
            }
            away += usize::from(app.controls.is_away());
            let text = tap(&mut app, size, devices(Click::SaveKey));
            assert!(field_is_seen(&app), "{size:?}, {steps} steps:\n{text}");

            swipe_to_end(&mut app, size, 1);
            if !is_seen(&app, devices(Click::Cancel)) {
                continue;
            }
            back += usize::from(app.controls.is_away());
            let text = tap(&mut app, size, devices(Click::Cancel));
            let Some(Modal::Keys(popup)) = &app.modal else {
                panic!("the key is gone:\n{text}");
            };
            let KeysStage::Key(shown) = &popup.stage else {
                panic!("the key is gone:\n{text}");
            };
            assert!(shown.save.is_none());
            let button = devices(KEY_BUTTONS[shown.focus]);
            assert!(is_seen(&app, button), "{size:?}, {steps} steps:\n{text}");
        }
    }
    assert!(away > 0 && back > 0, "nothing was scrolled: {away}, {back}");
}

/// `Go` of a phone's keyboard, and the key bar's `↵`: both are for the field, which says then what is
/// wrong with it. In some windows the next field gets the focus, and in others it stays.
#[test]
fn go_and_enter_bring_back_the_field_that_they_are_for() {
    // (The key window would write a file.)
    let windows = fixtures().into_iter().chain(extra_sweep_fixtures());
    let windows = windows.filter(|window| !window.name.contains("keys "));
    let (mut wrong, mut stayed) = (Vec::new(), BTreeSet::new());
    for window in windows {
        for size in LOW {
            for command in [ShellCommand::Submit, ShellCommand::Enter] {
                let mut app = open(&window, Platform::Browser, size);
                let state = popup_state(&app);
                swipe_to_end(&mut app, size, 1);
                if app.modal.is_none() || app.text_focus().is_none() || field_is_seen(&app) {
                    continue;
                }
                let field = app.text_focus().map(|field| field.label());
                app.on_event(InputEvent::Shell(command));
                let text = screen(&mut app, size);
                if popup_state(&app) != state || app.text_focus().is_none() {
                    continue;
                }
                let name = window.name;
                if app.text_focus().map(|field| field.label()) == field {
                    stayed.insert(name);
                }
                if !field_is_seen(&app) {
                    wrong.push(format!("{name}, {command:?}, {size:?}:\n{text}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(stayed.len() > 1, "the focus stays only in {stayed:?}");
}

/// A key that is let go, `Shift` alone, the page's field that says where its caret is and what it has
/// already, a click on nothing: none of them is for the field, and the window does not jump.
#[test]
fn what_is_for_no_field_leaves_the_window_where_it_was_scrolled_to() {
    type Nothing = (&'static str, fn(&mut App, Size));
    let nothings: [Nothing; 9] = [
        ("a key let go", |app, _| {
            key(app, KeyCode::Char('a'), KeyEventKind::Release);
        }),
        ("Shift alone", |app, _| {
            let shift = KeyCode::Modifier(ModifierKeyCode::LeftShift);
            key(app, shift, KeyEventKind::Press);
        }),
        ("the caret, and the same text", |app, _| {
            let text = app.text_focus().unwrap().text().to_owned();
            app.on_event(InputEvent::Edit { text, cursor: 0 });
        }),
        ("the page's field has the focus", |app, _| {
            app.on_event(InputEvent::Shell(ShellCommand::FocusText));
        }),
        ("the window of the browser", |app, _| {
            app.on_event(InputEvent::FocusLost);
            app.on_event(InputEvent::FocusGained);
        }),
        ("a new size", |app, (width, height)| {
            app.on_event(InputEvent::Resize(width, height));
        }),
        ("a click on the frame", |app, _| {
            mouse(app, MouseEventKind::Down(MouseButton::Left), frame(app));
            mouse(app, MouseEventKind::Up(MouseButton::Left), frame(app));
        }),
        ("the other button of the mouse", |app, _| {
            mouse(app, MouseEventKind::Down(MouseButton::Right), frame(app));
        }),
        ("Ctrl of the key bar, for the next key", |app, _| {
            let key = app.hits.rect_of(HitId::KeyBar(BarKey::Ctrl)).unwrap();
            mouse(app, MouseEventKind::Down(MouseButton::Left), (key.x, key.y));
            mouse(app, MouseEventKind::Up(MouseButton::Left), (key.x, key.y));
        }),
    ];
    let size = (100, 8);
    for name in ["extra: new create", "extra: poll form many answers"] {
        let window = window(name);
        for &(what, nothing) in &nothings {
            let mut app = open(&window, Platform::Browser, size);
            let before = swipe_to_end(&mut app, size, 1);
            assert!(!field_is_seen(&app), "{before}");
            nothing(&mut app, size);
            let text = screen(&mut app, size);
            assert!(
                text == before,
                "{name}: {what}, {}\n{before}\n{text}\n{:?}",
                popup_state(&app),
                app.hits.entries()
            );
        }
        // (And one that does something is for it.)
        let mut app = open(&window, Platform::Browser, size);
        swipe_to_end(&mut app, size, 1);
        key(&mut app, KeyCode::Char('A'), KeyEventKind::Press);
        let text = screen(&mut app, size);
        assert!(field_is_seen(&app), "{text}");
    }
}

/// The button to start the poll is always there. What it says is wrong is the question, which had the
/// focus already: it is not enough that another one gets it. And so once more, with the same words.
#[test]
fn the_question_of_a_poll_comes_back_as_it_is_missing() {
    for size in LOW {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let mut form = PollFormPopup::create("!room:example.org".into(), "");
        form.answers = ["Sushi", "Tacos", "Pasta", "Salad", "Soup"]
            .map(LineEdit::from)
            .into();
        assert_eq!(form.focus, 0);
        let slots = form.slots();
        let submit = slots.iter().position(|slot| *slot == PollFormSlot::Submit);
        let submit = HitId::PollFormSlot(submit.unwrap());
        app.modal = Some(Modal::PollForm(form));
        screen(&mut app, size);
        for _ in 0..2 {
            let text = swipe_to_end(&mut app, size, 1);
            assert!(!field_is_seen(&app), "{size:?}:\n{text}");
            let text = tap(&mut app, size, submit);
            let Some(Modal::PollForm(form)) = &app.modal else {
                panic!("it was sent");
            };
            assert!(form.error.is_some());
            assert!(field_is_seen(&app), "{size:?}:\n{text}");
        }
    }
}

/// One × after the other can be pressed: the focus is elsewhere all the time, and stays out of sight.
#[test]
fn an_answer_that_is_taken_away_leaves_the_others_where_they_are() {
    let many = window("extra: poll form many answers");
    let size = (100, 8);
    let mut app = open(&many, Platform::Browser, size);
    swipe_to_end(&mut app, size, 1);
    // To the last answers, above the switches.
    let crosses = |app: &App| {
        let seen = (0..9).filter(|at| is_seen(app, HitId::PollFormRemove(*at)));
        seen.collect::<Vec<usize>>()
    };
    while crosses(&app).len() < 2 {
        swipe(&mut app, size, -1);
    }
    let seen = crosses(&app);
    for left in [&seen[..1], &[]] {
        assert!(!field_is_seen(&app));
        let text = tap(&mut app, size, HitId::PollFormRemove(seen[0]));
        assert!(!field_is_seen(&app), "{text}");
        assert!(app.controls.is_away());
        // The next one has come to where it was.
        assert_eq!(crosses(&app), left, "{text}");
    }
}

/// The same with the focus on an answer below the one that goes: it is at another place then, and nobody
/// has asked for it.
#[test]
fn an_answer_that_is_taken_away_above_the_focus_leaves_that_out_of_sight() {
    let many = window("extra: poll form many answers");
    let size = (100, 8);
    let mut app = open(&many, Platform::Browser, size);
    let last = |app: &App| match &app.modal {
        Some(Modal::PollForm(form)) => form.answers.len() - 1,
        other => panic!("no poll: {other:?}"),
    };
    let at = PollFormSlot::Answer(last(&app));
    if let Some(Modal::PollForm(form)) = &mut app.modal {
        let slots = form.slots();
        form.focus = slots.iter().position(|slot| *slot == at).expect("it");
    }
    screen(&mut app, size);
    assert!(field_is_seen(&app));
    let answer = app.text_focus().map(|field| field.text().to_owned());
    swipe_to_end(&mut app, size, -1);
    let mut gone = 0;
    while last(&app) > 3 {
        let cross = HitId::PollFormRemove(0);
        let was = app.hits.rect_of(cross).expect("its button");
        assert!(!field_is_seen(&app) && app.controls.is_away());
        let text = tap(&mut app, size, cross);
        gone += 1;
        let now = app.text_focus().map(|field| field.text().to_owned());
        assert_eq!(now, answer, "the focus is on another one");
        assert!(app.controls.is_away(), "{gone}:\n{text}");
        // The next one has come to where it was.
        assert_eq!(app.hits.rect_of(cross), Some(was), "{gone}:\n{text}");
    }
    assert!(gone > 1, "only {gone} went");
}

/// The page has a text field of its own over the window. Who taps on it wants to see what it is for.
#[test]
fn a_tap_on_the_pages_own_field_brings_back_what_it_stands_for() {
    for name in ["extra: new create", "extra: poll form many answers"] {
        for size in LOW {
            let mut app = open(&window(name), Platform::Browser, size);
            let before = swipe_to_end(&mut app, size, 1);
            if field_is_seen(&app) {
                continue;
            }
            app.take_dirty();
            app.field_tapped();
            assert!(app.take_dirty(), "{name}, {size:?}: nothing is drawn");
            let text = screen(&mut app, size);
            assert!(field_is_seen(&app), "{name}, {size:?}:\n{before}\n{text}");
        }
    }
}

fn shown_key(app: &mut App) -> &mut ShownKey {
    match &mut app.modal {
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Key(shown) => shown,
            other => panic!("the key is gone: {other:?}"),
        },
        other => panic!("the key is gone: {other:?}"),
    }
}

/// The key is shown this once. "I've saved it" does not count at first, nor without a connection, and a
/// click on it then is none: an Enter later on does what it would have done without that click.
#[test]
fn a_click_on_saved_that_does_not_count_makes_no_enter_close_the_recovery_key() {
    let (key_page, saved) = (window("keys recovery key"), devices(Click::KeySaved));
    let mut clicked = 0;
    for platform in [Platform::Browser, Platform::Terminal] {
        for size in LOW.into_iter().chain([(100, 40)]) {
            for (is_too_early, steps) in [(true, 0), (false, 0), (true, 3), (false, 3)] {
                let mut app = open(&key_page, platform, size);
                let now = Instant::now();
                let long_ago = now.checked_sub(KEY_GUARD).expect("a time before");
                shown_key(&mut app).shown_at = if is_too_early { now } else { long_ago };
                app.is_demo = is_too_early;
                for _ in 0..steps {
                    swipe(&mut app, size, 1);
                }
                let case = format!("{platform:?}, {size:?}, early: {is_too_early}, {steps}");
                if !is_seen(&app, saved) {
                    continue;
                }
                clicked += 1;
                let (focus, is_away) = (shown_key(&mut app).focus, app.controls.is_away());
                let text = tap(&mut app, size, saved);
                assert_eq!(shown_key(&mut app).focus, focus, "{case}");
                assert_eq!(app.controls.is_away(), is_away, "{case}");
                assert!(is_seen(&app, saved), "{case}:\n{text}");

                shown_key(&mut app).shown_at = long_ago;
                app.is_demo = true;
                key(&mut app, KeyCode::Enter, KeyEventKind::Press);
                shown_key(&mut app);
                // (With the focus there, Enter is the yes, as is another click.)
                app.clicks_apart();
                screen(&mut app, size);
                if is_seen(&app, saved) {
                    tap(&mut app, size, saved);
                    assert!(!app.recovery_key_shown(), "{case}");
                }
            }
        }
    }
    assert!(clicked > 10, "only {clicked} clicks");
}

/// A form about the keys: where its focus is, the number of its request, and what went wrong.
type KeysForm<'a> = (&'a mut usize, &'a mut Option<u64>, &'a mut Option<String>);

fn keys_form(app: &mut App) -> KeysForm<'_> {
    let Some(Modal::Keys(popup)) = &mut app.modal else {
        panic!("the window about the keys is open");
    };
    match &mut popup.stage {
        KeysStage::Export(form) => (&mut form.focus, &mut form.request, &mut form.error),
        KeysStage::Import(form) => (&mut form.focus, &mut form.request, &mut form.error),
        KeysStage::Key(shown) => {
            let save = shown.save.as_mut().expect("its page is open");
            (&mut save.focus, &mut save.request, &mut save.error)
        }
        _ => panic!("another page is open"),
    }
}

/// What was sent is on its way as the next click comes, and the window has not been drawn since: that
/// click is for nothing, and brings nothing back into sight.
#[test]
fn a_click_on_a_button_that_waits_moves_nothing() {
    let names = ["keys export", "keys import", "keys recovery key saving"];
    let sizes = [24, 41, 100].map(|width| (6..10).map(move |height| (width, height)));
    let sizes: Vec<Size> = sizes.into_iter().flatten().collect();
    let button = devices(Click::Confirm);
    for name in names {
        let mut clicked = 0;
        for &size in &sizes {
            let mut app = open(&window(name), Platform::Browser, size);
            let (focus, _, error) = keys_form(&mut app);
            *focus = 0;
            // (It takes rows, and leaves no window room for all.)
            *error = Some("There is no such file, or it cannot be read".to_owned());
            screen(&mut app, size);
            swipe_to_end(&mut app, size, 1);
            if !app.controls.is_away() || !is_seen(&app, button) {
                continue;
            }
            *keys_form(&mut app).1 = Some(1);
            let before = popup_state(&app);
            let place = app.hits.rect_of(button).expect("it was there just now");
            app.clicks_apart();
            mouse(
                &mut app,
                MouseEventKind::Down(MouseButton::Left),
                (place.x, place.y),
            );
            assert_eq!(popup_state(&app), before, "{name}, {size:?}");
            assert!(app.controls.is_away(), "{name}, {size:?}");
            assert!(app.has_refused(), "{name}, {size:?}");
            app.on_event(InputEvent::FocusGained);
            assert!(!app.has_refused(), "{name}, {size:?}");
            clicked += 1;
        }
        assert!(clicked > 0, "{name}: never with the field out of sight");
    }
}

/// While the file is being written nothing can be pressed: its name has the row, and no row is empty for
/// a button that is not there.
#[test]
fn the_name_of_the_file_stays_as_the_recovery_key_is_being_saved() {
    let saving = window("keys recovery key saving");
    let mut low = 0;
    let sizes = [36, 41, 60, 100].map(|width| (6..14).map(move |height| (width, height)));
    for size in sizes.into_iter().flatten() {
        for focus in 0..SaveForm::SLOTS {
            let mut app = open(&saving, Platform::Terminal, size);
            shown_key(&mut app).save.as_mut().expect("its page").focus = focus;
            let before = screen(&mut app, size);
            let save = shown_key(&mut app).save.as_mut();
            save.expect("its page").request = Some(1);
            let text = screen(&mut app, size);
            let has = |words: &str| text.contains(words);
            assert!(has("recovery-key.txt"), "{size:?}, {focus}:\n{text}");
            assert!(has("Saving…"), "{size:?}, {focus}:\n{text}");
            assert!(!is_seen(&app, devices(Click::Confirm)));
            low += usize::from(!before.contains("recovery-key.txt"));
        }
    }
    assert!(low > 5, "the name had no row before in {low} windows");
}

/// Swipes until this can be pressed: down, and then up again. (Not in a window too low to show it.)
fn bring(app: &mut App, size: Size, button: HitId) -> bool {
    for lines in [1, -1] {
        while !is_seen(app, button) {
            let before = screen(app, size);
            if swipe(app, size, lines) == before {
                break;
            }
        }
    }
    is_seen(app, button)
}

/// Nothing can be sent while there is no connection, and a row says so. That row comes from somewhere:
/// the button that was pressed is still there to be pressed once more, whatever had the focus. So is the
/// one that copies.
#[test]
fn a_button_that_was_pressed_stays_in_sight() {
    let windows = [
        ("report form", HitId::ReportSubmit),
        // (Both of what it has are in sight in every window.)
        ("reason confirm", HitId::ReasonConfirmBtn(true)),
        ("keys export", devices(Click::Confirm)),
        ("keys import", devices(Click::Confirm)),
        ("keys recovery key", devices(Click::CopyKey)),
        ("keys recovery key saving", devices(Click::Confirm)),
    ];
    let sizes = [24, 36, 41, 100].map(|width| (6..14).map(move |height| (width, height)));
    let sizes: Vec<Size> = sizes.into_iter().flatten().collect();
    let platforms = [Platform::Browser, Platform::Terminal];
    let mut gone = BTreeMap::new();
    for (name, button) in windows {
        let window = window(name);
        let mut pressed = 0;
        let starts = platforms.map(|platform| (0..3).map(move |tabs| (platform, tabs)));
        for (platform, tabs) in starts.into_iter().flatten() {
            for &size in &sizes {
                let mut app = open(&window, platform, size);
                app.is_demo = false;
                for _ in 0..tabs {
                    key(&mut app, KeyCode::Tab, KeyEventKind::Press);
                }
                screen(&mut app, size);
                for _ in 0..2 {
                    if !bring(&mut app, size, button) {
                        break;
                    }
                    pressed += 1;
                    let text = tap(&mut app, size, button);
                    assert!(app.modal.is_some(), "{name}: it was sent");
                    if !is_seen(&app, button) {
                        let how = format!("{name}, {platform:?}, {size:?}, {tabs}:\n{text}");
                        gone.entry(name).or_insert(how);
                    }
                }
            }
        }
        assert!(pressed > 80, "{name}: pressed only {pressed} times");
    }
    let (names, how): (Vec<_>, Vec<_>) = gone.into_iter().unzip();
    assert!(names.is_empty(), "{names:?}\n{}", how.join("\n"));
}

/// With the keyboard gone there is room again for all that the window has: it is the one that never was
/// scrolled, also where it is still too low for the gaps between its parts.
#[test]
fn a_login_that_was_scrolled_is_drawn_as_ever_once_all_of_it_has_room() {
    let mut low = 0;
    for name in [
        "extra: login reauth password",
        "extra: login reauth browser",
        "login idle",
        "extra: login error",
    ] {
        let window = window(name);
        for platform in [Platform::Browser, Platform::Terminal] {
            let all = controls(&open(&window, platform, (100, 40)), (100, 40));
            for before in 7..12 {
                let small = (100, before);
                let mut app = open(&window, platform, small);
                let first = screen(&mut app, small);
                let scrolled = swipe_to_end(&mut app, small, 1);
                if scrolled == first {
                    continue;
                }
                for after in before + 1..30 {
                    let size = (100, after);
                    let mut fresh = open(&window, platform, size);
                    let seen = controls(&fresh, size);
                    if all.iter().any(|control| !seen.contains(control)) {
                        continue;
                    }
                    low += 1;
                    let text = screen(&mut app, size);
                    let fresh = screen(&mut fresh, size);
                    assert!(
                        text == fresh,
                        "{name}, {platform:?}, {before} to {after}:\n{fresh}\n{text}"
                    );
                }
            }
        }
    }
    assert!(low > 50, "only {low} had room for everything again");
}

/// Whose session it is that has ended, and where, can be read before the password is typed, however low
/// the window is.
#[test]
fn a_login_that_is_asked_for_again_says_for_whom_in_every_window() {
    let window = window("extra: login reauth password");
    for platform in [Platform::Browser, Platform::Terminal] {
        for size in LOW {
            let mut app = open(&window, platform, size);
            let mut seen = screen(&mut app, size);
            for lines in [1, -1] {
                for _ in 0..8 {
                    seen.push_str(&swipe(&mut app, size, lines));
                }
            }
            // (A narrow window cuts them.)
            for words in ["https://exam", "@alice:exam"] {
                assert!(seen.contains(words), "{platform:?}, {size:?}: {words}");
            }
        }
    }
}

/// The window has the same name for the login and for the one that is asked for again. That one is a
/// window of its own all the same: it begins at its password.
#[test]
fn a_login_that_is_asked_for_again_is_not_scrolled_as_the_last_one_was() {
    let size = (100, 8);
    let mut app = open(&window("login idle"), Platform::Browser, size);
    swipe_to_end(&mut app, size, 1);
    assert!(app.controls.is_away());
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "Session expired. Sign in again.".into(),
    });
    let text = screen(&mut app, size);
    assert!(!app.controls.is_away());
    assert!(field_is_seen(&app), "{text}");
}

/// A step of the wheel that changes nothing is taken for the end of the window, on the way down and on
/// the way back.
#[test]
fn each_step_of_a_swipe_shows_something_else_until_the_end() {
    let mut wrong = Vec::new();
    let mut moved = 0;
    for name in ["keys recovery key", "keys recovery key saving"] {
        let window = window(name);
        for platform in [Platform::Browser, Platform::Terminal] {
            let sizes = [36, 41, 60, 80, 100].map(|width| (7..18).map(move |row| (width, row)));
            for size in sizes.into_iter().flatten() {
                let mut app = open(&window, platform, size);
                for lines in [1, -1] {
                    let mut last = swipe_to_end(&mut app, size, -lines);
                    let mut is_at_end = false;
                    for _ in 0..8 {
                        let now = swipe(&mut app, size, lines);
                        if now == last {
                            is_at_end = true;
                        } else if is_at_end {
                            wrong.push(format!("{name}, {platform:?}, {size:?}, {lines}:\n{last}"));
                            break;
                        } else {
                            moved += 1;
                        }
                        last = now;
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(moved > 20, "only {moved} steps");
}
