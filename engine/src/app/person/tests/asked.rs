//! What is asked before something is done to somebody, and the reason or the role that is given
//! with it: the words say whom it is about and what it does, in low and narrow windows too, and
//! what was opened for one person is not done to another. Also when nothing is asked, and when a
//! question ends by itself.

use super::*;
use crate::app::NOT_CONNECTED;

/// Where the open window is.
fn window(seat: &Seat) -> Rect {
    let last_row = seat.app.hits.last_rect_of(HitId::PopupEscape).unwrap();
    // (The key bar has such a target, too.)
    let is_window = |(at, target): &&(Rect, HitId)| {
        *target == HitId::Overlay && at.bottom() == last_row.bottom()
    };
    seat.app.hits.entries().iter().find(is_window).unwrap().0
}

/// What the row `y` of the screen says between the edges of the open window.
fn window_row(seat: &Seat, y: u16) -> String {
    let (screen, at) = (seat.terminal.backend().buffer(), window(seat));
    let columns = at.x + 1..at.right() - 1;
    columns.map(|x| screen[(x, y)].symbol()).collect()
}

/// The words inside the open window, whatever rows they stand in.
fn words_in_window(seat: &Seat) -> String {
    let at = window(seat);
    let rows: Vec<String> = (at.y + 1..at.bottom() - 1)
        .map(|y| window_row(seat, y))
        .collect();
    let rows = rows.join(" ");
    let words: Vec<&str> = rows.split_whitespace().collect();
    words.join(" ")
}

/// The title of the open window.
fn title(seat: &Seat) -> String {
    let row = window_row(seat, window(seat).y);
    row.trim_end_matches('─').trim().to_owned()
}

/// Before somebody becomes an admin, or gets a role that we could not take back, it is asked
/// once more: with the key and with a tap, in both windows, on phones as in terminals, and
/// with words that are true. Nothing moves away from under the second tap.
#[test]
fn it_is_asked_before_somebody_becomes_an_admin_or_as_high_as_we_are() {
    const ADMIN: &str = "again to make them an admin.";
    const MODERATOR: &str = "again to make them a moderator.";
    const DEFAULT: &str = "again to give them this role.";
    const FOR_GOOD: &str = "You cannot take this back.";
    let creator = |level| Own {
        creator: true,
        level,
        admins: 1,
    };
    let of_level = |level| Own {
        creator: false,
        level,
        admins: 1,
    };
    for (own, now, role, asks) in [
        // An admin can lower a moderator again, but no other admin.
        (of_level(100), 0, 50, None),
        (of_level(100), 50, 0, None),
        (of_level(100), 0, 100, Some((ADMIN, true))),
        (of_level(150), 0, 100, Some((ADMIN, false))),
        (of_level(150), 125, 100, Some((ADMIN, false))),
        (of_level(150), 125, 50, None),
        (of_level(50), 0, 50, Some((MODERATOR, true))),
        (of_level(75), 0, 50, None),
        (of_level(0), -5, 0, Some((DEFAULT, true))),
        // The creator of a room stands above everybody.
        (creator(i64::MAX), 0, 100, Some((ADMIN, false))),
        (creator(i64::MAX), 0, 50, None),
        (creator(i64::MAX), 100, 50, None),
    ] {
        for (place, tapped) in PLACES.iter().flat_map(|p| [false, true].map(|t| (*p, t))) {
            for size in [(100, 30), (80, 24), (36, 23), (41, 12), (100, 10)] {
                let what = format!("{own:?} {now} -> {role}, {place:?} {size:?} {tapped}");
                let mut seat = Seat::as_we_are(place, size, &bob(now), own);
                seat.app.set_key_bar(tapped);
                seat.draw();
                seat.open_roles();
                let options = &seat.roles().unwrap().options;
                let at = options.iter().position(|it| it.0 == role).unwrap();
                let words = format!("{} ({role})", options[at].1);
                let choose = |seat: &mut Seat| match tapped {
                    true => seat.tap(&words),
                    false => seat.key(KeyCode::Enter),
                };
                // (In a low window only the chosen one is on the screen.)
                if !tapped || !seat.text().contains(&words) {
                    let chosen = seat.roles().unwrap().selected;
                    let code = if at < chosen {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    };
                    for _ in 0..at.abs_diff(chosen) {
                        seat.key(code);
                    }
                }
                let line = |seat: &Seat| {
                    let text = seat.text();
                    text.lines().position(|line| line.contains(&words))
                };
                let before = line(&seat);
                choose(&mut seat);
                if let Some((question, for_good)) = asks {
                    let sent = seat.sent();
                    assert!(sent.is_empty(), "{what}: {sent:?}");
                    let text = words_in_window(&seat);
                    let key = if tapped { "Tap" } else { "Press Enter" };
                    let question = format!("{key} {question}");
                    assert!(text.contains(&question), "{what}\n{}", seat.text());
                    assert_eq!(text.contains(FOR_GOOD), for_good, "{what}\n{}", seat.text());
                    // No row of the list behind is under it: neither its words nor its target.
                    if for_good {
                        assert!(
                            text.contains(&format!("{question} {FOR_GOOD}")),
                            "{what}: {text}"
                        );
                    }
                    for (row, line) in seat.text().lines().enumerate() {
                        if ["again to", "back."].iter().any(|part| line.contains(part)) {
                            let at = |column| seat.app.hits.at_rect(column, row as u16);
                            let behind = (0..size.0).filter_map(at).find(|it| it.0.height == 1);
                            assert_eq!(behind, None, "{what}\n{}", seat.text());
                        }
                    }
                    // Whom it is about can be read wherever it is asked.
                    let title = title(&seat);
                    assert!(title.contains("Bob (@bob:"), "{what}\n{}", seat.text());
                    assert_eq!(line(&seat), before, "{what}\n{}", seat.text());
                    choose(&mut seat);
                }
                let sent = seat.sent();
                let level = match sent.as_slice() {
                    [MatrixCmd::Manage(ManageCmd::SetRole { level, user_id, .. })]
                        if user_id == BOB =>
                    {
                        *level
                    }
                    _ => panic!("{what}: {sent:?}\n{}", seat.text()),
                };
                assert_eq!(level, role, "{what}");
            }
        }
    }
}

