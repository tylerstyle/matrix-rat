//! The table of the keys that move in a list, for every list there is: what each does is told
//! by the arrows, and seen on the screen.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::super::inventory::{extra_sweep_fixtures, fixtures};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::config::Config;
use crate::devices::SessionStage;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Context, Keymap, parse_key};
use crate::matrix::MatrixHandle;
use crate::modal::{Modal, PollVotePopup, Setting};
use crate::model::{PollAnswer, PollInfo};
use crate::platform::Platform;
use crate::ui::rows_in_view::{LISTS, Seat, none, rat};

/// What the letters are for where a list is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Letters {
    /// `j` and `k` move, Home and End go to the first and the last row.
    Free,
    /// Each means something, or they are a filter that is typed from anywhere: only Home and
    /// End are the list's.
    Taken,
    /// They are typed into a field, and Home and End move in that.
    Typed,
}
use Letters::{Free, Taken, Typed};

/// A list, by its name in [`LISTS`] or in the inventory of windows.
struct Table {
    list: &'static str,
    letters: Letters,
    /// Tab and Shift+Tab step, too.
    tab: bool,
    /// A step on from the last row is the first one.
    round: bool,
}

const fn list(list: &'static str, letters: Letters) -> Table {
    Table {
        list,
        letters,
        tab: false,
        round: false,
    }
}

const fn tab(list: &'static str, letters: Letters) -> Table {
    Table {
        list,
        letters,
        tab: true,
        round: false,
    }
}

const fn round(table: Table) -> Table {
    Table {
        round: true,
        ..table
    }
}

const TABLE: [Table; 32] = [
    list("gallery", Free),
    list("saved messages", Free),
    list("pinned messages", Free),
    list("identity changes", Free),
    list("sessions", Free),
    tab("user info", Free),
    tab("room info", Taken),
    list("threads", Typed),
    list("keywords", Typed),
    list("stickers", Typed),
    list("palette", Typed),
    list("search everywhere", Typed),
    list("ignored users", Typed),
    list("room directory", Typed),
    list("people found", Typed),
    tab("keybinds browse", Free),
    round(tab("settings browse", Free)),
    round(tab("new choose", Free)),
    round(tab("context menu", Taken)),
    tab(POLL, Free),
    list("user info role chooser", Free),
    list("room info role chooser", Free),
    round(list("extra: room info join rule", Free)),
    round(list("extra: room info guest access", Free)),
    round(list("extra: room info history", Free)),
    list("extra: room info join spaces populated", Free),
    list("extra: room info permissions", Free),
    list("extra: room info addresses populated", Typed),
    list(ADDRESS_BUTTON, Free),
    tab("collect archive asking", Free),
    tab("saved remind form", Typed),
    list("emoji picker", Typed),
];

const POLL: &str = "poll vote with some answers";
const ADDRESS_BUTTON: &str = "room info addresses, on a button";
/// More often than there are rows, or pages, in the longest of these lists.
const ALL: usize = 300;

type Press = (KeyCode, KeyModifiers);

const fn key(code: KeyCode) -> Press {
    (code, KeyModifiers::NONE)
}

const DOWN: Press = key(KeyCode::Down);
const UP: Press = key(KeyCode::Up);
const NEXT: Press = (KeyCode::Char('n'), KeyModifiers::CONTROL);
const PREVIOUS: Press = (KeyCode::Char('p'), KeyModifiers::CONTROL);
const OTHER_PREVIOUS: Press = (KeyCode::Char('p'), KeyModifiers::ALT);

fn poll(app: &mut App) {
    let poll = PollInfo {
        question: "Lunch?".into(),
        max_selections: 1,
        answers: (0..5)
            .map(|n| PollAnswer {
                id: n.to_string(),
                text: format!("Answer {n}"),
                votes: 0,
                own: false,
            })
            .collect(),
        ..PollInfo::default()
    };
    let popup = PollVotePopup::from_poll("!room:example.org".into(), "$poll".into(), &poll);
    app.modal = Some(Modal::PollVote(popup));
}

/// The list of this name, on a screen of 80 columns, with a row highlighted that others come
/// after.
fn open(name: &str) -> Seat {
    let mut seat = opened_by_name(name);
    press(&mut seat, &[UP, UP]);
    seat
}

