use std::collections::BTreeSet;

use super::lay::{EmoteView, Lay, lay_all};
use super::row::{DOT, Row};
use crate::action::Action;
use crate::dates::Dates;
use crate::images::{Graphics, ImageStore};
use crate::matrix::EmoteCatalog;
use crate::model::{Message, Room, SendState, demo_rooms};
use crate::text::width;
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::hit::HitId;

pub(super) const BLOB: &str = "mxc://example.org/blob";
pub(super) const PARTY: &str = "mxc://example.org/party";

/// A message by `sender`, a name, from the account `id`.
pub(super) fn by(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: body.into(),
        sender: sender.into(),
        sender_id: Some(id.into()),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        ..Message::default()
    }
}

/// The name each sender's header shows, and its colour.
pub(super) fn headers(rows: &[Row]) -> Vec<(String, Option<ratatui::style::Color>)> {
    rows.iter()
        .filter(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
        .map(|row| {
            let name = &row.line.spans[1];
            (name.content.to_string(), name.style.fg)
        })
        .collect()
}

/// Whether `row` starts with the dot of a further message of a run.
pub(super) fn dotted(row: &Row) -> bool {
    row.line
        .spans
        .first()
        .is_some_and(|span| span.content == DOT)
}

/// The rows of the message at `i`.
pub(super) fn rows_of(rows: &[Row], i: usize) -> Vec<&Row> {
    rows.iter().filter(|row| row.source == i).collect()
}

/// The text of row `y` of the buffer, columns `from..to`.
pub(super) fn row_text(buffer: &ratatui::buffer::Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to)
        .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
        .collect()
}

/// A row's spans were drawn by ratatui's `Line`, which moves on by `Span::width`:
/// after "لا" (two cells drawn, one column by that count) a link began a column
/// early, over the space before it and left of where its clicks were taken (found
/// in review).
#[test]
fn a_link_after_arabic_text_is_drawn_where_it_is_clicked() {
    let mut app = crate::app::App::demo();
    let open = app.open_index().expect("a room is open");
    let messages = &mut app.rooms[open].messages;
    messages.push(by(
        "@alice:example.org",
        "alice",
        "لا لا https://example.com/x and on",
    ));
    let msg = messages.len() - 1;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let link = app
        .hits
        .rect_of(HitId::Link(msg, 0))
        .expect("the link's place");
    let buffer = terminal.backend().buffer().clone();
    assert_eq!(
        row_text(&buffer, link.y, link.x, link.x + link.width),
        "https://example.com/x"
    );
    let before = row_text(&buffer, link.y, 0, link.x);
    assert!(before.ends_with("لا لا "), "{before:?}");
    let after = row_text(&buffer, link.y, link.x + link.width, 80);
    assert!(after.starts_with(" and on"), "{after:?}");
}

// ----- dates beside the times ---------------------------------------------------

/// Today in the tests of dates: a Wednesday.
const TODAY: jiff::civil::Date = jiff::civil::Date::constant(2026, 12, 16);

/// A message of `sender`'s at `time` on `date`; its day told apart as the worker
/// tells it, on `TODAY`.
fn dated(sender: &str, time: &str, date: jiff::civil::Date, body: &str) -> Message {
    Message {
        time: time.into(),
        day: crate::dates::day_line(date, TODAY),
        date: Some(date),
        ..by(&format!("@{sender}:example.org"), sender, body)
    }
}

/// The text of each row of `room`, laid out `width` wide with `dates`.
fn dated_rows(room: &Room, width: usize, dates: Dates) -> Vec<String> {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let emotes = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored: &BTreeSet::new(),
    };
    let lay = Lay::new(width, &theme, None, &images, None, &emotes).with_dates(dates);
    lay_all(room, &lay)
        .rows
        .iter()
        .map(|row| row.line.to_string())
        .collect()
}

fn on(today: jiff::civil::Date, style: crate::dates::DateStyle) -> Dates {
    Dates { style, today }
}

