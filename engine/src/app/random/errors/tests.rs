use std::collections::BTreeSet;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::*;
use crate::app::NOT_CONNECTED;
use crate::app::inventory::{
    extra_sweep_fixtures, fixtures, popup_hits_slice, words_in_the_window,
};
use crate::app::random::{Broken, Rule, Run, window_name};
use crate::details::{EditHistoryState, SourceState};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{InfoRow, PERMISSIONS_NOT_YET, RoomSetting};
use crate::matrix::SyncStatus;
use crate::ui::hit::HitId;

/// A window that tells what went wrong: its name, how it is opened, and how that comes into it.
type Telling = (&'static str, fn(&mut App), fn(&mut App));

/// All windows that can tell of an error, some of them in more than one way.
fn telling() -> Vec<Telling> {
    let all = || fixtures().into_iter().chain(extra_sweep_fixtures());
    let opens = |name: &str| all().find(|it| it.name == name).unwrap().setup;
    let more: [Telling; 4] = [
        (
            "the picked levels cannot be saved",
            opens("extra: room info permissions"),
            |app| {
                assert!(pick_too_high(app));
                // What is wrong with the levels comes before what became of another setting.
                put(app);
            },
        ),
        (
            "the old key is left, while the new one is saved",
            opens("keys recovery key saving"),
            |app| {
                if let Some(Modal::Keys(popup)) = &mut app.modal
                    && let KeysStage::Key(shown) = &mut popup.stage
                {
                    shown.old_key_left = true;
                }
            },
        ),
        (
            "the emoji have no room",
            opens("extra: verify compare flow emoji"),
            |_| {},
        ),
        (
            "no key can be taken for what was pressed",
            opens("keybinds capture"),
            put,
        ),
    ];
    let fixtures = all().map(|it| (it.name, it.setup, put as fn(&mut App)));
    // And the pages of room info that tell of it in a place of their own.
    let pages = all().filter(|it| {
        let mut app = App::demo();
        (it.setup)(&mut app);
        put_on_page(&mut app)
    });
    let on_page: fn(&mut App) = |app| assert!(put_on_page(app));
    let pages = pages.map(|it| (it.name, it.setup, on_page));
    fixtures.chain(pages).chain(more).collect()
}

/// The windows that can tell of an error, by the names the rules have for them.
pub(in crate::app::random) fn windows() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (_, open, tell) in telling() {
        let mut app = App::demo();
        open(&mut app);
        tell(&mut app);
        if of(&app).is_some() {
            names.insert(window_name(&app));
        }
    }
    names
}

/// The windows that tell of no error: they show something, or let choose from what is there. (In a
/// conflict of keys something is asked, and what is being done has not gone wrong yet.) By their
/// names, in the order of the alphabet.
#[rustfmt::skip]
const WITHOUT: &[&str] = &[
    "CrashNote", "Details", "Doctor", "Emoji", "Gallery", "GlobalSearch", "Help", "Identities",
    "IgnoredUsers", "Keybinds Conflict", "Keys SetUp busy", "Keys Status", "Menu", "New Choose",
    "QuickReact", "Saved List", "Search", "Settings", "Stickers", "Toast", "no window",
];

/// Of a window that is on neither list nobody would ever notice that its errors are not seen: the
/// rule holds in it whatever it shows.
#[test]
fn every_window_can_tell_of_an_error_or_is_known_to_have_none() {
    let mut without = BTreeSet::new();
    for window in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        let mut app = App::demo();
        (window.setup)(&mut app);
        without.insert(window_name(&app));
    }
    for name in windows() {
        without.remove(&name);
    }
    let without: Vec<&str> = without.iter().map(String::as_str).collect();
    assert_eq!(
        without, WITHOUT,
        "a window that can have an error needs its lines in `of` and `put`, and a fixture in which \
         it can come; one that has none stands in `WITHOUT`"
    );
}