fn opened_by_name(name: &str) -> Seat {
    if let Some(list) = LISTS.iter().find(|list| list.name == name) {
        return Seat::take(list, 80);
    }
    let (_, commands) = MatrixHandle::for_test();
    let mut seat = Seat::before(App::demo(), commands, 80);
    let fixture = match name {
        POLL => return opened(seat, poll),
        ADDRESS_BUTTON => "extra: room info addresses populated",
        name => name,
    };
    let mut windows = fixtures().into_iter().chain(extra_sweep_fixtures());
    let window = windows.find(|window| window.name == fixture);
    seat = opened(seat, window.unwrap_or_else(|| panic!("no {name}")).setup);
    if name == ADDRESS_BUTTON {
        press(&mut seat, &[key(KeyCode::Tab)]);
    }
    seat
}

fn opened(mut seat: Seat, open: fn(&mut App)) -> Seat {
    open(&mut seat.app);
    seat.look();
    seat
}

fn press(seat: &mut Seat, presses: &[Press]) {
    for (code, mods) in presses {
        let key = KeyEvent::new(*code, *mods);
        seat.app.on_event(InputEvent::Key(key));
    }
    seat.look();
}

/// The screen after these keys in the list of this name.
fn after(name: &str, presses: &[Press]) -> Buffer {
    let mut seat = open(name);
    press(&mut seat, presses);
    seat.screen()
}

/// `count` times this key, and then the other ones.
fn times(press: Press, count: usize, then: &[Press]) -> Vec<Press> {
    let mut presses = vec![press; count];
    presses.extend(then);
    presses
}

#[test]
fn the_same_keys_move_in_every_list() {
    let mut wrong = Vec::new();
    for table in &TABLE {
        let name = table.list;
        let mut same = |what: &str, presses: &[Press], as_these: &[Press]| {
            if after(name, presses) != after(name, as_these) {
                wrong.push(format!("{name}: {what}"));
            }
        };
        let free = table.letters == Free;
        let tab = |code| table.tab.then_some(key(code));
        let letter = |c| free.then_some(key(KeyCode::Char(c)));

        let downs = [Some(NEXT), letter('j'), tab(KeyCode::Tab)];
        for down in downs.into_iter().flatten() {
            same(&format!("{down:?} goes down"), &[down], &[DOWN]);
        }
        let previous = if name == "palette" {
            OTHER_PREVIOUS
        } else {
            PREVIOUS
        };
        // Kept from when only it went up there.
        let kept = ["search everywhere", "ignored users"].contains(&name);
        let kept = kept.then_some(OTHER_PREVIOUS);
        let ups = [Some(previous), kept, letter('k'), tab(KeyCode::BackTab)];
        for up in ups.into_iter().flatten() {
            same(&format!("{up:?} goes up"), &[DOWN, up], &[DOWN, UP]);
        }

        let (page_down, page_up) = (key(KeyCode::PageDown), key(KeyCode::PageUp));
        let (home, end) = (key(KeyCode::Home), key(KeyCode::End));
        let last = times(page_down, ALL, &[]);
        let first = times(page_down, ALL, &times(page_up, ALL, &[]));
        if !table.round {
            same("pages down to the last row", &last, &times(DOWN, ALL, &[]));
            // Up from the first of the people found is none of them.
            if name != "people found" {
                same("pages up to the first row", &first, &times(UP, ALL, &[]));
            }
        }
        if table.letters == Typed {
            same("Home stays in the field", &[home], &[]);
            same("End stays in the field", &[end], &[]);
        } else {
            same("End goes to the last row", &[end], &last);
            same("Home goes to the first row", &[end, home], &first);
        }
        if table.round {
            same(
                "round from the last",
                &times(page_down, ALL, &[DOWN]),
                &first,
            );
            same("round from the first", &times(page_up, ALL, &[UP]), &last);
        }

        let mut other = |what: &str, presses: &[Press], than: &[Press]| {
            if after(name, presses) == after(name, than) {
                wrong.push(format!("{name}: {what}"));
            }
        };
        other(
            "Down does nothing: its rows are moved by `open_place`, or by an arm of their own in \
             `move_in_list`, in engine/src/app/lists.rs",
            &[DOWN],
            &[],
        );
        other("PgDn does nothing", &[page_down], &[]);
        other(
            "PgUp does nothing",
            &times(page_down, 1, &[page_up]),
            &[page_down],
        );
        if !free {
            other("j moves", &[key(KeyCode::Char('j'))], &[DOWN]);
        }
    }
    none(&wrong);
}