/// Whoever is to get a role, to be removed, banned or not let in is named in the title while that
/// is asked or the reason is typed, with the beginning of their ID: also where two go by one name, where a
/// name is very long, and where the window has room for little else. Then the title is as it was.
#[test]
fn whoever_something_is_about_to_be_done_to_is_named_in_the_title() {
    let sizes = SIZES.into_iter().chain([(36, 23), (24, 12), (22, 9)]);
    let names = [
        ("Bob", "Bob"),
        ("Alice", "Alice"),
        ("Bartholomew of the seven long rivers and more", "Bartholom"),
        ("Bob\u{202e}\nof the rats", "Bob of the"),
        ("", "@bob:"),
    ];
    for (place, size) in PLACES
        .into_iter()
        .flat_map(|place| sizes.clone().map(move |size| (place, size)))
    {
        let steps = [
            (PersonStep::Role, Some(UserAction::Role)),
            (PersonStep::Remove, Some(UserAction::Kick)),
            (PersonStep::Ban, Some(UserAction::Ban)),
            (PersonStep::Decline, None),
            (PersonStep::BanKnock, None),
        ];
        for ((name, start), (step, action)) in names
            .into_iter()
            .flat_map(|name| steps.map(|step| (name, step)))
        {
            let what = format!("{name:?} {step:?} {place:?} {size:?}");
            let mut member = bob(0);
            member.name = name.into();
            let mut seat = Seat::at(place, size, &member);
            if action.is_none() {
                if place == Place::UserInfo {
                    continue;
                }
                seat.asks_to_join(&member);
            }
            let quiet = title(&seat);
            assert!(
                ["Room info", "User info"].contains(&&*quiet),
                "{what}: {quiet}"
            );
            match (place, action) {
                (Place::UserInfo, Some(action)) => seat.choose(action),
                _ => {
                    seat.app.person_pressed(step);
                    seat.draw();
                }
            }
            if step == PersonStep::Role {
                assert_eq!(title(&seat), quiet, "{what}");
                seat.key(KeyCode::Up);
                seat.key(KeyCode::Up);
                seat.key(KeyCode::Enter);
            }
            let asks = ui::question_words(&seat.app).is_some();
            // (The lowest window has no room for the question about a role.)
            if !matches!(step, PersonStep::Ban | PersonStep::BanKnock) && !asks {
                assert!(size.0 < 36, "{what}\n{}", seat.text());
                assert!(seat.sent().is_empty(), "{what}");
                continue;
            }
            let named = title(&seat);
            // (User info was opened with a name.)
            let start = match (name, place) {
                ("", Place::UserInfo) => "Bob",
                _ => start,
            };
            assert!(named.contains(start), "{what}: {named}\n{}", seat.text());
            if size.0 >= 36 {
                assert!(named.contains("@bob:"), "{what}: {named}\n{}", seat.text());
            }
            seat.key(KeyCode::Esc);
            assert_eq!(title(&seat), quiet, "{what}");
        }
    }
}