/// The windows of all fixtures that can tell of an error, drawn with one in it at these sizes: a
/// line for each window in which nothing is seen of it, with the lowest screen and the highest.
/// And how many windows that were.
fn hidden(
    phone: bool,
    widths: &[u16],
    heights: std::ops::RangeInclusive<u16>,
) -> (Vec<String>, usize) {
    let (mut wrong, mut count) = (Vec::new(), 0);
    for (name, open, tell) in telling() {
        // The first byte after the two for the kind is the size, which is set below.
        let kind = 4 | 8 | u8::from(phone);
        let mut run = Run::new(&[0, kind, 60, 18], &[]);
        run.draw();
        open(&mut run.app);
        tell(&mut run.app);
        if of(&run.app).is_none() {
            continue;
        }
        count += 1;
        let mut sizes = Vec::new();
        for height in heights.clone() {
            for &width in widths {
                (run.width, run.height) = (width, height);
                run.terminal.backend_mut().resize(width, height);
                run.app.set_key_bar(phone);
                run.app
                    .on_event(crate::input::InputEvent::Resize(width, height));
                // A window finds its place in the first frame, and has it in the second.
                run.draw();
                run.draw();
                if let Err(Broken {
                    rule: Rule::ErrorShown,
                    ..
                }) = run.rules()
                {
                    sizes.push((width, height));
                }
            }
        }
        if let (Some(first), Some(last)) = (sizes.first(), sizes.last()) {
            wrong.push(format!("{name}: {first:?} to {last:?}"));
        }
    }
    (wrong, count)
}