/// A browser gives the app the keys that mean something in it, and has the others itself.
#[test]
fn the_browser_is_told_of_the_chords_that_move_in_a_list_and_of_no_others() {
    let mut wrong = Vec::new();
    for table in &TABLE {
        let mut seat = open(table.list);
        seat.app.set_platform(Platform::Browser);
        // Its window of emoji is the page's own.
        let in_the_app = table.list != "emoji picker";
        let kept = ["palette", "search everywhere", "ignored users"].contains(&table.list);
        let alt = |code| (code, KeyModifiers::ALT);
        let ctrl = |code| (code, KeyModifiers::CONTROL);
        for (chord, bound) in [
            (PREVIOUS, in_the_app),
            (NEXT, in_the_app),
            (OTHER_PREVIOUS, kept),
            (alt(KeyCode::Char('n')), false),
            (alt(KeyCode::Char('j')), false),
            (ctrl(KeyCode::Char('j')), false),
            (alt(KeyCode::Up), false),
            (ctrl(KeyCode::Down), false),
            (ctrl(KeyCode::PageDown), false),
            (alt(KeyCode::Home), false),
            (ctrl(KeyCode::End), false),
            (ctrl(KeyCode::Tab), false),
        ] {
            if seat.app.binds(KeyEvent::new(chord.0, chord.1)) != bound {
                wrong.push(format!("{}: {chord:?} bound is not {bound}", table.list));
            }
        }
    }
    none(&wrong);
}

/// Which of the entries are on the screen, from the top, and the row where each begins.
fn entries(seat: &mut Seat) -> Vec<(usize, u16)> {
    let buffer = seat.screen();
    let mut found: Vec<(usize, u16)> = Vec::new();
    for y in buffer.area.rows().map(|row| row.y) {
        let line: String = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        let entry = (0..30).find(|n| line.contains(&rat(*n)));
        if let Some(entry) = entry.filter(|n| found.iter().all(|(known, _)| known != n)) {
            found.push((entry, y));
        }
    }
    found
}

fn swipe(seat: &mut Seat, lines: i16) {
    seat.app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines,
    });
    seat.look();
}

/// A finger that goes over some lines of the screen takes the list along by as many, however
/// many of them an entry has, and whether they come at once or one by one.
#[test]
fn a_list_goes_as_far_as_it_is_swiped() {
    // Whole entries of one, two, three or four lines.
    const LINES: i16 = 12;
    let mut wrong = Vec::new();
    for width in [41, 80] {
        for list in &LISTS {
            let case = format!("{}, {width} columns", list.name);
            let at_the_end = || {
                let mut seat = Seat::take(list, width);
                seat.resize(20);
                swipe(&mut seat, 500);
                seat
            };
            let mut seat = at_the_end();
            let before = entries(&mut seat);
            let lines = match before[..] {
                [(_, first), (_, second), ..] => usize::from(second - first),
                _ => panic!("{case}: {before:?}"),
            };
            swipe(&mut seat, -LINES);
            let went = entries(&mut seat)[0].0.abs_diff(before[0].0) * lines;
            // There are only ten of the people found.
            let all = usize::from(LINES.unsigned_abs()).min(before[0].0 * lines);
            if went != all {
                wrong.push(format!("{case}: {went} lines"));
            }
            let mut slow = at_the_end();
            for _ in 0..LINES {
                swipe(&mut slow, -1);
            }
            if slow.screen() != seat.screen() {
                wrong.push(format!("{case}: not so far line by line"));
            }
            let mut wheel = at_the_end();
            wheel.wheel_up();
            let went = entries(&mut wheel)[0].0.abs_diff(before[0].0);
            let notch = if list.name == "people found" { 1 } else { 2 };
            if went != (notch / lines).max(1) {
                wrong.push(format!("{case}: {went} entries for a notch of the wheel"));
            }
        }
    }
    none(&wrong);
}

/// Which session is renamed or signed out is seen first, also after the user has scrolled away
/// from it to look at the others.
#[test]
fn a_session_scrolled_away_from_is_shown_before_a_key_acts_on_it() {
    let in_the_list = |seat: &Seat| {
        matches!(&seat.app.modal, Some(Modal::Sessions(popup))
            if matches!(popup.stage, SessionStage::List))
    };
    for code in [KeyCode::Char('r'), KeyCode::Delete] {
        let mut seat = open("sessions");
        let on = seat.highlighted();
        assert!(on.is_some());
        swipe(&mut seat, 500);
        assert_eq!(seat.highlighted(), None);
        press(&mut seat, &[key(code)]);
        assert!(in_the_list(&seat), "{code:?}");
        assert_eq!(seat.highlighted(), on, "{code:?}");
        press(&mut seat, &[key(code)]);
        assert!(!in_the_list(&seat), "{code:?}");
    }
}