/// The question takes rows from the list behind, which then may go on where it ended before, and
/// say so in the hint. The roles stay where they are.
#[test]
fn the_roles_stay_where_they_are_wherever_the_list_behind_them_ends() {
    let mut moved = Vec::new();
    let mut asked = 0;
    for others in 0..3 {
        for (width, height) in (40..=50).flat_map(|w| (26..=34).map(move |h| (w, h))) {
            let mut seat = Seat::at(Place::RoomInfo, (width, height), &bob(0));
            let mut details = details(bob(0));
            for n in 0..others {
                details.members.push(RoomMember {
                    user_id: format!("@carol{n}:example.org"),
                    name: format!("Carol {n}"),
                    ..bob(0)
                });
            }
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            }));
            seat.draw();
            seat.open_roles();
            seat.key(KeyCode::Up);
            seat.key(KeyCode::Up);
            let line = |seat: &Seat| {
                let text = seat.text();
                text.lines().position(|line| line.contains("▸ Admin (100)"))
            };
            let before = line(&seat);
            seat.key(KeyCode::Enter);
            if ui::question_words(&seat.app).is_some() {
                asked += 1;
                if line(&seat) != before {
                    moved.push((others, width, height));
                }
            }
        }
    }
    assert_eq!(moved, [], "of {asked}");
    assert!(asked > 0);
}

/// It is asked about one role: whoever looks at another one is asked anew. What the question
/// says of taking it back holds as long as it stands there.
#[test]
fn the_question_before_a_role_is_about_that_role_and_true() {
    let own = |level| Own {
        creator: false,
        level,
        admins: 1,
    };
    for place in PLACES {
        let mut seat = Seat::as_we_are(place, (80, 24), &bob(50), own(100));
        seat.open_roles();
        seat.key(KeyCode::Up);
        seat.key(KeyCode::Enter);
        assert!(ui::question_words(&seat.app).is_some(), "{place:?}");
        for code in [KeyCode::Down, KeyCode::Up] {
            seat.key(code);
            assert_eq!(ui::question_words(&seat.app), None, "{place:?} {code:?}");
        }
        seat.key(KeyCode::Enter);
        assert!(seat.sent().is_empty(), "{place:?}");
        let asked = ui::question_words(&seat.app);
        assert!(asked.is_some(), "{place:?}");
        // The same news again: it stays. We have come to stand higher: that is another question.
        for (level, stays) in [(100, true), (150, false)] {
            seat.we_are(&bob(50), own(level));
            let asks = ui::question_words(&seat.app);
            assert_eq!(asks, asked.clone().filter(|_| stays), "{place:?} {level}");
        }
        seat.key(KeyCode::Enter);
        assert!(seat.sent().is_empty(), "{place:?}");
        let again = ui::question_words(&seat.app);
        assert!(again.is_some() && again != asked, "{place:?} {again:?}");
        // Esc takes it back with the list, and nothing was sent.
        seat.key(KeyCode::Esc);
        assert!(seat.roles().is_none(), "{place:?}");
        assert_eq!(ui::question_words(&seat.app), None, "{place:?}");
        assert!(seat.sent().is_empty(), "{place:?}");
        // The role they have is no change.
        seat.open_roles();
        seat.key(KeyCode::Enter);
        assert!(seat.roles().is_none(), "{place:?}");
        assert!(seat.sent().is_empty(), "{place:?}");
    }
}

