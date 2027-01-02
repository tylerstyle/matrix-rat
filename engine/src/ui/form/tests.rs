use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    Choice, Form, Kind, Need, News, Part, Switch, broken, draw_form, fit_lines, most_rows,
};
use crate::app::App;
use crate::lineedit::LineEdit;
use crate::theme::Role;
use crate::ui::field::Field;
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::pills::Pill;
use crate::ui::text_popup::room_for_text;

/// The rows of the parts while the user has not scrolled.
fn share(needs: &[Need], room: usize) -> Vec<usize> {
    super::share(needs, room, None)
}

const GAP: Need = Need {
    kind: Kind::Gap,
    focused: false,
    lines: 0,
    rows: 1,
};

fn words(lines: usize, blank: usize) -> Need {
    Need {
        kind: Kind::Words,
        lines,
        rows: lines + blank,
        ..GAP
    }
}

fn control(rows: usize, focused: bool) -> Need {
    Need {
        kind: Kind::Control,
        focused,
        lines: rows,
        rows,
    }
}

fn news(lines: usize, kept: usize) -> Need {
    Need {
        kind: Kind::News,
        lines,
        rows: lines.max(kept),
        ..GAP
    }
}

const PASTE: Need = Need {
    kind: Kind::Paste,
    lines: 1,
    ..GAP
};

/// The usual window: a blank row, words, two fields, two rows of buttons, news, the button that
/// pastes.
fn usual(focus: usize, news_lines: usize) -> [Need; 10] {
    [
        GAP,
        words(3, 1),
        GAP,
        control(1, focus == 0),
        control(1, focus == 1),
        GAP,
        control(2, focus == 2),
        GAP,
        news(news_lines, 2),
        PASTE,
    ]
}

#[test]
fn every_part_has_its_rows_where_there_is_room() {
    let needs = usual(0, 1);
    let shares = [1, 4, 1, 1, 1, 1, 2, 1, 2, 1];
    assert_eq!(share(&needs, 15), shares);
    // What is left over stays below the last of them.
    assert_eq!(share(&needs, 20), shares);
}

#[test]
fn a_blank_row_never_takes_the_place_of_something_to_read() {
    let needs = usual(0, 2);
    // Three lines of words, two fields, two rows of buttons, two of news, one to paste.
    assert_eq!(share(&needs, 10), [0, 3, 0, 1, 1, 0, 2, 0, 2, 1]);
    // Then those between the parts, the one between the paragraphs, and the one above it all.
    assert_eq!(share(&needs, 11), [0, 3, 1, 1, 1, 0, 2, 0, 2, 1]);
    assert_eq!(share(&needs, 13), [0, 3, 1, 1, 1, 1, 2, 1, 2, 1]);
    assert_eq!(share(&needs, 14), [0, 4, 1, 1, 1, 1, 2, 1, 2, 1]);
    assert_eq!(share(&needs, 15), [1, 4, 1, 1, 1, 1, 2, 1, 2, 1]);
    // The row kept for more news goes before that one, and after all others.
    assert_eq!(share(&usual(0, 1), 13), [0, 4, 1, 1, 1, 1, 2, 1, 1, 1]);
    assert_eq!(share(&usual(0, 1), 14), [0, 4, 1, 1, 1, 1, 2, 1, 2, 1]);
}

/// Once the user has scrolled, what they scrolled to has the rows, and then the news. The one with
/// the focus has none before them.
#[test]
fn the_fields_that_were_scrolled_to_have_the_first_claim() {
    let needs = [
        control(1, true),
        control(1, false),
        control(1, false),
        control(1, false),
        news(2, 2),
    ];
    for (rows, by_focus, scrolled) in [
        (4, [1, 1, 1, 0, 1], [0, 1, 1, 1, 1]),
        (3, [1, 1, 0, 0, 1], [0, 1, 1, 0, 1]),
        (2, [1, 0, 0, 0, 1], [0, 1, 0, 0, 1]),
        (1, [1, 0, 0, 0, 0], [0, 1, 0, 0, 0]),
    ] {
        assert_eq!(share(&needs, rows), by_focus);
        assert_eq!(super::share(&needs, rows, Some(1)), scrolled);
    }
}