/// The list of sessions can change between a draw and a key: what counts is where the chosen
/// session is now.
#[test]
fn a_session_that_moved_out_of_sight_since_the_draw_is_shown_before_a_key_acts_on_it() {
    for code in [KeyCode::Char('r'), KeyCode::Delete] {
        let mut seat = open("sessions");
        let Some(Ok(list)) = &mut seat.app.devices.list else {
            panic!("no sessions");
        };
        let other = list.sessions[0].clone();
        let new = (0..200).map(|i| {
            let mut session = other.clone();
            session.device_id = format!("NEW{i}");
            session
        });
        list.sessions.splice(0..0, new);
        press(&mut seat, &[key(code)]);
        assert!(
            matches!(&seat.app.modal, Some(Modal::Sessions(popup))
                if matches!(popup.stage, SessionStage::List)),
            "{code:?}"
        );
    }
}

/// With Ctrl or Alt these keys are no keys of a list.
#[test]
fn an_arrow_a_page_key_or_tab_with_ctrl_or_alt_moves_no_list() {
    let mut wrong = Vec::new();
    for table in &TABLE {
        for code in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Tab,
            KeyCode::BackTab,
        ] {
            // Where Tab is no step of the list it is the window's own key.
            if matches!(code, KeyCode::Tab | KeyCode::BackTab) && !table.tab {
                continue;
            }
            for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
                if after(table.list, &[(code, mods)]) != after(table.list, &[]) {
                    wrong.push(format!("{}: {code:?} {mods:?}", table.list));
                }
            }
        }
    }
    none(&wrong);
}

#[test]
fn a_notice_is_not_paged_by_space_with_ctrl_or_alt() {
    let mut seat = Seat::before(App::demo(), MatrixHandle::for_test().1, 80);
    let text = (0..200).map(|i| format!("line {i}\n")).collect::<String>();
    seat.app
        .open_modal(Modal::Toast(crate::modal::ToastPopup::new(text)));
    seat.look();
    for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        let before = seat.screen();
        press(&mut seat, &[(KeyCode::Char(' '), mods)]);
        assert!(matches!(seat.app.modal, Some(Modal::Toast(_))), "{mods:?}");
        assert_eq!(seat.screen(), before, "{mods:?}");
    }
}

/// A page down goes to a row that was on the screen: headings are no rows of a page.
#[test]
fn a_page_of_the_key_settings_does_not_count_its_headings() {
    let mut seat = opened_by_name("keybinds browse");
    seat.resize(24);
    press(&mut seat, &[key(KeyCode::Home), key(KeyCode::PageDown)]);
    let Some(Modal::Keybinds(editor)) = &seat.app.modal else {
        panic!("closed");
    };
    assert!(editor.selected > 0);
    assert_eq!(editor.scroll, 0);
}

/// The windows that the key closes which opened them: by the name of what opens them in
/// `[keys]`, with the key that does it unless another one is set there.
const OPENED_BY: [(&str, &str); 7] = [
    ("settings", "f2"),
    ("palette", "ctrl-p"),
    ("search", "ctrl-f"),
    ("search_all", "ctrl-g"),
    ("room_info", "f4"),
    ("context_menu", "menu"),
    ("help", "f1"),
];

fn with_keys(platform: Platform, keys: &str) -> App {
    let config = Config::parse(&format!("[keys]\n{keys}\n")).unwrap();
    let (keymap, warnings) = Keymap::from_config(&config);
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut app = App::demo();
    app.set_platform(platform);
    app.keymap = keymap;
    // (The find bar opens where there is room for it.)
    app.screen = Rect::new(0, 0, 80, 24);
    app
}

fn named(key: &str) -> KeyEvent {
    let (code, mods) = parse_key(Context::Global, key).unwrap();
    KeyEvent::new(code, mods)
}

fn press_key(app: &mut App, key: &str) {
    app.on_event(InputEvent::Key(named(key)));
}

#[test]
fn a_window_is_closed_by_the_key_that_opens_it_whatever_that_is_and_by_no_other() {
    let mut wrong = Vec::new();
    for (name, preset) in OPENED_BY {
        for platform in [Platform::Terminal, Platform::Browser] {
            // A browser has no search of all rooms.
            if platform.is_browser() && name == "search_all" {
                continue;
            }
            for key in ["f5", "alt-y", "insert"] {
                let mut app = with_keys(platform, &format!("{name} = \"{key}\""));
                let mut check = |what: &str, ok: bool| {
                    if !ok {
                        wrong.push(format!("{name} = {key}, {platform:?}: {what}"));
                    }
                };
                let open = |app: &App| app.modal.is_some() || app.help_open;
                press_key(&mut app, key);
                check("does not open", open(&app));
                check("the browser keeps the key", app.binds(named(key)));
                // (It goes up in the palette, as in every other list.)
                let up = name == "palette";
                check(
                    "its former key is taken from the browser",
                    app.binds(named(preset)) == up,
                );
                press_key(&mut app, preset);
                check("its former key closes it", open(&app));
                press_key(&mut app, key);
                check("does not close", !open(&app));
            }
        }
    }
    none(&wrong);
}

