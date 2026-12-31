//! The list of roles: which one is highlighted when it opens, and what changes in the room while it
//! is open. Enter never gives anybody a role that was not chosen for them as they are now.

use super::*;

/// The levels that a list offers, from the top.
fn levels(chooser: &RoleChooser) -> Vec<i64> {
    chooser.options.iter().map(|(level, _)| *level).collect()
}

/// The levels that the commands give.
fn given(sent: &[MatrixCmd]) -> Vec<i64> {
    let level = |sent: &MatrixCmd| {
        let MatrixCmd::Manage(ManageCmd::SetRole { level, .. }) = sent else {
            return None;
        };
        Some(*level)
    };
    sent.iter().filter_map(level).collect()
}

fn admin_of(admins: usize) -> Own {
    let level = 100;
    Own {
        creator: false,
        level,
        admins,
    }
}

impl Seat {
    /// The highlight in the open list goes to `level`.
    fn highlight(&mut self, level: i64) {
        for _ in 0..5 {
            let list = self.roles().expect("the list is open");
            let to = levels(list).iter().position(|it| *it == level);
            let to = to.expect("the role is offered");
            match to.cmp(&list.selected) {
                std::cmp::Ordering::Less => self.key(KeyCode::Up),
                std::cmp::Ordering::Equal => return,
                std::cmp::Ordering::Greater => self.key(KeyCode::Down),
            }
        }
        panic!("{level} cannot be reached: {}", self.text());
    }
}

/// Whoever opens the list of roles for somebody whose level is none of the usual ones finds
/// that level highlighted, and gives them none by pressing Enter or tapping it.
#[test]
fn the_list_of_roles_opens_at_the_level_they_have() {
    for (place, size) in PLACES.iter().flat_map(|p| SIZES.map(|size| (*p, size))) {
        for level in [75, 10, -5] {
            let custom = format!("Custom ({level}) (current)");
            for tapped in [false, true] {
                let mut seat = Seat::at(place, size, &bob(level));
                seat.open_roles();
                let text = seat.text();
                assert!(text.contains(&format!("▸ {custom}")), "{size:?}\n{text}");
                match tapped {
                    true => seat.tap(&custom),
                    false => seat.key(KeyCode::Enter),
                }
                let sent = seat.sent();
                assert!(sent.is_empty(), "{place:?} {size:?} {level}: {sent:?}");
                assert!(seat.roles().is_none(), "{place:?} {size:?} {level}");
                assert_eq!(seat.error(), None, "{place:?} {size:?} {level}");
            }
        }
    }
}

/// The others stand around it by their level, and are one key or tap away.
#[test]
fn a_level_of_its_own_stands_among_the_roles_by_its_height() {
    for place in PLACES {
        for (code, expected) in [(KeyCode::Up, 100), (KeyCode::Down, 50)] {
            let mut seat = Seat::at(place, (80, 24), &bob(75));
            seat.open_roles();
            seat.key(code);
            seat.key(KeyCode::Enter);
            // (An admin is made with a second press.)
            if expected == 100 {
                assert!(seat.sent().is_empty(), "{place:?}");
                seat.key(KeyCode::Enter);
            }
            let sent = seat.sent();
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::SetRole { level, .. })] if *level == expected
                ),
                "{place:?} {code:?}: {sent:?}"
            );
        }
        // The usual ones are listed once.
        let mut seat = Seat::at(place, (80, 24), &bob(50));
        seat.open_roles();
        let text = seat.text();
        assert!(text.contains("▸ Moderator (50) (current)"), "{text}");
        assert!(!text.contains("Custom"), "{text}");
    }
}

/// Somebody else makes Bob a moderator while the list is open for him, with another role
/// highlighted: that one stays highlighted, the list shows what he is now, and the role he had
/// can be given to him again.
#[test]
fn the_open_list_of_roles_shows_what_they_are_now() {
    for place in PLACES {
        let mut seat = Seat::as_we_are(place, (100, 30), &bob(0), admin_of(2));
        seat.open_roles();
        seat.highlight(100);
        seat.we_are(&bob(50), admin_of(2));
        let list = seat.roles().expect("the list stays");
        assert_eq!(list.chosen(), Some((100, "Admin")), "{place:?}");
        assert_eq!(list.current_level, 50, "{place:?}");
        let text = seat.text();
        assert!(
            text.contains("Moderator (50) (current)"),
            "{place:?}\n{text}"
        );
        assert_eq!(text.matches("(current)").count(), 1, "{place:?}\n{text}");

        seat.highlight(0);
        seat.key(KeyCode::Enter);
        assert_eq!(given(&seat.sent()), [0], "{place:?}");
    }
}