#[test]
fn words_news_and_the_button_that_pastes_give_way_in_turn() {
    let needs = usual(0, 2);
    assert_eq!(share(&needs, 9), [0, 2, 0, 1, 1, 0, 2, 0, 2, 1]);
    assert_eq!(share(&needs, 8), [0, 1, 0, 1, 1, 0, 2, 0, 2, 1]);
    assert_eq!(share(&needs, 7), [0, 0, 0, 1, 1, 0, 2, 0, 2, 1]);
    assert_eq!(share(&needs, 6), [0, 0, 0, 1, 1, 0, 2, 0, 1, 1]);
    assert_eq!(share(&needs, 5), [0, 0, 0, 1, 1, 0, 2, 0, 1, 0]);
    // Without news a line of the words comes before the button.
    assert_eq!(share(&usual(0, 0), 6), [0, 1, 0, 1, 1, 0, 2, 0, 0, 1]);
    assert_eq!(share(&usual(0, 0), 5), [0, 1, 0, 1, 1, 0, 2, 0, 0, 0]);
}

#[test]
fn a_hint_gives_way_to_the_words_and_what_went_wrong_does_not() {
    let hint = Need {
        kind: Kind::Hint,
        ..news(2, 0)
    };
    let needs = [words(2, 0), control(1, true), hint];
    assert_eq!(share(&needs, 2), [0, 1, 1]);
    assert_eq!(share(&needs, 4), [2, 1, 1]);
    assert_eq!(share(&needs, 5), [2, 1, 2]);
    let needs = [words(2, 0), control(1, true), news(2, 0)];
    assert_eq!(share(&needs, 4), [1, 1, 2]);
}

#[test]
fn each_group_of_words_has_a_line_before_one_has_two() {
    let needs = [words(2, 0), words(1, 0), control(1, true)];
    assert_eq!(share(&needs, 2), [1, 0, 1]);
    assert_eq!(share(&needs, 3), [1, 1, 1]);
    assert_eq!(share(&needs, 4), [2, 1, 1]);
}

#[test]
fn buttons_stand_close_before_they_take_a_row_from_the_words() {
    let buttons = Need {
        rows: 2,
        ..control(1, true)
    };
    let needs = [words(2, 0), GAP, buttons];
    assert_eq!(share(&needs, 3), [2, 0, 1]);
    assert_eq!(share(&needs, 4), [2, 0, 2]);
    assert_eq!(share(&needs, 5), [2, 1, 2]);
}

/// Without a line of its own nobody could scroll to what it asks.
#[test]
fn a_text_that_scrolls_keeps_a_line_beside_long_news() {
    let scrolled = Need {
        kind: Kind::Scrolled,
        ..words(5, 1)
    };
    let needs = [scrolled, GAP, control(1, true), news(3, 0)];
    for (room, shares) in [
        (3, [1, 0, 1, 1]),
        (4, [1, 0, 1, 2]),
        (5, [1, 0, 1, 3]),
        (9, [5, 0, 1, 3]),
        (10, [5, 1, 1, 3]),
        (11, [6, 1, 1, 3]),
    ] {
        assert_eq!(share(&needs, room), shares, "{room} rows");
    }
}

#[test]
fn buttons_close_up_and_then_the_fields_scroll_to_the_focus() {
    assert_eq!(share(&usual(0, 1), 4), [0, 0, 0, 1, 1, 0, 1, 0, 1, 0]);
    for (focus, shares) in [
        (0, [0, 0, 0, 1, 1, 0, 0, 0, 1, 0]),
        (1, [0, 0, 0, 1, 1, 0, 0, 0, 1, 0]),
        (2, [0, 0, 0, 0, 1, 0, 1, 0, 1, 0]),
    ] {
        assert_eq!(share(&usual(focus, 1), 3), shares, "focus {focus}");
    }
    // Without news, that row is for one more of them.
    assert_eq!(share(&usual(2, 0), 3), [0, 0, 0, 1, 1, 0, 1, 0, 0, 0]);
}

#[test]
fn the_focus_and_a_line_of_the_news_are_in_sight_in_every_window() {
    for focus in 0..3 {
        for room in 2..=16 {
            let needs = usual(focus, 2);
            let shares = share(&needs, room);
            assert_eq!(shares.iter().sum::<usize>(), room.min(15), "{room} rows");
            for (need, rows) in needs.iter().zip(&shares) {
                let must = need.focused || need.kind == Kind::News;
                assert!(!must || *rows > 0, "{room} rows, focus {focus}: {shares:?}");
            }
        }
    }
}

#[test]
fn a_higher_window_takes_no_row_from_any_part() {
    for focus in 0..3 {
        for lines in 0..=3 {
            let needs = usual(focus, lines);
            for room in 4..=16 {
                let (low, high) = (share(&needs, room), share(&needs, room + 1));
                let kept = low.iter().zip(&high).all(|(low, high)| low <= high);
                assert!(kept, "{room} rows {low:?}, one more {high:?}");
            }
        }
    }
}