#[test]
fn the_key_editor_closes_by_the_key_of_the_settings() {
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = with_keys(platform, "settings = \"f5\"");
        app.perform(Action::Setting(Setting::Keys));
        assert!(app.binds(named("f5")) && !app.binds(named("f2")));
        press_key(&mut app, "f2");
        assert!(matches!(app.modal, Some(Modal::Keybinds(_))));
        press_key(&mut app, "f5");
        assert!(app.modal.is_none());
    }
}

#[test]
fn a_letter_that_opens_a_window_is_typed_in_one_that_takes_letters() {
    for name in ["palette", "search", "room_info", "settings", "context_menu"] {
        let mut app = with_keys(Platform::Terminal, &format!("{name} = \";\""));
        app.perform(Action::Focus(Pane::Timeline));
        press_key(&mut app, ";");
        assert!(app.modal.is_some(), "{name}");
        press_key(&mut app, ";");
        let typed = match &app.modal {
            Some(Modal::Palette(popup)) => popup.query.as_str(),
            Some(Modal::Search(bar)) => bar.query.as_str(),
            Some(Modal::RoomInfo(info)) => info.filter.as_str(),
            None => "closed",
            other => panic!("{name}: {other:?}"),
        };
        let takes_letters = !["settings", "context_menu"].contains(&name);
        assert_eq!(typed, if takes_letters { ";" } else { "closed" }, "{name}");
    }
}

/// Ctrl-F is the find bar's only where it opens it.
#[test]
fn a_key_taken_from_the_find_bar_does_there_what_it_is_bound_to() {
    let mut app = with_keys(Platform::Browser, "search = \"f5\"\npalette = \"ctrl-f\"");
    press_key(&mut app, "f5");
    assert!(matches!(app.modal, Some(Modal::Search(_))));
    assert!(app.binds(named("ctrl-f")));
    press_key(&mut app, "ctrl-f");
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
}

/// The pane below the find bar may use the key for something else, which opens nothing.
#[test]
fn what_a_key_opens_from_the_find_bar_it_closes() {
    for (name, key) in [("palette", "f9"), ("settings", "alt-y")] {
        for platform in [Platform::Terminal, Platform::Browser] {
            let keys = format!("{name} = \"{key}\"\n[keys.composer]\nedit_last = \"{key}\"");
            let mut app = with_keys(platform, &keys);
            app.perform(Action::Focus(Pane::Composer));
            press_key(&mut app, key);
            assert!(app.modal.is_none(), "{name}");
            press_key(&mut app, "ctrl-f");
            assert!(matches!(app.modal, Some(Modal::Search(_))), "{name}");
            press_key(&mut app, key);
            let opened = match &app.modal {
                Some(Modal::Palette(_)) => "palette",
                Some(Modal::Settings(_)) => "settings",
                other => panic!("{name}: {other:?}"),
            };
            assert_eq!(opened, name);
            assert!(app.binds(named(key)), "{name}: the browser has the key");
            press_key(&mut app, key);
            assert!(app.modal.is_none(), "{name}: {:?}", app.modal);
        }
    }
}

/// A picture has the keys of the messages, whatever has the focus below it: what opens there
/// is closed by the same key, and the help has no key but its own.
#[test]
fn over_a_picture_the_help_and_the_palette_go_by_the_keymap() {
    let keys = "help = \"f5\"\n[keys.timeline]\npalette = \"f6\"";
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = with_keys(platform, keys);
        let viewer = fixtures()
            .into_iter()
            .find(|it| it.name == "picture viewer");
        (viewer.unwrap().setup)(&mut app);
        app.focus = Pane::Composer;
        assert!(!app.binds(named("f1")) && app.binds(named("f5")));
        press_key(&mut app, "f1");
        assert!(!app.help_open);
        press_key(&mut app, "f5");
        press_key(&mut app, "f1");
        assert!(app.help_open && !app.binds(named("f1")));
        press_key(&mut app, "f5");
        assert!(!app.help_open);
        press_key(&mut app, "f6");
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        assert!(app.binds(named("f6")));
        press_key(&mut app, "f6");
        assert!(app.modal.is_none() && app.images.viewer_open());
    }
}

mod every_window;
