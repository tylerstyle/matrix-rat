//! What is asked before something is done: where a computer names a key or a click, a phone asks for
//! a tap, as it has no Del key; and what is lost with a room comes right after the keys. (What is
//! asked before somebody is ignored names neither, and is not looked at.) One of the tests looks at
//! the questions of the addresses and of the keywords, too.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::question::About;
use crate::manage::{OnTop, SettingSubview, confirm_keys};
use crate::matrix::RoomDetails;
use crate::modal::Modal;
use crate::ui::roominfo::tests::full_settings_details;

/// Also the questions that Enter or a click answers on a computer.
#[test]
fn every_question_about_a_room_asks_for_a_tap_on_a_phone() {
    use crate::model::RoomKind::{Invite, Knock, Person, Room};
    let bob = || "@bob:example.org".to_owned();
    for (kind, leave) in [
        (Room, "Tap again to leave, Esc to stay"),
        (Person, "Tap again to leave, Esc to stay"),
        (Invite, "Tap again to decline, Esc to keep it"),
        (Knock, "Tap again to withdraw, Esc to keep waiting"),
    ] {
        let info = InfoPopup::new("!room:example.org", "Room", kind);
        let tap = confirm_prompt(&info, &Confirm::Leave, true);
        assert_eq!(confirm_keys(&tap), leave);
        for confirm in [
            Confirm::Leave,
            Confirm::Remove(bob()),
            Confirm::DeclineKnock(bob()),
            Confirm::Unban(bob()),
            Confirm::NewChat(bob()),
            Confirm::RemoveFromSpace("!space:example.org".into()),
            Confirm::RemoveChild("!child:example.org".into()),
        ] {
            let tap = confirm_prompt(&info, &confirm, true);
            assert!(tap.starts_with("Tap again to "), "{tap}");
            let key = confirm_prompt(&info, &confirm, false);
            let (name, rest) = key.split_once(' ').unwrap();
            assert!(matches!(name, "Enter" | "Del" | "Click"), "{key}");
            assert_eq!(tap, format!("Tap {rest}"));
        }
    }
    let mut space = InfoPopup::new("!space:example.org", "Team", Room);
    space.space = true;
    assert_eq!(
        confirm_prompt(&space, &Confirm::Leave, true),
        "Tap again to leave, Esc to stay · the rooms in it are not left"
    );
}

/// The keys as without it, then what is lost, and only then what else there is to know: in a
/// room, a chat and a space. Nothing is lost with an invitation or a request to join.
#[test]
fn what_is_lost_with_a_room_comes_right_after_the_keys() {
    use crate::model::RoomKind::{Invite, Knock, Person, Room};
    let lost = Some("1 draft is lost");
    for (kind, is_space, more) in [
        (Room, false, "this device forgets the room"),
        (Person, false, "this device forgets the room"),
        (Room, true, "the rooms in it are not left"),
    ] {
        let mut info = InfoPopup::new("!room:example.org", "Room", kind);
        info.space = is_space;
        let keys = "Enter again to leave, Esc to stay";
        for (older_rooms, older) in [(false, ""), (true, " · its older versions are left, too")] {
            info.details = Some(RoomDetails {
                older_rooms,
                ..RoomDetails::default()
            });
            assert_eq!(
                info.leave_confirm(lost, false),
                format!("{keys} · 1 draft is lost{older} · {more}")
            );
            assert_eq!(
                info.leave_confirm(None, false),
                format!("{keys}{older} · {more}")
            );
        }
    }
    for kind in [Invite, Knock] {
        let info = InfoPopup::new("!room:example.org", "Room", kind);
        let words = info.leave_confirm(lost, false);
        assert_eq!(words, info.leave_confirm(None, false));
    }
}

