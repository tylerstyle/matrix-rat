//! What is asked before a role is given: it is there with the whole of the chosen role, or not at
//! all. Also the window's title with the name of a person, in any number of columns. How a ban is
//! asked for is looked at in `ui/tests/moderation.rs`.

use super::{
    RoleQuestion, RoleRows, draw_role_chooser, last_admin, raise_words, role_lines, title_naming,
};
use crate::app::App;
use crate::app::question::About;
use crate::manage::{InfoPopup, OnTop, RoleChooser};
use crate::matrix::RoomMember;
use crate::modal::Modal;
use crate::person::{Own, Person};
use crate::text::width;
use crate::ui::hit::HitId;
use crate::ui::row_words::wrap_words;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// However few rows the list of roles has: whoever is asked whether to give up the last
/// admin reads the whole of the role they choose.
#[test]
fn the_last_admin_is_asked_beside_the_whole_of_the_role_they_choose() {
    const WIDTH: u16 = 30;
    let me = RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        power_level: 100,
        own: true,
        ..RoomMember::default()
    };
    let own = Own {
        creator: true,
        level: 100,
        admins: 1,
    };
    let mut chooser = RoleChooser::new(&Person::from_member(&me, true), own);
    for (label, chosen) in [("Guard", 1), ("Guard of the house and all its rooms", 2)] {
        chooser.options = vec![(100, "Admin"), (50, label), (0, "Member")];
        chooser.selected = 1;
        let lines = role_lines(&chooser, WIDTH.into());
        let own: Vec<&String> = lines
            .iter()
            .filter(|it| it.0 == 1)
            .map(|it| &it.1)
            .collect();
        assert_eq!(own.len(), chosen);
        let mut asked = Vec::new();
        for rows in 0..=8 {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            info.on_top = OnTop::Roles(chooser.clone());
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::LastAdmin {
                user_id: me.user_id.clone(),
                level: 50,
            }));
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, 10)).unwrap();
            let theme = app.theme.clone();
            let mut list = chooser.clone();
            let hit = HitId::UserInfoRoleOption;
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let question = RoleQuestion::open(&app, WIDTH.into());
                    let rows = RoleRows::new(&list, WIDTH.into(), rows, question.as_ref());
                    draw_role_chooser(frame, &mut app, &theme, area, rows, &mut list, hit);
                })
                .unwrap();
            app.question_frame_done();
            if app.question().is_none() {
                continue;
            }
            asked.push(rows);
            let text = terminal.backend().to_string();
            assert!(text.contains(last_admin(false)), "{rows}\n{text}");
            for line in &own {
                assert!(text.contains(line.as_str()), "{rows}\n{text}");
            }
        }
        assert_eq!(asked, (chosen + 1..=8).collect::<Vec<_>>(), "{label}");
    }
}

/// The name comes first, then the beginning of the ID, then which window it is: each as far as
/// the columns go, and never more of them than there are.
#[test]
fn a_title_names_somebody_in_any_number_of_columns() {
    let title = |name: &str, room: usize| title_naming("Room info", name, "@bob:example.org", room);
    for (name, room, expected) in [
        ("Bob", 80, "Room info · Bob (@bob:example.org)"),
        ("Bob", 34, "Room info · Bob (@bob:example.org)"),
        ("Bob", 33, "Room info · Bob (@bob:example.o…)"),
        ("Bob", 30, "Room info · Bob (@bob:exampl…)"),
        ("Bob", 29, "Bob (@bob:example.org)"),
        ("Bob", 18, "Bob (@bob:exampl…)"),
        ("Bob", 17, "Bob"),
        ("Bob", 2, "B…"),
        (
            "Bob of the seven rivers",
            30,
            "Bob of the sev… (@bob:exampl…)",
        ),
        ("Bob of the seven rivers", 20, "Bob of the seven ri…"),
        ("", 30, "Room info · @bob:example.org"),
        ("", 20, "@bob:example.org"),
        ("@bob:example.org", 80, "Room info · @bob:example.org"),
    ] {
        assert_eq!(title(name, room), expected, "{name:?} {room}");
    }
    for name in [
        "Bob",
        "",
        "日本語のとても長い名前です",
        "B\u{202e}ob\tof\nthe rats",
    ] {
        for room in 0..90 {
            let title = title(name, room);
            assert!(width(&title) <= room, "{name:?} {room}: {title}");
            assert!(!title.contains(['\u{202e}', '\n', '\t']), "{room}");
        }
    }
}

/// However many rows there are, and however long a role is: the question moves no role, and
/// it is there with all of its words beside the whole of the chosen one, or not at all.
#[test]
fn what_a_role_asks_moves_none_and_is_whole_or_not_there() {
    let who = RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        ..RoomMember::default()
    };
    let own = Own {
        creator: false,
        level: 100,
        admins: 1,
    };
    let mut chooser = RoleChooser::new(&Person::from_member(&who, false), own);
    let mut seen = [0; 2];
    for label in [
        "Moderator",
        "Moderator of the house and all of its many rooms",
    ] {
        chooser.options = vec![(100, "Admin"), (50, label), (0, "Default")];
        for (selected, room, for_good) in (0..3)
            .flat_map(|it| (12..=80).map(move |room| (it, room)))
            .flat_map(|(it, room)| [false, true].map(|for_good| (it, room, for_good)))
        {
            chooser.selected = selected;
            let lines = role_lines(&chooser, room);
            let chosen = lines.iter().filter(|it| it.0 == selected).count();
            let question = RoleQuestion {
                lines: wrap_words(&raise_words(100, for_good, false), room),
                is_heading: false,
            };
            let words = question.lines.len();
            for most in 0..=12 {
                let at = format!("{label} {selected}, {room} columns, {most} rows, {words}");
                let quiet = RoleRows::new(&chooser, room, most, None);
                let asks = RoleRows::new(&chooser, room, most, Some(&question));
                assert!(quiet.all() <= most, "{at}: {quiet:?}");
                assert!(asks.all() <= most + 1, "{at}: {asks:?}");
                assert_eq!(asks.options, quiet.options, "{at}");
                let has_room = quiet.options >= chosen && quiet.options + words <= most + 1;
                assert_eq!(asks.asked, if has_room { words } else { 0 }, "{at}");
                if !has_room {
                    assert_eq!(asks, quiet, "{at}");
                }
                seen[usize::from(has_room)] += 1;
            }
        }
    }
    assert!(seen.iter().all(|it| *it > 100), "{seen:?}");
}