/// "Exporting……" where the lines after it had no room.
#[test]
fn what_is_cut_ends_with_one_ellipsis() {
    let lines = |first: &str| vec![(first.to_owned(), ()), ("More of it.".to_owned(), ())];
    for (first, cut) in [
        ("Exporting", "Exporting…"),
        ("Exporting…", "Exporting…"),
        ("Exporting it now", "Exporting it…"),
    ] {
        let shown = fit_lines(lines(first), 1, 13);
        assert_eq!(shown, [(cut.to_owned(), ())]);
    }
    assert_eq!(fit_lines(lines("Exporting…"), 2, 13), lines("Exporting…"));
}

/// The rows of a window of this size with a form in it, the clicks, and where its parts stand.
fn drawn(
    size: (u16, u16),
    form: impl for<'a> Fn(&'a mut LineEdit) -> Form<'a>,
) -> (Vec<String>, Vec<(Rect, HitId)>, Vec<Rect>) {
    let mut app = App::demo();
    let mut typed = LineEdit::from("tea");
    let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
    let mut places = Vec::new();
    terminal
        .draw(|frame| {
            let area = frame.area();
            places = draw_form(frame, &mut app, area, form(&mut typed));
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..size.1)
        .map(|y| (0..size.0).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    (rows, app.hits.entries().to_vec(), places)
}

fn form(typed: &mut LineEdit) -> Form<'_> {
    let plain = Style::new();
    Form {
        width: 40,
        title: "Drinks",
        footer: "Enter order · Esc close",
        parts: vec![
            Part::Words(vec![
                ("What would you like to drink today?".into(), plain),
                (String::new(), plain),
                (
                    "There is tea, and there is coffee, and there is water.".into(),
                    plain,
                ),
            ]),
            Part::Gap,
            Part::Field(Field::new("Drink", typed, InputTarget::Keyword).focused(true)),
            Part::Switch(Switch {
                label: "With sugar",
                on: true,
                focused: false,
                hit: HitId::ReportIgnoreToggle,
            }),
            Part::Gap,
            Part::Buttons(vec![Pill::with_focus(
                " Order ",
                HitId::ReportSubmit,
                false,
            )]),
            Part::News(News {
                text: "The kitchen\u{7} is closed.".into(),
                role: Role::Error,
                kept: 2,
            }),
        ],
    }
}

#[test]
fn a_window_is_as_high_as_its_parts_and_says_where_they_stand() {
    let (rows, hits, places) = drawn((60, 20), form);
    let window: Vec<&str> = rows.iter().map(|row| row.trim()).collect();
    let top = window.iter().position(|row| row.starts_with('╭')).unwrap();
    assert_eq!(
        window[top + 1..top + 13],
        [
            "│ What would you like to drink today?  │",
            "│                                      │",
            "│ There is tea, and there is coffee,   │",
            "│ and there is water.                  │",
            "│                                      │",
            "│ Drink        tea___________________  │",
            "│ [x] With sugar                       │",
            "│                                      │",
            "│  Order                               │",
            "│ The kitchen is closed.               │",
            "│                                      │",
            "╰───────────── Enter order · Esc close ╯",
        ]
    );
    let heights: Vec<u16> = places.iter().map(|at| at.height).collect();
    assert_eq!(heights, [4, 1, 1, 1, 1, 1, 2]);
    let click = |wanted: HitId| hits.iter().find(|(_, hit)| *hit == wanted).unwrap().0;
    assert_eq!(click(HitId::InputLabel(InputTarget::Keyword)), places[2]);
    assert_eq!(click(HitId::ReportIgnoreToggle), places[3]);
    assert_eq!(click(HitId::ReportSubmit).y, places[5].y);
}

#[test]
fn what_is_cut_says_that_it_goes_on() {
    let (rows, _, places) = drawn((60, 8), form);
    let window: Vec<&str> = rows.iter().map(|row| row.trim()).collect();
    assert_eq!(
        window[1..6],
        [
            "│ What would you like to drink today?… │",
            "│ Drink        tea___________________  │",
            "│ [x] With sugar                       │",
            "│  Order                               │",
            "│ The kitchen is closed.               │",
        ]
    );
    assert!(places[1].is_empty() && places[4].is_empty());
}

/// A line in two looks, a choice, and a row of the window's own.
fn others(_: &mut LineEdit) -> Form<'_> {
    let (plain, bold) = (Style::new(), Style::new().add_modifier(Modifier::BOLD));
    Form {
        width: 40,
        title: "Drinks",
        footer: "Esc close",
        parts: vec![
            Part::Line(Line::from(vec![
                Span::styled("Tea", bold),
                Span::styled(" and coffee", plain),
            ])),
            Part::Choice(Choice {
                label: "Cup",
                value: vec![Span::raw("a big one")],
                focused: false,
                hit: Some(HitId::ReportIgnoreToggle),
            }),
            Part::Own { focused: true },
            Part::News(News {
                text: "Closed.".into(),
                role: Role::Error,
                kept: 0,
            }),
        ],
    }
}