/// The list behind the reason for a ban or the list of roles can have one row left: it shows
/// the one that is highlighted.
#[test]
fn whoever_is_highlighted_stays_in_sight_where_the_list_has_one_row() {
    for (place, row) in [
        (Place::RoomInfo, "› Bob"),
        (Place::UserInfo, "› Change role…"),
    ] {
        for size in [(100, 10), (100, 9), (41, 9)] {
            let mut seat = Seat::at(place, size, &bob(0));
            if place == Place::UserInfo {
                seat.choose(UserAction::Role);
            } else {
                seat.open_roles();
            }
            for code in [None, Some(KeyCode::Up), Some(KeyCode::Down)] {
                if let Some(code) = code {
                    seat.key(code);
                }
                let text = seat.text();
                assert!(seat.roles().is_some(), "{place:?} {size:?}\n{text}");
                assert!(text.contains(row), "{place:?} {size:?} {code:?}\n{text}");
            }
        }
    }
}

/// Whether the room is left without an admin goes by the level that is chosen: from 150 to
/// 100 it is not, and from there to a moderator's it is.
#[test]
fn the_last_admin_is_asked_only_before_there_is_none() {
    for (place, level) in PLACES
        .iter()
        .flat_map(|p| [150, 100].map(|level| (*p, level)))
    {
        let own = RoomMember {
            power_level: level,
            ..me()
        };
        for downs in 1..=2 {
            let mut seat = Seat::at(place, (80, 24), &own);
            seat.open_roles();
            for _ in 0..downs {
                seat.key(KeyCode::Down);
            }
            let chosen = seat.roles().and_then(RoleChooser::chosen).unwrap().0;
            seat.key(KeyCode::Enter);
            let asks = chosen < 100;
            assert_eq!(
                seat.sent().is_empty(),
                asks,
                "{place:?} {level} -> {chosen}"
            );
            assert_eq!(seat.text().contains("Last admin!"), asks, "{}", seat.text());
            if asks {
                seat.key(KeyCode::Enter);
                assert_eq!(seat.sent().len(), 1, "{place:?} {level} -> {chosen}");
            }
        }
    }
}

/// Where somebody else in the room goes by the same name, a question, a reason and a list of
/// roles in Room info say with the ID whom they are about.
#[test]
fn whom_it_is_about_is_told_by_the_id_where_two_have_one_name() {
    let namesake = |id: &str, name: &str| RoomMember {
        user_id: id.into(),
        name: name.into(),
        ..bob(0)
    };
    let request = |name: &str| RoomKnockRequest {
        user_id: "@bob:elsewhere.org".into(),
        name: name.into(),
        declinable: true,
        bannable: true,
        ..RoomKnockRequest::default()
    };
    let (plain, alt) = (KeyModifiers::NONE, KeyModifiers::ALT);
    for (code, mods) in [
        (KeyCode::Delete, plain),
        (KeyCode::Char('b'), alt),
        (KeyCode::Char('r'), alt),
        (KeyCode::Char('i'), alt),
    ] {
        for (other_member, other_request, twice) in [
            ("Bob", "Carol", true),
            ("Carol", "Bob", true),
            ("Carol", "Dave", false),
        ] {
            let mut details = details(bob(0));
            details
                .members
                .push(namesake("@bobby:example.org", other_member));
            details.knock_requests = vec![request(other_request)];
            let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
            seat.told(details);
            // (Not the title, which names whom it is about in any case.)
            let named = |seat: &Seat| {
                words_in_window(seat)
                    .matches("Bob (@bob:example.org)")
                    .count()
            };
            assert_eq!(named(&seat), 0, "{}", seat.text());
            seat.press(code, mods);
            assert_eq!(named(&seat) == 1, twice, "{code:?}\n{}", seat.text());
        }
    }
    // Whoever asks to join, too.
    let mut details = details(bob(0));
    details.knock_requests = vec![request("Bob")];
    let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
    seat.told(details);
    if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
        info.select(InfoRow::KnockRequest(0));
    }
    seat.key(KeyCode::Delete);
    assert!(
        seat.text().contains("Bob (@bob:elsewhere.org) will not"),
        "{}",
        seat.text()
    );
}

