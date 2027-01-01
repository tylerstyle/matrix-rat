//! What a swipe has put out of sight in a low window, and what brings it back: whatever the user does
//! but scroll is for the field or the button with the focus, or gives it to another one, and that one is
//! to be seen then ([`crate::scroll::controls`]).

use super::{Fixture, LOW, extra_sweep_fixtures, fixtures, open, popup_state, render};
use std::collections::BTreeMap;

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
use crate::modal::{Modal, PollFormPopup};
use crate::platform::Platform;
use crate::recovery::KEY_BUTTONS;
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
/// wrong with it.
#[test]
fn go_and_enter_bring_back_the_field_that_they_are_for() {
    let windows = [
        "extra: new create",
        "extra: new space",
        "extra: poll form many answers",
        "report form",
        "reason confirm",
        "login idle",
        "extra: login reauth password",
    ];
    let mut away = 0;
    for name in windows {
        let window = window(name);
        for size in LOW {
            for command in [ShellCommand::Submit, ShellCommand::Enter] {
                let mut app = open(&window, Platform::Browser, size);
                let state = popup_state(&app);
                swipe_to_end(&mut app, size, 1);
                away += usize::from(!field_is_seen(&app));
                app.on_event(InputEvent::Shell(command));
                let text = screen(&mut app, size);
                if popup_state(&app) == state && app.text_focus().is_some() {
                    assert!(
                        field_is_seen(&app),
                        "{name}, {command:?}, {size:?}:\n{text}"
                    );
                }
            }
        }
    }
    assert!(away > 20, "only {away} fields were out of sight");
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
        let submit = slots
            .iter()
            .position(|slot| *slot == crate::modal::PollFormSlot::Submit);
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

/// Nothing can be sent while there is no connection, and a row says so. That row comes from somewhere:
/// the button that was pressed is still there to be pressed once more. So is the one that copies.
#[test]
fn a_button_that_was_pressed_stays_in_sight() {
    let windows = [
        ("report form", HitId::ReportSubmit),
        ("reason confirm", HitId::ReasonConfirmBtn(true)),
        ("keys export", devices(Click::Confirm)),
        ("keys import", devices(Click::Confirm)),
        ("keys recovery key", devices(Click::CopyKey)),
    ];
    let sizes = [24, 36, 41, 100].map(|width| (7..18).map(move |height| (width, height)));
    let sizes: Vec<Size> = sizes.into_iter().flatten().collect();
    let mut gone = BTreeMap::new();
    for (name, button) in windows {
        let window = window(name);
        let mut pressed = 0;
        for platform in [Platform::Browser, Platform::Terminal] {
            for &size in &sizes {
                let mut app = open(&window, platform, size);
                app.is_demo = false;
                while !is_seen(&app, button) {
                    let before = screen(&mut app, size);
                    if swipe(&mut app, size, 1) == before {
                        break;
                    }
                }
                for _ in 0..2 {
                    if !is_seen(&app, button) {
                        // (Too low for a window, which has the whole screen then.)
                        break;
                    }
                    pressed += 1;
                    let text = tap(&mut app, size, button);
                    assert!(app.modal.is_some(), "{name}: it was sent");
                    if !is_seen(&app, button) {
                        let how = format!("{name}, {platform:?}, {size:?}:\n{text}");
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

/// With the keyboard gone there is room again: the window is the one that never was scrolled.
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
            for before in 7..12 {
                let small = (100, before);
                let mut app = open(&window, platform, small);
                let first = screen(&mut app, small);
                let scrolled = swipe_to_end(&mut app, small, 1);
                if scrolled == first {
                    continue;
                }
                low += 1;
                for after in [18, 24, 30] {
                    let large = (100, after);
                    let fresh = screen(&mut open(&window, platform, large), large);
                    let text = screen(&mut app, large);
                    assert_eq!(text, fresh, "{name}, {platform:?}, {before} to {after}");
                }
            }
        }
    }
    assert!(low > 5, "only {low} were scrolled");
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

/// A step of the wheel that changes nothing is taken for the end of the window.
#[test]
fn each_step_of_a_swipe_shows_something_else_until_the_end() {
    let mut wrong = Vec::new();
    let mut moved = 0;
    for name in ["keys recovery key", "keys recovery key saving"] {
        let window = window(name);
        for platform in [Platform::Browser, Platform::Terminal] {
            for width in [36, 41, 60, 80, 100] {
                for height in 7..18 {
                    let size = (width, height);
                    let mut app = open(&window, platform, size);
                    swipe_to_end(&mut app, size, -1);
                    let mut last = screen(&mut app, size);
                    let mut is_at_end = false;
                    for _ in 0..8 {
                        let now = swipe(&mut app, size, 1);
                        if now == last {
                            is_at_end = true;
                        } else if is_at_end {
                            wrong.push(format!("{name}, {platform:?}, {size:?}:\n{last}"));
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