/// From the lowest screen on which a window opens at all, on a phone with the key bar below it.
#[test]
fn every_window_shows_the_beginning_of_what_went_wrong_on_a_low_screen() {
    let sizes = |phone: bool| {
        let widths: &[u16] = if phone { &[36, 41] } else { &[22, 41, 80, 100] };
        hidden(phone, widths, if phone { 8..=26 } else { 6..=18 })
    };
    let ((terminal, windows), (phone, _)) = std::thread::scope(|scope| {
        let phone = scope.spawn(|| sizes(true));
        (sizes(false), phone.join().unwrap())
    });
    assert!(windows > 40, "only {windows} windows had an error");
    let wrong = [("terminal", terminal), ("phone", phone)];
    let wrong = wrong
        .iter()
        .flat_map(|(on, them)| them.iter().map(move |it| format!("{on}: {it}")));
    let wrong: Vec<String> = wrong.collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// On a phone an error is seldom one line. Where a row next to it is blank, it goes on there.
#[test]
fn no_error_is_cut_next_to_a_blank_row() {
    let letters = |text: &str| text.split_whitespace().collect::<String>();
    let mut wrong = Vec::new();
    for (name, open, tell) in telling() {
        let mut app = App::demo();
        open(&mut app);
        tell(&mut app);
        for (width, height) in [(36, 24), (41, 12), (41, 24), (41, 40)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for _ in 0..2 {
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
            }
            let Some(error) = of(&app) else {
                continue;
            };
            let whole = letters(&error);
            let frame = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let row = |y| (frame.x + 1..frame.right() - 1).map(move |x| buffer[(x, y)].symbol());
            let rows: Vec<String> = (frame.y + 1..frame.bottom() - 1)
                .map(|y| row(y).collect())
                .collect();
            if letters(&rows.concat()).contains(&whole) {
                continue;
            }
            let begin: Vec<&str> = error.split(' ').take(2).collect();
            let first = rows.iter().position(|row| row.contains(&begin.join(" ")));
            let first = first.unwrap_or_else(|| panic!("{name}, {width}x{height}: {rows:#?}"));
            let more = rows[first..].iter().position(|row| row.contains('…'));
            let last = first + more.unwrap_or(0);
            let is_blank = |row: Option<&String>| row.is_some_and(|row| row.trim().is_empty());
            // (Nor is it cut without a sign of that.)
            if more.is_none()
                || is_blank(first.checked_sub(1).and_then(|at| rows.get(at)))
                || is_blank(rows.get(last + 1))
            {
                wrong.push(format!(
                    "{name}, {width}x{height}: {:?}",
                    &rows[first..=last]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// In a low window an error is cut, and says so, or it is scrolled to its end.
#[test]
fn an_error_that_is_cut_on_a_low_screen_says_that_it_goes_on() {
    let letters = |text: &str| text.split_whitespace().collect::<String>();
    let mut wrong = Vec::new();
    for (name, open, tell) in telling() {
        let mut app = App::demo();
        open(&mut app);
        tell(&mut app);
        for (width, height) in [(41, 6), (41, 8), (80, 6), (80, 8)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for _ in 0..2 {
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
            }
            let Some(error) = of(&app) else {
                continue;
            };
            let whole = letters(&error);
            let frame = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let text: String = frame
                .positions()
                .map(|at| buffer[at].symbol())
                .filter(|letter| *letter != "│")
                .collect();
            let text = letters(&text);
            let goes_on = |at| text.contains(&format!("{}…", &whole[..at]));
            if !text.contains(&whole) && !(3..whole.len()).any(goes_on) && !text.contains("scroll")
            {
                wrong.push(format!("{name}, {width}x{height}: {text}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_beginning_of_an_error_is_its_first_letters_or_a_word_that_goes_on() {
    // Broken over lines, cut in a narrow window, and short.
    for text in [
        "  The server said\n  that this is not",
        "The server…",
        "The…",
        "The server said that this is not allowed here, and as…",
    ] {
        assert!(begins_in(text, ERROR), "{text:?}");
    }
    assert!(begins_in("Name  \n Too long.", "Too long."));
    for text in [
        "",
        "…",
        "Th…",
        "server said that",
        "The",
        "The server allows",
    ] {
        assert!(!begins_in(text, ERROR), "{text:?}");
    }
    assert!(!begins_in("Too", "Too long."));
    let address = "https://example.org/a?b=c";
    assert!(begins_in("https://…", address));
    assert!(!begins_in("https:…", address));
    // Two strokes alone are no scheme.
    assert!(!begins_in("//…", "//server/share is not there."));
    // A word of one letter is found anywhere, so it takes three.
    for error in ["A problem with the server.", "I failed."] {
        let first = &error[..1];
        assert!(!begins_in(&format!("{first}…"), error));
        assert!(!begins_in(&format!("{first} {}…", &error[2..3]), error));
        assert!(begins_in(&format!("{first} {}…", &error[2..4]), error));
    }
    assert!(begins_in("No", "No"));
    assert!(!begins_in("N…", "No"));
    // The marks of a window that has more do not count, in either of the two.
    assert!(begins_in("│ The ser │▲\n│ver said… │▼", ERROR));
    assert!(begins_in("│ The server… ↕│", "The ↕ server │ is gone."));
}

/// While something is done or asked, that stands in the place of what went wrong before.
#[test]
fn no_error_is_expected_while_something_else_has_its_place() {
    let mut app = App::demo();
    let mut form = NewPopup::new(Stage::Create);
    form.error = Some("No\u{1b} connection.".into());
    form.busy = Some("Creating…");
    app.modal = Some(Modal::New(Box::new(form)));
    assert_eq!(of(&app), None);
    let Some(Modal::New(form)) = &mut app.modal else {
        unreachable!()
    };
    form.busy = None;
    // As it is drawn: without what a terminal would take for a command.
    assert_eq!(of(&app).as_deref(), Some("No connection."));

    // A file that was dropped on the window is looked for: "Looking…".
    let mut app = App::demo();
    app.set_async_fs_queries(true);
    let window = fixtures().into_iter().find(|it| it.name == "keys import");
    (window.unwrap().setup)(&mut app);
    put(&mut app);
    assert!(of(&app).is_some());
    app.on_event(crate::input::InputEvent::Paste("/home/me/keys.txt".into()));
    assert!(app.keys_fs_checking_import_drop());
    assert_eq!(of(&app), None);

    // Of an error that shows nothing, nothing can be seen.
    let mut form = NewPopup::new(Stage::Create);
    form.error = Some("\u{1b}\u{7} ".into());
    app.modal = Some(Modal::New(Box::new(form)));
    assert_eq!(of(&app), None);
}

/// Digits that are not taken, a password or a key that was not the right one, a verification that
/// ended: the rule asks for each, and not while the next try is under way.
#[test]
fn whatever_a_window_says_went_wrong_is_asked_for() {
    let told = |name: &str| {
        let (_, open, tell) = telling().into_iter().find(|it| it.0 == name).unwrap();
        let mut app = App::demo();
        open(&mut app);
        tell(&mut app);
        of(&app)
    };
    let mut wrong = Vec::new();
    for (name, says) in [
        ("login code digits", ERROR),
        ("login code ended", "Those were not the digits"),
        ("sessions grant digits", ERROR),
        ("sessions grant ended", "Those were not the digits"),
        ("keys set up recovery password", NOT_ACCEPTED),
        ("keys set up recovery", ERROR),
        ("keys catch messages", NOT_THE_KEY),
        ("keys catch messages offer", ERROR),
        ("keys recovery key", OLD_KEY_LEFT),
        ("keys recovery key saving", ERROR),
        (
            "the old key is left, while the new one is saved",
            OLD_KEY_LEFT,
        ),
        ("verify compare flow", ERROR),
        ("the emoji have no room", TOO_SMALL),
        ("keybinds browse", ERROR),
        ("no key can be taken for what was pressed", ERROR),
        ("threads", "Could not load"),
        (
            "the picked levels cannot be saved",
            "You cannot set a permission above",
        ),
    ] {
        let error = told(name).unwrap_or_default();
        if !error.starts_with(says) {
            wrong.push(format!("{name}: {error:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(told("keybinds conflict"), None);
    assert_eq!(told("keys set up recovery busy"), None);

    let mut digits = Digits::new();
    digits.error = Some(ERROR);
    assert!(of_digits(&digits).is_some());
    digits.sent = true;
    assert!(of_digits(&digits).is_none());
}

/// Who reads on in a low window moves the beginning out of sight. The next thing that goes wrong
/// has to be seen again.
#[test]
fn an_error_that_the_user_has_read_past_is_not_asked_for_and_the_next_one_is() {
    let mut run = at("extra: verify compare flow emoji", 41, 6);
    assert_eq!(of(&run.app).as_deref(), Some(TOO_SMALL));

    run.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    run.after().unwrap();
    // It holds also after what is no scrolling.
    run.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    run.after().unwrap();
    assert!(moved(&run.app));

    let flow = run.app.verify.flow.as_mut().unwrap();
    flow.stage = VerifyStage::Cancelled {
        reason: ERROR.to_owned(),
    };
    let broken = run.after().unwrap_err();
    assert_eq!(broken.rule, Rule::ErrorShown);
}

/// The same words once more are another error: they came by themselves, and nobody has read them.
#[test]
fn an_error_that_comes_anew_is_asked_for_though_it_says_the_same() {
    let mut run = at("extra: verify compare flow emoji", 41, 6);
    run.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    run.after().unwrap();
    assert!(moved(&run.app));
    assert!(run.read_on.is_some());

    let set = |run: &mut Run, stage| {
        let flow = run.app.verify.flow.as_mut().unwrap();
        std::mem::replace(&mut flow.stage, stage)
    };
    let compare = set(&mut run, VerifyStage::Waiting);
    run.after().unwrap();
    assert_eq!(of(&run.app), None);
    set(&mut run, compare);
    // (As in a window that forgot to begin at its first line.)
    let Some(Modal::Verify(popup)) = &mut run.app.modal else {
        unreachable!()
    };
    popup.scroll = 1;
    let broken = run.after().unwrap_err();
    assert_eq!(broken.rule, Rule::ErrorShown);
}

/// Where the words have no row, the title tells of it, and no key moves that.
#[test]
fn an_error_in_the_title_is_asked_for_whatever_was_pressed() {
    let mut run = at("extra: verify setup password", 22, 6);
    put(&mut run.app);
    run.after().unwrap();
    for code in [KeyCode::PageUp, KeyCode::PageDown] {
        run.key(KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
        run.after().unwrap();
        let Some(Modal::Verify(popup)) = &run.app.modal else {
            unreachable!()
        };
        assert_eq!(popup.page, 0);
        assert!(popup.most > 0);
        assert_eq!(run.read_on, None);
    }
}

/// Why a password was not taken is the last thing that the words say. Who goes up from there has
/// read it; when the next one is not taken either, it is asked for again.
#[test]
fn why_a_password_was_not_taken_is_asked_for_after_each_try() {
    let mut run = at("extra: verify setup password", 41, 8);
    for _ in 0..2 {
        put(&mut run.app);
        run.after().unwrap();
        assert!(words_at(&run.app).is_some_and(|first| first > 0));
        assert!(!moved(&run.app));
        run.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE))
            .unwrap();
        run.after().unwrap();
        assert!(moved(&run.app));
        assert!(run.read_on.is_some());
    }
}

/// Whoever went up in a low window has not read past anything in a high one.
#[test]
fn an_error_is_asked_for_again_where_all_the_words_have_room() {
    let mut run = at("extra: verify setup password", 41, 8);
    put(&mut run.app);
    run.after().unwrap();
    run.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE))
        .unwrap();
    run.after().unwrap();
    assert!(moved(&run.app));
    run.resize((41, 40));
    run.after().unwrap();
    let Some(Modal::Verify(popup)) = &run.app.modal else {
        unreachable!()
    };
    assert_eq!((popup.most, popup.at_the_end), (0, false));
    assert!(!moved(&run.app));
}

/// Of an error of nothing nothing is seen, and it has no row where another needs it.
#[test]
fn an_error_of_nothing_gives_its_row_to_the_old_key_that_is_left() {
    for height in 6..=18 {
        let mut run = at("keys recovery key saving", 41, height);
        let Some(Modal::Keys(popup)) = &mut run.app.modal else {
            unreachable!()
        };
        let KeysStage::Key(shown) = &mut popup.stage else {
            unreachable!()
        };
        shown.old_key_left = true;
        shown.save.as_mut().unwrap().error = Some("\u{1b} ".to_owned());
        assert_eq!(of(&run.app).as_deref(), Some(OLD_KEY_LEFT));
        run.after().unwrap();
    }
}

/// A run in an account, with this window of the inventory open at this size.
fn at(name: &str, width: u16, height: u16) -> Run<'static> {
    let all = || fixtures().into_iter().chain(extra_sweep_fixtures());
    let window = all().find(|it| it.name == name).unwrap();
    let mut run = Run::new(&[0, 4 | 8, (width - 20) as u8, (height - 6) as u8], &[]);
    (window.setup)(&mut run.app);
    run.after().unwrap();
    run
}

/// The window at 41 columns with this error in it, and what takes a click.
fn draw(name: &str, height: u16, error: Option<&str>) -> (String, Vec<(Rect, HitId)>) {
    let mut app = App::demo();
    let window = fixtures().into_iter().find(|it| it.name == name).unwrap();
    (window.setup)(&mut app);
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info.error = error.map(str::to_owned),
        Some(Modal::UserInfo(info)) => info.error = error.map(str::to_owned),
        Some(Modal::Keybinds(editor)) => {
            editor.feedback = error.map(|error| (error.to_owned(), true));
        }
        _ => unreachable!(),
    }
    let mut terminal = Terminal::new(TestBackend::new(41, height)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    (terminal.backend().to_string(), app.hits.entries().to_vec())
}

/// What became of a tap comes while the finger is still over the row: in the lowest window it stands
/// in the title, and no row moves. Where the title names somebody, it has a row.
#[test]
fn what_became_of_it_moves_no_row_in_the_lowest_window() {
    let error = Some("The server is not there.");
    for height in [6, 7] {
        for name in [
            "room info main",
            "user info idle",
            "room info role chooser",
            "keybinds browse",
            "keybinds capture",
        ] {
            let (before, places) = draw(name, height, None);
            let (after, places_after) = draw(name, height, error);
            assert!(after.contains("╭ The server is not there. ─"), "{after}");
            assert_eq!(places_after, places, "{name}: {before}{after}");
        }
        for name in ["room info ban prompt", "user info ban prompt"] {
            let (text, places) = draw(name, height, error);
            assert!(text.contains("info · "), "{text}");
            assert!(text.contains("│ The server is not there. "), "{text}");
            let is_field = |hit: &HitId| matches!(hit, HitId::Input(_));
            assert!(places.iter().any(|(_, hit)| is_field(hit)), "{text}");
        }
    }
}

/// While something is asked, the question is told, and nothing of what was before: not in the title
/// of the lowest window either.
#[test]
fn nothing_older_is_told_while_something_is_asked() {
    for name in ["room info confirm", "user info confirm"] {
        for height in 6..=10 {
            let (text, places) = draw(name, height, Some("The server is not there."));
            assert!(!text.contains("The server"), "{name}: {text}");
            let (before, places_before) = draw(name, height, None);
            assert_eq!(text, before, "{name}");
            assert_eq!(places, places_before, "{name}: {text}");
        }
    }
}

/// All windows in which it can stand that there is no connection. (The find bar has a test of its
/// own: on the narrowest screen it says less.)
fn not_connected() -> Vec<Telling> {
    let all = || fixtures().into_iter().chain(extra_sweep_fixtures());
    let opens = |name: &str| all().find(|it| it.name == name).unwrap().setup;
    let anywhere: fn(&mut App) = |app| say(app, NOT_CONNECTED);
    let on_page: fn(&mut App) = |app| {
        say_on_page(app, NOT_CONNECTED);
    };
    let both = all().flat_map(|it| [(it.name, it.setup, anywhere), (it.name, it.setup, on_page)]);
    let says = both.filter(|(_, open, tell)| {
        let mut app = App::demo();
        open(&mut app);
        tell(&mut app);
        of(&app).as_deref() == Some(NOT_CONNECTED)
    });
    // Those that say it in place of what they were to show.
    let more: [Telling; 5] = [
        ("details source", opens("details source"), |app| {
            let Some(Modal::Details(popup)) = &mut app.modal else {
                unreachable!()
            };
            popup.source = SourceState::Missing(NOT_CONNECTED.to_owned());
        }),
        ("details facts", opens("details facts"), |app| {
            let Some(Modal::Details(popup)) = &mut app.modal else {
                unreachable!()
            };
            popup.history = EditHistoryState::Failed(NOT_CONNECTED.to_owned());
        }),
        ("global search", opens("global search"), |app| {
            let Some(Modal::GlobalSearch(search)) = &mut app.modal else {
                unreachable!()
            };
            search.query.insert("cheese");
            search.note = Some(NOT_CONNECTED.to_owned());
        }),
        (
            "room info listed",
            opens("extra: room info populated"),
            |app| no_answer(app, RoomSetting::Directory),
        ),
        (
            "room info guests",
            opens("extra: room info populated"),
            |app| no_answer(app, RoomSetting::GuestAccess),
        ),
    ];
    says.chain(more).collect()
}

/// Every window that keeps why something in a room cannot be done yet, and every page of room info,
/// at every height: the connection went after that was told.
#[test]
fn without_a_connection_no_window_says_that_something_comes_in_a_moment() {
    let all = || fixtures().into_iter().chain(extra_sweep_fixtures());
    let anywhere: fn(&mut App) = |app| say(app, PERMISSIONS_NOT_YET);
    let on_page: fn(&mut App) = |app| {
        say_on_page(app, PERMISSIONS_NOT_YET);
    };
    let both = all().flat_map(|it| [(it.name, it.setup, anywhere), (it.name, it.setup, on_page)]);
    let (mut wrong, mut windows) = (Vec::new(), BTreeSet::new());
    for (name, open, tell) in both {
        let mut app = App::demo();
        open(&mut app);
        let keeps = match &app.modal {
            Some(Modal::RoomInfo(_) | Modal::UserInfo(_) | Modal::ReasonConfirm(_)) => true,
            Some(Modal::New(form)) => form.stage != Stage::Browse,
            _ => false,
        };
        tell(&mut app);
        if !keeps || of(&app).as_deref() != Some(PERMISSIONS_NOT_YET) {
            continue;
        }
        windows.insert(window_name(&app));
        for height in 6..=24 {
            let drawn = |app: &mut App, sync| {
                app.sync = Some(sync);
                let mut terminal = Terminal::new(TestBackend::new(41, height)).unwrap();
                // A window finds its place in the first frame, and has it in the second.
                for _ in 0..2 {
                    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
                }
                words_in_the_window(app, &terminal)
            };
            let before = drawn(&mut app, SyncStatus::Synced);
            let after = drawn(&mut app, SyncStatus::Offline);
            let told = |text: &str, why: &str| text.contains(why);
            // (Where the window has room for that much of it, it has it for the other, too.)
            let seen = told(&before, "Permissions have not");
            if told(&after, "have not arrived") || seen && !told(&after, "The server could not") {
                wrong.push(format!("{name}, {height} rows: {after}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(windows.len() > 15, "only {windows:?}");
}

/// The server could not be asked what the settings of a room show, and this one is highlighted.
fn no_answer(app: &mut App, setting: RoomSetting) {
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        unreachable!()
    };
    info.show_settings(true);
    info.listed.set(Err(NOT_CONNECTED.to_owned()));
    info.guests.set(Err(NOT_CONNECTED.to_owned()));
    info.select(InfoRow::Setting(setting));
}

/// From the lowest screen on, but for a few windows, in which it is cut below these heights. With
/// the key bar and without it.
#[test]
fn that_there_is_no_connection_is_whole_in_every_window_of_a_phone() {
    let letters = |text: &str| text.split_whitespace().collect::<String>();
    let mut wrong = Vec::new();
    let windows = not_connected();
    assert!(windows.len() > 40, "only {} windows", windows.len());
    let mut above_the_bar = 0;
    for (name, open, tell) in windows {
        for (width, bar) in [(36, false), (36, true), (41, false), (41, true)] {
            let mut app = App::demo();
            open(&mut app);
            tell(&mut app);
            app.set_key_bar(bar);
            let mut cut = Vec::new();
            let lowest = match name {
                // It comes after other facts, and is scrolled to.
                "details facts" => 12,
                // What a row is for: that says why nothing is known, and what Enter does.
                "room info listed" | "room info guests" => 8,
                // What is typed or chosen has the rows, and beside it the sign that the list
                // behind it goes on.
                "room info ban prompt" | "user info ban prompt" if width == 36 => 11,
                "room info role chooser" | "user info role chooser" if width == 36 => 13,
                _ => 6,
            };
            for height in lowest..=40 {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                // A window finds its place in the first frame, and has it in the second.
                for _ in 0..2 {
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                }
                // Of what is there for windows: the key bar has its rows below them.
                let rows = height.saturating_sub(app.video_bottom_rows());
                if rows < lowest {
                    continue;
                }
                let hits = popup_hits_slice(app.hits.entries(), width, height);
                let window = hits.iter().rfind(|(_, hit)| *hit == HitId::Overlay);
                let Some((frame, _)) = window else {
                    continue;
                };
                above_the_bar += usize::from(rows < height);
                let buffer = terminal.backend().buffer();
                let text = frame.positions().map(|at| buffer[at].symbol());
                let text: String = text.filter(|it| !"│▲▼↕".contains(it)).collect();
                if !letters(&text).contains(&letters(NOT_CONNECTED)) {
                    cut.push(height);
                }
            }
            if !cut.is_empty() {
                wrong.push(format!("{name}, {width} columns, key bar {bar}: {cut:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(
        above_the_bar > 1000,
        "only {above_the_bar} with the key bar"
    );
}

/// Room info and user info, of which a low screen shows a part: what went wrong takes rows from the
/// list, and the highlighted row stays in sight.
#[test]
fn an_error_has_its_rows_beside_the_sign_that_the_list_goes_on() {
    let letters = |text: &str| text.split_whitespace().collect::<String>();
    let all = || fixtures().into_iter().chain(extra_sweep_fixtures());
    for name in ["extra: room info populated", "user info idle"] {
        for (width, height) in [(36, 12), (41, 12), (41, 14), (80, 12), (36, 14)] {
            let mut app = App::demo();
            (all().find(|it| it.name == name).unwrap().setup)(&mut app);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut draw = |app: &mut App| {
                terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
                let frame = app.hits.last_rect_of(HitId::Overlay).unwrap();
                let buffer = terminal.backend().buffer();
                let row =
                    |y| (frame.x + 1..frame.right() - 1).map(move |x| buffer[(x, y)].symbol());
                let rows = (frame.y + 1..frame.bottom() - 1).map(|y| row(y).collect::<String>());
                (rows.collect::<Vec<String>>(), frame.y + 1)
            };
            let (before, _) = draw(&mut app);
            assert!(
                before.concat().contains("↓ more"),
                "{name}, {width}x{height}: {before:#?}"
            );
            put(&mut app);
            for _ in 0..2 {
                let (rows, top) = draw(&mut app);
                let text = rows.concat().replace("↓ more", "");
                let what = format!("{name}, {width}x{height}: {rows:#?}");
                assert!(
                    rows.last().unwrap().trim_end().ends_with("↓ more"),
                    "{what}"
                );
                assert!(letters(&text).contains(&letters(ERROR)), "{what}");
                assert!(text.contains("› "), "{what}");
                // What is clicked lies where it is seen, and nothing of it under the error.
                let Some(Modal::UserInfo(info)) = &app.modal else {
                    continue;
                };
                let seen_at = |text: &str| {
                    let row = rows.iter().position(|row| row.contains(text));
                    top + u16::try_from(row.expect(&what)).unwrap()
                };
                let marked = app.hits.last_rect_of(HitId::UserInfoRow(info.selected));
                assert_eq!(marked.expect(&what).y, seen_at("› "), "{what}");
                for (rect, hit) in app.hits.entries() {
                    let is_row = matches!(hit, HitId::UserInfoRow(_));
                    assert!(!is_row || rect.bottom() <= seen_at("The server"), "{what}");
                }
            }
        }
    }
}
