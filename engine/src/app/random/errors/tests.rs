use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::inventory::{extra_sweep_fixtures, fixtures};
use crate::app::random::{Broken, Rule, Run};
use crate::ui::hit::HitId;

const ERROR: &str = "The server said that this is not allowed here, and asks you to try again.";

/// Puts [`ERROR`] where the open window has the place for one. `false` where it has none.
fn put(app: &mut App) -> bool {
    let error = || Some(ERROR.to_owned());
    match &mut app.modal {
        Some(Modal::Login(form)) => form.error = error(),
        Some(Modal::Recovery(form)) => form.error = error(),
        Some(Modal::Verify(popup)) if popup.has_field(&app.verify) => popup.say_why_not(ERROR),
        Some(Modal::New(form)) => match form.stage {
            Stage::Browse => form.dir_error = error(),
            _ => form.error = error(),
        },
        // (No page opens before the room's details have come.)
        Some(Modal::RoomInfo(info)) if info.details.is_none() && info.on_top.is_open() => {
            return false;
        }
        Some(Modal::RoomInfo(info)) => info.error = error(),
        Some(Modal::UserInfo(info)) => info.error = error(),
        Some(Modal::OwnProfile(form)) => form.error = error(),
        Some(Modal::Report(form)) => form.error = error(),
        Some(Modal::ReasonConfirm(form)) => form.error = error(),
        Some(Modal::Pinned(popup)) => popup.error = error(),
        Some(Modal::PollForm(form)) => form.error = error(),
        Some(Modal::PollVote(vote)) => vote.error = error(),
        Some(Modal::Keywords(popup)) => popup.error = error(),
        Some(Modal::Sessions(popup)) => match &mut popup.stage {
            SessionStage::Rename(form) => form.error = error(),
            SessionStage::SignOut(form) => form.error = error(),
            SessionStage::List => app.devices.list = Some(Err(ERROR.to_owned())),
            SessionStage::Grant(_) => return false,
        },
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Export(form) => form.error = error(),
            KeysStage::Import(form) => form.error = error(),
            KeysStage::Key(shown) => match &mut shown.save {
                Some(save) => save.error = error(),
                None => return false,
            },
            KeysStage::SetUp(form) => form.step = SetUpStep::Failed(ERROR.to_owned()),
            KeysStage::Catch(form) => form.step = CatchStep::Failed(ERROR.to_owned()),
            KeysStage::Status => return false,
        },
        Some(Modal::Saved(popup)) => match &mut popup.stage {
            crate::saved::Stage::Remind(form) => form.error = error(),
            crate::saved::Stage::List => return false,
        },
        _ => return false,
    }
    of(app).is_some()
}

/// The windows of all fixtures that can tell of an error, drawn with one in it at these sizes: a
/// line for each window in which nothing is seen of it, with the lowest screen and the highest.
/// And how many windows that were.
fn hidden(
    phone: bool,
    widths: &[u16],
    heights: std::ops::RangeInclusive<u16>,
) -> (Vec<String>, usize) {
    let all = || fixtures().into_iter().chain(extra_sweep_fixtures());
    let (mut wrong, mut count) = (Vec::new(), 0);
    for window in all() {
        // The first byte after the two for the kind is the size, which is set below.
        let kind = 4 | 8 | u8::from(phone);
        let mut run = Run::new(&[0, kind, 60, 18], &[]);
        run.draw();
        (window.setup)(&mut run.app);
        if !put(&mut run.app) {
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
            wrong.push(format!("{}: {first:?} to {last:?}", window.name));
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
    for window in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        let mut app = App::demo();
        (window.setup)(&mut app);
        if !put(&mut app) {
            continue;
        }
        for (width, height) in [(36, 24), (41, 12), (41, 24), (41, 40)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for _ in 0..2 {
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
            }
            let frame = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let row = |y| (frame.x + 1..frame.right() - 1).map(move |x| buffer[(x, y)].symbol());
            let rows: Vec<String> = (frame.y + 1..frame.bottom() - 1)
                .map(|y| row(y).collect())
                .collect();
            if letters(&rows.concat()).contains(&letters(ERROR)) {
                continue;
            }
            let first = rows.iter().position(|row| row.contains("The server"));
            let first = first.unwrap_or_else(|| panic!("{}: {rows:#?}", window.name));
            let more = rows[first..].iter().position(|row| row.contains('…'));
            let last = first + more.unwrap_or(0);
            let is_blank = |row: Option<&String>| row.is_some_and(|row| row.trim().is_empty());
            // (Nor is it cut without a sign of that.)
            if more.is_none()
                || is_blank(first.checked_sub(1).and_then(|at| rows.get(at)))
                || is_blank(rows.get(last + 1))
            {
                let name = window.name;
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
    let whole = letters(ERROR);
    let mut wrong = Vec::new();
    for window in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        let mut app = App::demo();
        (window.setup)(&mut app);
        if !put(&mut app) {
            continue;
        }
        for (width, height) in [(41, 6), (41, 8), (80, 6), (80, 8)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for _ in 0..2 {
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
            }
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
                wrong.push(format!("{}, {width}x{height}: {text}", window.name));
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
    assert!(put(&mut app));
    app.on_event(crate::input::InputEvent::Paste("/home/me/keys.txt".into()));
    assert!(app.keys_fs_checking_import_drop());
    assert!(!put(&mut app));
}

/// What became of a tap comes while the finger is still over the row: in the lowest window it stands
/// in the title, and no row moves. Where the title names somebody, it has a row.
#[test]
fn what_became_of_it_moves_no_row_in_the_lowest_window() {
    let draw = |name: &str, height: u16, error: Option<&str>| {
        let mut app = App::demo();
        let window = fixtures().into_iter().find(|it| it.name == name).unwrap();
        (window.setup)(&mut app);
        match &mut app.modal {
            Some(Modal::RoomInfo(info)) => info.error = error.map(str::to_owned),
            Some(Modal::UserInfo(info)) => info.error = error.map(str::to_owned),
            _ => unreachable!(),
        }
        let mut terminal = Terminal::new(TestBackend::new(41, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        (terminal.backend().to_string(), app.hits.entries().to_vec())
    };
    let error = Some("The server is not there.");
    for height in [6, 7] {
        for name in ["room info main", "user info idle", "room info role chooser"] {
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