#[test]
fn touch_confirm_questions_never_mention_del_at_41_cols() {
    use crate::keywords::KeywordsPopup;
    use crate::lineedit::LineEdit;
    use crate::matrix::{RoomKnockRequest, RoomMember, SpaceChild, SpaceDetails};
    use crate::platform::Platform;

    let check_screen = |label: &str, app: &mut App, expected: &str, allow_delete_word: bool| {
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buf = terminal.backend().buffer();
        let raw_lines: Vec<String> = (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        let joined = raw_lines
            .join(" ")
            .split(|c: char| c.is_whitespace() || matches!(c, '│' | '╭' | '╮' | '╰' | '╯'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains(expected),
            "{label}: missing expected touch prompt {expected:?}:\n{}",
            raw_lines.join("\n")
        );
        let question = crate::ui::question_words(app)
            .unwrap_or_else(|| panic!("{label}: question_words was None"));
        assert!(
            question.starts_with("Tap again"),
            "{label}: question_words={question:?} did not start with 'Tap again'"
        );
        let has_del_token = raw_lines.iter().any(|line| {
            line.split(|c: char| !c.is_alphanumeric())
                .any(|word| word == "Del")
        });
        assert!(
            !has_del_token,
            "{label}: standalone 'Del' appeared on phone screen:\n{}",
            raw_lines.join("\n")
        );
        if !allow_delete_word {
            assert!(
                !joined.contains("Del"),
                "{label}: 'Del' appeared on phone screen:\n{}",
                raw_lines.join("\n")
            );
        }

        // Desktop counterpart without key bar keeps the Del wording.
        app.set_key_bar(false);
        let desktop = crate::ui::question_words(app)
            .unwrap_or_else(|| panic!("{label}: desktop question_words was None"));
        assert!(
            desktop.starts_with("Del "),
            "{label}: desktop question_words={desktop:?} did not start with 'Del '"
        );
    };

    // 1. Confirm::Remove (member removal)
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.members = vec![RoomMember {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            role: crate::matrix::MemberRole::User,
            power_level: 0,
            invited: false,
            banned: false,
            own: false,
            removable: true,
            bannable: true,
            unbannable: false,
            role_editable: false,
        }];
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Member(0)))
            .expect("member row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::Remove("@bob:example.org".into()))));
        check_screen(
            "Confirm::Remove",
            &mut app,
            "Tap again to remove, Esc to keep",
            false,
        );
    }

    // 2. Confirm::Unban (banned member)
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.members = vec![RoomMember {
            user_id: "@mallory:example.org".into(),
            name: "Mallory".into(),
            role: crate::matrix::MemberRole::User,
            power_level: 0,
            invited: false,
            banned: true,
            own: false,
            removable: false,
            bannable: false,
            unbannable: true,
            role_editable: false,
        }];
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Member(0)))
            .expect("banned member row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::Unban(
            "@mallory:example.org".into(),
        ))));
        check_screen(
            "Confirm::Unban",
            &mut app,
            "Tap again to unban, Esc to keep",
            false,
        );
    }

    // 3. Confirm::RemoveChild (space child)
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!space:example.org", "Team", crate::model::RoomKind::Room);
        info.space = true;
        let mut details = full_settings_details();
        details.space = Some(SpaceDetails {
            children: vec![SpaceChild {
                room_id: "!child:example.org".into(),
                name: "General".into(),
                joined: true,
                space: false,
                suggested: false,
                via: vec!["example.org".into()],
            }],
            more: false,
            can_edit: true,
            names_error: None,
        });
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Child(0)))
            .expect("child row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::RemoveChild(
            "!child:example.org".into(),
        ))));
        check_screen(
            "Confirm::RemoveChild",
            &mut app,
            "Tap again to remove, Esc to keep",
            false,
        );
    }

    // 4. Confirm::DeclineKnock
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@carol:example.org".into(),
            name: "Carol".into(),
            reason: Some("Let me in".into()),
            acceptable: true,
            declinable: true,
            bannable: true,
        }];
        info.details = Some(details);
        let rows = info.rows();
        info.selected = rows
            .iter()
            .position(|r| matches!(r, InfoRow::KnockRequest(0)))
            .expect("knock row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Row(Confirm::DeclineKnock(
            "@carol:example.org".into(),
        ))));
        check_screen(
            "Confirm::DeclineKnock",
            &mut app,
            "Tap again to decline, Esc to keep",
            false,
        );
    }

    // 5. RoomInfo Addresses local-alias delete confirmation
    {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        info.details = Some(full_settings_details());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Address("#local:example.org".into())));
        check_screen("About::Address", &mut app, "Tap again to confirm.", true);
    }

    // 6. Keywords removal confirmation
    {
        let mut app = App::demo();
        let mut popup = KeywordsPopup::new(Some((vec!["alpha".into(), "beta".into()], 2)));
        popup.place.selected = 1;
        app.modal = Some(Modal::Keywords(popup));
        app.set_window_asks(Some(About::Keyword("beta".into())));
        check_screen(
            "About::Keyword",
            &mut app,
            "Tap again to remove, Esc to keep",
            false,
        );
    }
}