/// While a reason is typed or a role is chosen in Room info, the people around them come and
/// go: it is done to whom it was about, whose row it stays at.
#[test]
fn a_reason_or_a_role_is_for_whom_it_was_opened_for() {
    for (code, change) in [('b', Change::Ban), ('r', Change::SetRole)] {
        let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(0));
        seat.press(KeyCode::Char(code), KeyModifiers::ALT);
        let mut more = details(bob(0));
        more.members.insert(
            1,
            RoomMember {
                user_id: "@aaron:example.org".into(),
                name: "Aaron".into(),
                ..bob(0)
            },
        );
        seat.told(more);
        if change == Change::SetRole {
            seat.key(KeyCode::Up);
        }
        seat.key(KeyCode::Enter);
        // (That says whose step it was.)
        seat.request();
    }
}

/// The connection went while a reason was typed: the window says so and keeps the reason, and
/// the same key sends it when the connection is back. So with a role that was chosen.
#[test]
fn a_reason_or_a_role_waits_where_it_is_for_the_connection() {
    let typed = |seat: &Seat| match &seat.app.modal {
        Some(Modal::RoomInfo(info)) => info.on_top.reason().map(|it| it.reason.clone()),
        Some(Modal::UserInfo(popup)) => popup.on_top.reason().map(|it| it.reason.clone()),
        _ => None,
    };
    for (place, size) in PLACES.iter().flat_map(|p| SIZES.map(|size| (*p, size))) {
        for change in [Change::Ban, Change::SetRole] {
            let what = format!("{place:?} {size:?} {change:?}");
            let mut seat = Seat::at(place, size, &bob(0));
            match (place, change) {
                (_, Change::SetRole) => {
                    seat.open_roles();
                    seat.key(KeyCode::Up);
                }
                (Place::RoomInfo, _) => seat.press(KeyCode::Char('b'), KeyModifiers::ALT),
                (Place::UserInfo, _) => seat.choose(UserAction::Ban),
            }
            if change == Change::Ban {
                seat.app.on_paste("spam");
            }
            seat.app.on_matrix(MatrixEvent::SessionRestarting);
            seat.sent();
            seat.key(KeyCode::Enter);
            let text = seat.text();
            assert!(text.contains("Not connected;"), "{what}\n{text}");
            assert!(seat.sent().is_empty(), "{what}");
            match change {
                Change::Ban => {
                    let typed = typed(&seat);
                    let typed = typed.as_ref().map(|it| it.as_str());
                    assert_eq!(typed, Some("spam"), "{what}");
                    assert!(text.contains("› spam"), "{what}\n{text}");
                }
                _ => assert!(seat.roles().is_some(), "{what}"),
            }
            seat.app
                .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
            seat.sent();
            seat.key(KeyCode::Enter);
            let sent = seat.sent();
            let its = |sent: &MatrixCmd| match sent {
                MatrixCmd::Manage(ManageCmd::Ban { reason, .. }) => {
                    change == Change::Ban && reason.as_deref() == Some("spam")
                }
                MatrixCmd::Manage(ManageCmd::SetRole { level, .. }) => {
                    change == Change::SetRole && *level == 50
                }
                _ => false,
            };
            assert_eq!(
                sent.iter().filter(|sent| its(sent)).count(),
                1,
                "{what}: {sent:?}"
            );
        }
    }
}