/// The four kinds of day: today, yesterday, this year, and a year ago or longer.
fn four_days() -> Room {
    let mut room = demo_rooms().remove(0);
    room.messages = vec![
        dated(
            "alice",
            "09:30",
            jiff::civil::date(2025, 12, 16),
            "a year ago",
        ),
        dated("bob", "18:05", jiff::civil::date(2026, 11, 3), "last month"),
        dated(
            "carol",
            "21:10",
            jiff::civil::date(2026, 12, 15),
            "yesterday",
        ),
        dated("dave", "08:00", TODAY, "this morning"),
    ];
    room
}

/// The header rows (`● name …`) among `rows`.
fn header_rows(rows: &[String]) -> Vec<&str> {
    rows.iter()
        .map(String::as_str)
        .filter(|row| row.starts_with("● "))
        .collect()
}

#[test]
fn headers_of_earlier_days_show_the_date_and_todays_the_time_only() {
    use crate::dates::DateStyle;
    let rows = dated_rows(&four_days(), 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(
        header_rows(&rows),
        [
            // Twelve months back: the year, in four digits.
            "● alice  09:30 - 16 Dec 2025",
            "● bob  18:05 - 3 Nov",
            // Yesterday is a date too, not "Yesterday".
            "● carol  21:10 - 15 Dec",
            "● dave  08:00",
        ],
        "{rows:#?}"
    );
    // The day lines are as they were.
    for day in [
        " Tue 16 Dec 2025 ",
        " Tue 3 Nov 2026 ",
        " Yesterday ",
        " Today ",
    ] {
        assert!(
            rows.iter()
                .any(|row| row.starts_with('─') && row.contains(day)),
            "{day}: {rows:#?}"
        );
    }
}

/// The worker names a message's day on its own day, and names it again only when
/// the room changes: after midnight its words can be a day behind, and two
/// messages can share words but not a day, or a day but not words. Days are told
/// apart by their dates.
#[test]
fn days_are_told_apart_by_their_dates_not_by_the_workers_words() {
    use crate::dates::DateStyle;
    let yesterday = TODAY.yesterday().unwrap();
    // Named before midnight: "Today", though it is yesterday's now.
    let mut evening = dated("alice", "23:50", yesterday, "good night");
    evening.day = "Today".into();
    let mut late = dated("alice", "23:55", yesterday, "really");
    late.day = "Yesterday".into();
    let morning = dated("alice", "00:10", TODAY, "good morning");
    assert_eq!(morning.day, "Today");
    let mut room = demo_rooms().remove(0);
    room.messages = vec![evening, late, morning];
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    let lines: Vec<&str> = rows
        .iter()
        .map(String::as_str)
        .filter(|row| row.starts_with('─'))
        .collect();
    assert_eq!(lines.len(), 2, "{rows:#?}");
    assert!(lines[0].contains(" Yesterday "), "{rows:#?}");
    assert!(lines[1].contains(" Today "), "{rows:#?}");
    // One header for the two of yesterday, one for this morning's.
    assert_eq!(
        header_rows(&rows),
        ["● alice  23:50 - 15 Dec", "● alice  00:10"],
        "{rows:#?}"
    );
}

/// Ours, waiting to go out (offline, say) since before midnight: the SDK dates it
/// when it was written, so it shows the time only that day, and the date once the
/// day is over; once sent, it is dated when it went out (see the reuse test).
#[test]
fn a_message_waiting_to_go_out_over_midnight_is_dated_when_it_was_written() {
    use crate::dates::DateStyle;
    use crate::model::ItemRef;
    let tomorrow = TODAY.tomorrow().unwrap();
    let mut echo = dated("alice", "23:59", TODAY, "sent offline");
    echo.state = SendState::Sending;
    echo.item = Some(ItemRef::Transaction("t1".into()));
    let mut room = demo_rooms().remove(0);
    room.messages = vec![echo];
    let line = |rows: &[String]| {
        rows.iter()
            .find(|row| row.starts_with('─'))
            .cloned()
            .unwrap_or_default()
    };
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  23:59"], "{rows:#?}");
    assert!(line(&rows).contains(" Today "), "{rows:#?}");
    let rows = dated_rows(&room, 60, on(tomorrow, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  23:59 - 16 Dec"], "{rows:#?}");
    assert!(line(&rows).contains(" Yesterday "), "{rows:#?}");
    // Sent at five past: the sent message takes its place.
    let mut sent = dated("alice", "00:05", tomorrow, "sent offline");
    sent.item = Some(ItemRef::Event("$sent".into()));
    room.messages = vec![sent];
    let rows = dated_rows(&room, 60, on(tomorrow, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  00:05"], "{rows:#?}");
    assert!(line(&rows).contains(" Today "), "{rows:#?}");
}

/// agy's L1: without a time, the date stands alone (no dash), and with neither
/// nothing follows the name.
#[test]
fn a_header_without_a_time_has_its_date_alone_or_nothing_after_the_name() {
    use crate::dates::DateStyle;
    let yesterday = TODAY.yesterday().unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![dated("alice", "", yesterday, "timeless")];
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice  15 Dec"], "{rows:#?}");
    room.messages[0].date = None;
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
    assert_eq!(header_rows(&rows), ["● alice"], "{rows:#?}");
}

#[test]
fn each_date_style_writes_the_headers_its_own_way() {
    use crate::dates::DateStyle;
    let room = four_days();
    let headers = |style| {
        let rows = dated_rows(&room, 60, on(TODAY, style));
        header_rows(&rows)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        headers(DateStyle::Off),
        [
            "● alice  09:30",
            "● bob  18:05",
            "● carol  21:10",
            "● dave  08:00"
        ]
    );
    assert_eq!(
        headers(DateStyle::Dotted),
        [
            "● alice  09:30 - 16.12.25",
            "● bob  18:05 - 03.11.26",
            "● carol  21:10 - 15.12.26",
            "● dave  08:00"
        ]
    );
    assert_eq!(
        headers(DateStyle::Iso),
        [
            "● alice  09:30 - 2025-12-16",
            "● bob  18:05 - 2026-11-03",
            "● carol  21:10 - 2026-12-15",
            "● dave  08:00"
        ]
    );
    assert_eq!(
        headers(DateStyle::Us),
        [
            "● alice  09:30 - 12/16/25",
            "● bob  18:05 - 11/03/26",
            "● carol  21:10 - 12/15/26",
            "● dave  08:00"
        ]
    );
    // The day lines do not follow the style.
    let rows = dated_rows(&room, 60, on(TODAY, DateStyle::Iso));
    assert!(rows.iter().any(|row| row.contains(" Tue 3 Nov 2026 ")));
}

#[test]
fn a_narrow_row_drops_the_date_before_the_time() {
    use crate::dates::DateStyle;
    let mut room = demo_rooms().remove(0);
    room.messages = vec![dated(
        "alice",
        "09:30",
        jiff::civil::date(2025, 12, 16),
        "a year ago",
    )];
    // "● alice  09:30 - 16 Dec 2025" is 28 columns, "● alice  09:30" 14, and
    // "● alice" 7: the date goes first, then the time, never a part of either.
    for cols in 7..=40 {
        let rows = dated_rows(&room, cols, on(TODAY, DateStyle::DayMonth));
        let header = header_rows(&rows)[0];
        assert!(width(header) <= cols, "{cols}: {header:?}");
        let expected = match cols {
            28.. => "● alice  09:30 - 16 Dec 2025",
            14..28 => "● alice  09:30",
            _ => "● alice",
        };
        assert_eq!(header, expected, "{cols}");
    }
}

/// The text of the header row of `sender` on the screen, from its dot to the
/// chat's border.
fn header_on_screen(buffer: &ratatui::buffer::Buffer, sender: &str) -> String {
    let area = buffer.area;
    (0..area.height)
        .map(|y| row_text(buffer, y, 0, area.width))
        .find_map(|row| {
            let at = row.find(&format!("● {sender}"))?;
            let rest = &row[at..];
            let inside = rest.split(['│', '┃', '║']).next().unwrap_or(rest);
            Some(inside.trim_end().to_owned())
        })
        .unwrap_or_else(|| panic!("no header of {sender}"))
}

fn screen(app: &mut crate::app::App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

/// The demo with its open room holding `messages`, on a clock that says `today`.
fn dated_app(today: jiff::civil::Date, messages: Vec<Message>) -> crate::app::App {
    let mut app = crate::app::App::demo();
    app.date_clock = crate::dates::Clock::Fixed(today);
    app.on_tick();
    let open = app.open_index().expect("a room is open");
    app.rooms[open].messages = messages;
    app.timeline_rev += 1;
    app
}

/// agy's note on `matrix/rooms/reuse.rs`: a message of today's is one of yesterday's
/// at midnight, with no new message and no restart; its day line says so too,
/// whatever the worker labelled it with the day before.
#[test]
fn at_midnight_todays_messages_get_their_date_without_a_restart() {
    let mut app = dated_app(TODAY, vec![dated("alice", "23:50", TODAY, "good night")]);
    let before = screen(&mut app, 80, 24);
    assert_eq!(header_on_screen(&before, "alice"), "● alice  23:50");
    let rows: Vec<String> = (0..24).map(|y| row_text(&before, y, 0, 80)).collect();
    assert!(
        rows.iter().any(|row| row.contains("─ Today ─")),
        "{rows:#?}"
    );

    // The clock goes on; the tick sees the new day and asks for a frame.
    app.date_clock = crate::dates::Clock::Fixed(TODAY.tomorrow().unwrap());
    app.take_dirty();
    app.on_tick();
    assert!(app.take_dirty(), "a new day is drawn");
    app.on_tick();
    assert!(!app.take_dirty(), "only once");
    let after = screen(&mut app, 80, 24);
    assert_eq!(header_on_screen(&after, "alice"), "● alice  23:50 - 16 Dec");
    let rows: Vec<String> = (0..24).map(|y| row_text(&after, y, 0, 80)).collect();
    assert!(
        rows.iter().any(|row| row.contains("─ Yesterday ─")),
        "{rows:#?}"
    );
    assert!(!rows.iter().any(|row| row.contains(" Today ")), "{rows:#?}");
}

/// At 80x24 the date fits beside a long name; in a narrower window the date goes
/// and the time stays; narrower still, the name alone.
#[test]
fn the_date_goes_first_in_a_narrow_window() {
    let long = "Bartholomew Longname";
    let message = || {
        vec![Message {
            sender: long.into(),
            ..dated(
                "bart",
                "09:30",
                jiff::civil::date(2025, 12, 16),
                "a year ago",
            )
        }]
    };
    let mut app = dated_app(TODAY, message());
    let header = header_on_screen(&screen(&mut app, 80, 24), long);
    assert_eq!(header, format!("● {long}  09:30 - 16 Dec 2025"));
    let mut app = dated_app(TODAY, message());
    let header = header_on_screen(&screen(&mut app, 40, 12), long);
    assert_eq!(header, format!("● {long}  09:30"));
    let mut app = dated_app(TODAY, message());
    let header = header_on_screen(&screen(&mut app, 28, 12), long);
    assert!(
        !header.contains(':') && !header.contains("Dec"),
        "{header:?}"
    );
}

#[test]
fn the_date_style_setting_cycles_is_saved_and_redraws_the_headers() {
    use crate::modal::Setting;
    let dir = std::env::temp_dir().join(format!("matrix-rat-dates-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    let yesterday = jiff::civil::date(2026, 12, 15);
    let mut app = dated_app(TODAY, vec![dated("carol", "21:10", yesterday, "hi")]);
    app.set_config_file(&file);
    assert_eq!(app.setting_value(Setting::DateStyle), "16 Dec");
    assert_eq!(
        header_on_screen(&screen(&mut app, 80, 24), "carol"),
        "● carol  21:10 - 15 Dec"
    );
    for (label, saved, header) in [
        ("16.12.25", "dd.mm.yy", "● carol  21:10 - 15.12.26"),
        ("2025-12-16", "iso", "● carol  21:10 - 2026-12-15"),
        ("12/16/25", "us", "● carol  21:10 - 12/15/26"),
        ("off", "off", "● carol  21:10"),
        ("16 Dec", "day-month", "● carol  21:10 - 15 Dec"),
    ] {
        app.perform(Action::Setting(Setting::DateStyle));
        assert_eq!(app.setting_value(Setting::DateStyle), label);
        assert!(app.toast.as_ref().unwrap().0.contains(label));
        let config = crate::config::Config::load(&file).unwrap();
        assert_eq!(config.date_style.name(), saved);
        assert_eq!(header_on_screen(&screen(&mut app, 80, 24), "carol"), header);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