/// So while it asks: it goes on asking for the same.
#[test]
fn a_question_about_a_role_stays_while_it_is_as_true_as_before() {
    for place in PLACES {
        let mut seat = Seat::as_we_are(place, (100, 30), &bob(0), admin_of(2));
        seat.open_roles();
        seat.highlight(100);
        seat.key(KeyCode::Enter);
        assert!(seat.app.question().is_some(), "{place:?}");
        seat.we_are(&bob(50), admin_of(2));
        assert!(seat.app.question().is_some(), "{place:?}\n{}", seat.text());
        seat.key(KeyCode::Enter);
        assert_eq!(given(&seat.sent()), [100], "{place:?}");
    }
}

/// Whoever opened the list and chose nothing yet has the role highlighted that somebody had
/// then. Enter there changes nothing; after somebody else has given them another role it would.
#[test]
fn the_list_of_roles_closes_where_the_highlighted_one_is_theirs_no_longer() {
    for place in PLACES {
        for (then, now) in [(0, 50), (50, 0), (75, 50), (0, 75)] {
            let mut seat = Seat::as_we_are(place, (100, 30), &bob(then), admin_of(2));
            seat.open_roles();
            seat.we_are(&bob(now), admin_of(2));
            let what = format!("{place:?}: {then}, then {now}\n{}", seat.text());
            assert!(seat.roles().is_none(), "{what}");
            assert_eq!(seat.error(), Some("Their role has changed."), "{what}");
            assert!(seat.text().contains("Their role has changed."), "{what}");
        }
    }
}

/// Where we can give other roles than before, the list closes and says so, whatever is
/// highlighted: no highlight and no tap ends on another role than the one meant.
#[test]
fn the_list_of_roles_closes_where_other_roles_can_be_given() {
    let own = |level| Own {
        level,
        ..admin_of(2)
    };
    for place in PLACES {
        for (then, now, highlighted) in [
            (100, 50, 100),
            (100, 50, 50),
            (100, 50, 0),
            (50, 100, 50),
            (50, 100, 0),
        ] {
            let mut seat = Seat::as_we_are(place, (100, 30), &bob(0), own(then));
            seat.open_roles();
            seat.highlight(highlighted);
            seat.we_are(&bob(0), own(now));
            let what = format!("{place:?}: {then}, then {now}, at {highlighted}");
            assert!(seat.roles().is_none(), "{what}\n{}", seat.text());
            let says = "The roles that you can give have changed.";
            assert_eq!(seat.error(), Some(says), "{what}");
            assert!(seat.app.question().is_none(), "{what}");
            assert_eq!(given(&seat.sent()), [0; 0], "{what}");
        }
    }
}

/// The last admin, whom somebody has just made a moderator, is not asked whether they want to
/// be an admin no longer.
#[test]
fn our_own_list_of_roles_closes_where_our_role_has_changed() {
    let demoted = RoomMember {
        role: MemberRole::Moderator,
        power_level: 50,
        ..me()
    };
    let moderator = Own {
        creator: false,
        level: 50,
        admins: 1,
    };
    for place in PLACES {
        for highlighted in [100, 50, 0] {
            let mut seat = Seat::as_we_are(place, (100, 30), &me(), admin_of(1));
            seat.open_roles();
            seat.highlight(highlighted);
            seat.we_are(&demoted, moderator);
            let what = format!("{place:?} at {highlighted}\n{}", seat.text());
            assert!(seat.roles().is_none(), "{what}");
            assert_eq!(seat.error(), Some("Your role has changed."), "{what}");
        }
    }
}

/// What the list offers is looked at once more before anything is asked or sent.
#[test]
fn a_role_that_we_cannot_give_is_not_sent() {
    for place in PLACES {
        let mut seat = Seat::as_we_are(place, (100, 30), &bob(0), admin_of(2));
        seat.open_roles();
        seat.highlight(100);
        match &mut seat.app.modal {
            Some(Modal::RoomInfo(info)) => {
                info.details.as_mut().unwrap().own_power_level = 50;
            }
            Some(Modal::UserInfo(popup)) => popup.own_power_level = 50,
            _ => unreachable!("a window about a person is open"),
        }
        seat.key(KeyCode::Enter);
        assert!(seat.app.question().is_none(), "{place:?}\n{}", seat.text());
        assert!(seat.roles().is_none(), "{place:?}\n{}", seat.text());
        let says = "The roles that you can give have changed.";
        assert_eq!(seat.error(), Some(says), "{place:?}");
        assert_eq!(given(&seat.sent()), [0; 0], "{place:?}");
    }
}