/// The last admin is not asked either while nothing can be sent.
#[test]
fn the_last_admin_is_not_asked_for_nothing() {
    for place in PLACES {
        let mut seat = Seat::at(place, (80, 24), &me());
        seat.open_roles();
        seat.key(KeyCode::Down);
        seat.app.on_matrix(MatrixEvent::SessionRestarting);
        seat.key(KeyCode::Enter);
        assert_eq!(ui::question_words(&seat.app), None, "{place:?}");
        let why = NOT_CONNECTED;
        assert_eq!(seat.error(), Some(why), "{place:?}");
        assert!(seat.roles().is_some(), "{place:?}");
    }
}

/// Whether to ignore somebody has nothing to do with the room: no answer about them there takes
/// that question back.
#[test]
fn user_info_asks_on_whether_to_ignore_somebody_whatever_they_are_in_the_room() {
    for (answer, pending) in [
        (Membership::Gone, false),
        (Membership::Member(untouchable()), false),
        (Membership::Member(bob(50)), true),
        (Membership::Unknown, false),
    ] {
        let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(50));
        // The question about them is on its way.
        seat.key(KeyCode::Enter);
        seat.choose(UserAction::IgnoreToggle);
        let asks = |seat: &Seat| seat.text().contains("again to ignore");
        assert!(asks(&seat), "{}", seat.text());
        seat.looked_up_with(&bob(50), answer, pending);
        assert!(asks(&seat), "{}", seat.text());
        seat.sent();
        seat.key(KeyCode::Enter);
        assert_eq!(seat.sent().len(), 1, "{}", seat.text());
    }
}

/// Room info asks no more whether to take a step on somebody once it is not known whether that
/// may be done. What does not go by the room's permissions is asked on.
#[test]
fn a_question_in_room_info_ends_where_the_permissions_are_not_known() {
    let mut details = details(bob(0));
    details.members.push(RoomMember {
        user_id: "@dave:example.org".into(),
        banned: true,
        unbannable: true,
        ..untouchable()
    });
    details.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".into(),
        name: "Carol".into(),
        acceptable: true,
        declinable: true,
        ..RoomKnockRequest::default()
    }];
    details.space = Some(SpaceDetails {
        children: vec![SpaceChild {
            room_id: "!inside:example.org".into(),
            name: "inside".into(),
            ..SpaceChild::default()
        }],
        more: false,
        can_edit: true,
        names_error: None,
    });
    for (row, step, stays) in [
        (InfoRow::Child(0), Click::ChildRemove, false),
        (InfoRow::Member(1), Click::MemberRemove, false),
        (InfoRow::Member(2), Click::MemberUnban, false),
        (InfoRow::KnockRequest(0), Click::KnockDecline, false),
        (InfoRow::Member(1), Click::MemberIgnore, true),
    ] {
        for pending in [false, true] {
            let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
            let news = |permissions_pending| {
                MatrixEvent::Manage(ManageEvent::Info {
                    room_id: ROOM.into(),
                    result: Ok(Box::new(RoomDetails {
                        permissions_pending,
                        ..details.clone()
                    })),
                })
            };
            seat.app.on_matrix(news(false));
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(row);
            }
            seat.app.perform(Action::Manage(step));
            seat.draw();
            assert!(ui::question_words(&seat.app).is_some(), "{}", seat.text());
            seat.app.on_matrix(news(pending));
            seat.draw();
            let what = format!("{step:?}, {pending}\n{}", seat.text());
            let asks = ui::question_words(&seat.app).is_some();
            assert_eq!(asks, stays || !pending, "{what}");
            // Pressed anew it says why it does not ask.
            if !asks {
                seat.app.perform(Action::Manage(step));
                seat.draw();
                assert_eq!(ui::question_words(&seat.app), None, "{what}");
                assert_eq!(seat.error(), Some(PERMISSIONS_NOT_YET));
            }
        }
    }
}
