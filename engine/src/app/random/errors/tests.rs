use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::*;
use crate::app::inventory::{extra_sweep_fixtures, fixtures};
use crate::app::random::{Broken, Rule, Run};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::ui::hit::HitId;

const ERROR: &str = "The server said that this is not allowed here, and asks you to try again.";

/// Puts [`ERROR`] where the open window has the place for one, or what it says in words of its own.
fn put(app: &mut App) {
    let error = || Some(ERROR.to_owned());
    match &mut app.modal {
        Some(Modal::Login(form)) => match &mut form.code {
            Some(code) => {
                if let CodeStep::Digits(digits) = &mut code.step {
                    digits.error = Some(ERROR);
                }
            }
            None => form.error = error(),
        },
        Some(Modal::Recovery(form)) => form.error = error(),
        Some(Modal::Verify(popup)) if popup.has_field(&app.verify) => popup.say_why_not(ERROR),
        Some(Modal::Verify(_)) => {
            if let Some(flow) = &mut app.verify.flow {
                let reason = ERROR.to_owned();
                flow.stage = VerifyStage::Cancelled { reason };
            }
        }
        Some(Modal::New(form)) => match form.stage {
            Stage::Browse => form.dir_error = error(),
            _ => form.error = error(),
        },
        Some(Modal::RoomInfo(info)) => info.error = error(),
        Some(Modal::UserInfo(info)) => info.error = error(),
        Some(Modal::OwnProfile(form)) => form.error = error(),
        Some(Modal::Report(form)) => form.error = error(),
        Some(Modal::ReasonConfirm(form)) => form.error = error(),
        Some(Modal::Pinned(popup)) => popup.error = error(),
        Some(Modal::PollForm(form)) => form.error = error(),
        Some(Modal::PollVote(vote)) => vote.error = error(),
        Some(Modal::Keywords(popup)) => popup.error = error(),
        Some(Modal::Keybinds(editor)) => editor.feedback = Some((ERROR.to_owned(), true)),
        Some(Modal::Threads(list)) => list.load = ThreadsLoad::Failed,
        Some(Modal::Sessions(popup)) => match &mut popup.stage {
            SessionStage::Rename(form) => form.error = error(),
            SessionStage::SignOut(form) => form.error = error(),
            SessionStage::List => app.devices.list = Some(Err(ERROR.to_owned())),
            SessionStage::Grant(grant) => {
                if let GrantStep::Digits(digits) = &mut grant.step {
                    digits.error = Some(ERROR);
                }
            }
        },
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Export(form) => form.error = error(),
            KeysStage::Import(form) => form.error = error(),
            KeysStage::Key(shown) => match &mut shown.save {
                Some(save) => save.error = error(),
                None => shown.old_key_left = true,
            },
            KeysStage::SetUp(form) => match &mut form.step {
                SetUpStep::Password { rejected, .. } => *rejected = true,
                step => *step = SetUpStep::Failed(ERROR.to_owned()),
            },
            KeysStage::Catch(form) => match &mut form.step {
                CatchStep::Key { rejected, .. } => *rejected = true,
                step => *step = CatchStep::Failed(ERROR.to_owned()),
            },
            KeysStage::Status => {}
        },
        Some(Modal::Saved(popup)) => {
            if let crate::saved::Stage::Remind(form) = &mut popup.stage {
                form.error = error();
            }
        }
        _ => {}
    }
}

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
                let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                    unreachable!()
                };
                let details = info.details.as_mut().unwrap();
                details.settings_power.can_permissions = true;
                details.own_is_creator = false;
                let own = details.own_power_level;
                let page = info.on_top.page_mut();
                let Some(SettingSubview::Permissions { draft, .. }) = page else {
                    unreachable!()
                };
                draft.next.kick = own + 50;
                // What is wrong with the levels comes before what became of another setting.
                info.error = Some("Another setting was not saved.".into());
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
    fixtures.chain(more).collect()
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
    let window = "extra: verify compare flow emoji";
    let window = extra_sweep_fixtures()
        .into_iter()
        .find(|it| it.name == window);
    // (In an account, at 41x6.)
    let mut run = Run::new(&[0, 4 | 8, 41 - 20, 0], &[]);
    (window.unwrap().setup)(&mut run.app);
    run.after().unwrap();
    assert_eq!(of(&run.app).as_deref(), Some(TOO_SMALL));

    run.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    run.after().unwrap();
    // It holds also after what is no scrolling.
    run.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    run.after().unwrap();
    assert!(words_at(&run.app).is_some_and(|(at, _)| at > 0));

    let flow = run.app.verify.flow.as_mut().unwrap();
    flow.stage = VerifyStage::Cancelled {
        reason: ERROR.to_owned(),
    };
    let broken = run.after().unwrap_err();
    assert_eq!(broken.rule, Rule::ErrorShown);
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