#[test]
fn a_line_a_choice_and_a_row_of_the_window_s_own_have_their_places() {
    let (rows, hits, places) = drawn((60, 20), others);
    assert_eq!(
        inside(&rows),
        [" Tea and coffee", " Cup          a big one", "", " Closed."]
    );
    assert!(places.iter().all(|at| at.height == 1), "{places:?}");
    assert!(hits.contains(&(places[1], HitId::ReportIgnoreToggle)));
    // The line is words: they go first. The own row has the focus, and stays with the news.
    let (_, _, places) = drawn((60, 6), others);
    let shown: Vec<bool> = places.iter().map(|at| !at.is_empty()).collect();
    assert_eq!(shown, [false, true, true, true]);
    // Where not all controls have a row, it has one before those above it.
    let (_, _, places) = drawn((60, 6), |typed| {
        let mut form = others(typed);
        let pot = Choice {
            label: "Pot",
            value: Vec::new(),
            focused: false,
            hit: None,
        };
        form.parts.insert(1, Part::Choice(pot));
        form
    });
    let shown = places.iter().filter(|at| !at.is_empty()).count();
    assert!(shown == 3 && !places[3].is_empty(), "{places:?}");
}

/// Whoever fills up a window with blank rows needs the lines that the news will have in it.
#[test]
fn news_tell_how_many_lines_they_are() {
    let news = |text: &str| News {
        text: text.into(),
        role: Role::Error,
        kept: 2,
    };
    assert_eq!(news("The kitchen is closed.").lines(36), 1);
    assert_eq!(news("The kitchen is closed.").lines(12), 2);
    assert_eq!(news(" \u{7} ").lines(12), 0);
}

#[test]
fn a_screen_with_no_room_for_a_window_gets_none() {
    let (rows, hits, places) = drawn((21, 5), form);
    assert!(rows.iter().all(|row| row.trim().is_empty()), "{rows:?}");
    assert!(hits.is_empty() && places.is_empty());
}

/// The inside of a window in the middle of a screen, row by row.
fn inside(rows: &[String]) -> Vec<&str> {
    let within = |row: &String| row.trim().starts_with('│');
    let rows = rows.iter().filter(|row| within(row));
    rows.map(|row| row.trim().trim_matches('│').trim_end())
        .collect()
}

fn marks(_: &mut LineEdit) -> Form<'_> {
    let paragraphs = ["✓ The keys of matrix-rat are saved", "  Under way"];
    Form {
        width: 24,
        title: "Keys",
        footer: "Esc close",
        parts: vec![Part::Words(
            paragraphs
                .map(|text| (text.to_owned(), Style::new()))
                .to_vec(),
        )],
    }
}

#[test]
fn a_line_ends_at_a_space_and_words_below_a_mark_keep_their_place() {
    let (rows, ..) = drawn((40, 12), marks);
    assert_eq!(
        inside(&rows)[..3],
        [" ✓ The keys of", " matrix-rat are saved", "   Under way"]
    );
}

/// An answer that has only what a terminal cannot show takes no row from what is asked.
#[test]
fn news_of_which_nothing_can_be_seen_is_none() {
    let with = |news: &str, height| {
        let (rows, ..) = drawn((40, height), |typed| {
            let mut form = form(typed);
            if let Some(Part::News(last)) = form.parts.last_mut() {
                last.text = news.to_owned();
            }
            form
        });
        rows
    };
    for height in 6..=20 {
        for news in ["   ", "\u{7}", "\u{1b} \n\u{200b}"] {
            assert_eq!(with(news, height), with("", height), "{news:?}, {height}");
        }
    }
}

/// A window that adapts its words asks for the rows and the columns first.
#[test]
fn the_room_that_is_told_is_the_room_there_is() {
    let long = "word ".repeat(700);
    for (width, height) in (22..=80).flat_map(|width| (6..=40).map(move |height| (width, height))) {
        let (.., places) = drawn((width, height), |_| Form {
            width: 60,
            title: "",
            footer: "",
            parts: vec![Part::Words(vec![(long.clone(), Style::new())])],
        });
        let screen = Rect::new(0, 0, width, height);
        let [at] = places[..] else {
            panic!("{width}x{height}: {places:?}");
        };
        let told = (room_for_text(screen, 60), most_rows(screen));
        assert_eq!((at.width, at.height), told, "{width}x{height}");
    }
}

#[test]
fn wide_letters_stay_inside_the_window_and_no_rows_are_no_window() {
    fn wide(typed: &mut LineEdit) -> Form<'_> {
        let mut form = form(typed);
        let question = "今日は何を飲みたいですか".repeat(4);
        form.parts[0] = Part::Words(vec![(question, Style::new())]);
        form
    }
    for size in (22..=60).flat_map(|width| (0..=20).map(move |height| (width, height))) {
        let (rows, hits, places) = drawn(size, wide);
        if size.1 < 6 {
            assert!(hits.is_empty() && places.is_empty(), "{size:?}");
            continue;
        }
        // (The cell after a wide letter is empty: it is of the letter before it.)
        let edges = |row: &&String| row.trim().starts_with('│');
        let inside = rows.iter().filter(edges).collect::<Vec<_>>();
        let whole = |row: &&String| row.trim().ends_with('│');
        assert!(!inside.is_empty() && inside.iter().all(whole), "{rows:#?}");
    }
}

/// They are held together for the wrapping only.
#[test]
fn blanks_a_paragraph_begins_with_are_blanks_on_every_line() {
    let lines = broken("      tea and\u{a0}coffee", 4);
    assert_eq!(lines, ["    ", " tea", "and ", "coff", "ee"]);
}

/// A window whose words scroll, with `from` as how far they are.
fn scrolling(from: &mut usize) -> Form<'_> {
    let paragraph = |text: &str| (text.to_owned(), Style::new());
    Form {
        width: 24,
        title: "Terms",
        footer: "Esc",
        parts: vec![
            Part::Scrolled(
                vec![
                    paragraph("one and two and three and four"),
                    paragraph(""),
                    paragraph("five and six and seven and eight"),
                ],
                from,
            ),
            Part::Gap,
            Part::Buttons(vec![Pill::with_focus("[Go]", HitId::ReportSubmit, true)]),
        ],
    }
}

/// The rows of that window on a screen of this height, and how far its words are then.
fn scrolled(height: u16, mut from: usize, news: &str) -> (Vec<String>, usize) {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(60, height)).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            let mut form = scrolling(&mut from);
            form.parts.push(Part::News(News {
                text: news.to_owned(),
                role: Role::Muted,
                kept: 0,
            }));
            draw_form(frame, &mut app, area, form);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..height)
        .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    (rows, from)
}

#[test]
fn words_with_no_room_scroll_line_by_line_and_say_so() {
    let at = |height, from| scrolled(height, from, "");
    let (rows, from) = at(20, 7);
    let whole = [
        " one and two and",
        " three and four",
        "",
        " five and six and",
        " seven and eight",
        "",
        " [Go]",
    ];
    assert_eq!((inside(&rows), from), (whole.to_vec(), 0));
    assert!(!rows.concat().contains("scroll"));
    // Without its blank rows all of it is still there.
    let (rows, from) = at(8, 7);
    assert_eq!((inside(&rows)[1], from), (" three and four", 0));
    assert!(!rows.concat().contains("scroll"));

    let (rows, from) = at(6, 0);
    let shown = [" one and two and", " three and four     ▼", " [Go]"];
    assert_eq!((inside(&rows), from), (shown.to_vec(), 0));
    assert!(rows.concat().contains("↑↓ scroll · Esc"));
    let (rows, _) = at(6, 2);
    let shown = ["                    ▲", " five and six and   ▼", " [Go]"];
    assert_eq!(inside(&rows), shown);
    // No further than to the end.
    let (rows, from) = at(6, 9);
    let shown = [" five and six and   ▲", " seven and eight", " [Go]"];
    assert_eq!((inside(&rows), from), (shown.to_vec(), 3));
}

/// With one row for them there is one place for the marks, and both ways to go.
#[test]
fn words_that_scroll_on_a_single_row_say_where_there_are_more() {
    for (from, shown, stays) in [
        (0, " one and two and    ▼", 0),
        (1, " three and four     ↕", 1),
        (3, " five and six and   ↕", 3),
        (4, " seven and eight    ▲", 4),
        (9, " seven and eight    ▲", 4),
    ] {
        let (rows, from) = scrolled(6, from, "Really?");
        let rows = inside(&rows);
        assert_eq!(
            (&rows[..], from),
            (&[shown, " [Go]", " Really?"][..], stays)
        );
    }
}
