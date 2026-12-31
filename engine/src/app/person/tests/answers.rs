//! What the worker answers, to a step and to the question who somebody is: a window waits for the
//! answer to its own step, says what went wrong, and offers no more than what the last answer
//! allows.

use super::*;

impl Place {
    /// The steps on a person that are offered here.
    fn steps(self) -> &'static [Change] {
        match self {
            Self::RoomInfo => &[
                Change::Kick,
                Change::Ban,
                Change::Unban,
                Change::SetRole,
                Change::DeclineKnock,
                Change::BanKnock,
            ],
            Self::UserInfo => &[Change::Kick, Change::Ban, Change::Unban, Change::SetRole],
        }
    }
}

/// `/kick` in the chat and Remove in a window can both be under way in one room: the window
/// takes the answer to its own step, and the other one is told in passing.
#[test]
fn a_window_waits_for_the_answer_to_its_own_step() {
    for place in PLACES {
        for &change in place.steps() {
            for result in [Ok(()), Err("Could not do it: not allowed".to_owned())] {
                let what = format!("{place:?} {change:?} {result:?}");
                let (mut seat, request) = Seat::waiting(place, change);
                seat.app.toast = None;
                seat.done(request + 1, change, result.clone());
                assert!(seat.busy(), "{what}");
                assert_eq!(seat.error(), None, "{what}");
                assert!(seat.app.toast.is_some(), "{what}");
                assert!(seat.sent().is_empty(), "{what}");
                seat.done(request, change, result.clone());
                assert!(!seat.busy(), "{what}");
                let error = result.err();
                assert_eq!(seat.error(), error.as_deref(), "{what}");
            }
        }
    }
}

/// The window was closed and opened again while the first step was still under way: its answer
/// says nothing about the second one, also where both are the same step on the same person.
#[test]
fn the_answer_to_a_step_before_does_not_end_the_wait_for_the_same_step() {
    for place in PLACES {
        let (mut seat, first) = Seat::waiting(place, Change::Kick);
        seat.key(KeyCode::Esc);
        assert!(seat.app.modal.is_none(), "{place:?}");
        seat.open(place, &bob(0));
        seat.remove(place);
        let second = seat.request();
        assert_ne!(first, second, "{place:?}");
        seat.done(first, Change::Kick, Err("Too late.".to_owned()));
        assert!(seat.busy(), "{place:?}");
        assert_eq!(seat.error(), None, "{place:?}");
        seat.done(second, Change::Kick, Ok(()));
        assert!(!seat.busy(), "{place:?}");
    }
}

/// The server's no is news, too: something is other than the window has it, which looks again.
/// What it said stays to be read.
#[test]
fn a_no_from_the_server_has_the_window_look_again() {
    for place in PLACES {
        let (mut seat, request) = Seat::waiting(place, Change::Kick);
        seat.done(request, Change::Kick, Err("Could not remove.".to_owned()));
        let sent = seat.sent();
        let looks = match place {
            Place::RoomInfo => matches!(sent[..], [MatrixCmd::Manage(ManageCmd::Info { .. })]),
            Place::UserInfo => matches!(sent[..], [MatrixCmd::FetchUserProfile { .. }]),
        };
        assert!(looks, "{place:?}: {sent:?}");
        assert_eq!(seat.error(), Some("Could not remove."), "{place:?}");
        let Some(MatrixCmd::FetchUserProfile { request, .. }) = sent.first() else {
            continue;
        };
        seat.app.on_matrix(MatrixEvent::UserProfile {
            request: *request,
            result: Ok(Box::new(UserProfile {
                user_id: BOB.into(),
                room_member: Membership::Member(untouchable()),
                own_power_level: 100,
                ..UserProfile::default()
            })),
        });
        seat.draw();
        assert_eq!(seat.error(), Some("Could not remove."), "{place:?}");
        assert!(!seat.text().contains("Remove from room"), "{}", seat.text());
    }
}

/// What we are in the room comes with the answer about them, also where that is nothing: only
/// where they could not be looked up does it stay as Room info had it.
#[test]
fn what_we_are_in_the_room_is_as_last_looked_up() {
    let handed_over = Own {
        level: 100,
        admins: 1,
        ..Own::default()
    };
    for (member, expected) in [
        (Membership::Member(untouchable()), Own::default()),
        (Membership::Unknown, handed_over),
    ] {
        let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(0));
        seat.key(KeyCode::Enter);
        let own = |seat: &Seat| match &seat.app.modal {
            Some(Modal::UserInfo(popup)) => popup.own_rank(),
            other => panic!("user info: {other:?}"),
        };
        assert_eq!(own(&seat), handed_over);
        let request = match seat.sent().pop() {
            Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
            other => panic!("nothing was asked about them: {other:?}"),
        };
        seat.app.on_matrix(MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id: BOB.into(),
                room_member: member,
                ..UserProfile::default()
            })),
        });
        assert_eq!(own(&seat), expected);
    }
}

/// A window waits until it is known whether somebody is ignored, and says so. The answer to
/// what was asked for elsewhere, about the same person, too, is not the one it waits for.
#[test]
fn a_window_waits_for_the_answer_about_whom_it_ignores() {
    let answer = |request, user_id: &str, ignored, result| MatrixEvent::IgnoreResult {
        request,
        user_id: user_id.into(),
        ignored,
        result,
    };
    let asked = |seat: &mut Seat| match seat.sent()[..] {
        [MatrixCmd::IgnoreUser { request, .. }] => request,
        ref other => panic!("nobody is ignored: {other:?}"),
    };
    for place in PLACES {
        for result in [Ok(()), Err("Could not reach the server.".to_owned())] {
            let mut seat = Seat::at(place, (80, 24), &bob(0));
            // (As from the menu of a message.)
            seat.app.send_ignore_user(BOB.into(), true);
            let earlier = asked(&mut seat);
            match place {
                Place::RoomInfo => {
                    seat.press(KeyCode::Char('i'), KeyModifiers::ALT);
                    seat.press(KeyCode::Char('i'), KeyModifiers::ALT);
                }
                Place::UserInfo => {
                    seat.choose(UserAction::IgnoreToggle);
                    seat.key(KeyCode::Enter);
                }
            }
            assert!(seat.text().contains("Ignoring…"), "{}", seat.text());
            let request = asked(&mut seat);
            for other in [
                answer(earlier, BOB, true, Err("Too late.".to_owned())),
                answer(earlier, "@carol:example.org", true, Ok(())),
                answer(earlier, BOB, false, Ok(())),
            ] {
                seat.app.on_matrix(other);
                assert!(seat.busy(), "{place:?}");
            }
            seat.app
                .on_matrix(answer(request, BOB, true, result.clone()));
            seat.draw();
            assert!(!seat.busy(), "{place:?}");
            assert_eq!(seat.error(), result.clone().err().as_deref(), "{place:?}");
            let says = |words| seat.text().contains(words);
            match &result {
                Ok(()) => assert!(says("User ignored"), "{}", seat.text()),
                Err(why) => assert!(says(why), "{}", seat.text()),
            }
        }
    }
}

/// What the window said of the last thing makes way for what the keys do now.
#[test]
fn a_step_takes_away_what_was_said_of_the_last_one() {
    for place in PLACES {
        for (action, code, hint) in [
            (UserAction::Ban, 'b', "Enter to ban, Esc to cancel"),
            (UserAction::Role, 'r', "Enter apply · Esc cancel"),
        ] {
            let mut seat = Seat::at(place, (80, 24), &bob(0));
            let old = Some("Guest access updated".to_owned());
            match &mut seat.app.modal {
                Some(Modal::RoomInfo(info)) => info.notice = old,
                Some(Modal::UserInfo(popup)) => popup.notice = old,
                other => panic!("no window about a person: {other:?}"),
            }
            match place {
                Place::RoomInfo => seat.press(KeyCode::Char(code), KeyModifiers::ALT),
                Place::UserInfo => seat.choose(action),
            }
            let text = seat.text();
            assert!(!text.contains("Guest access"), "{place:?}\n{text}");
            assert!(text.contains(hint), "{place:?}\n{text}");
        }
    }
}

/// Room info hands over what it knows of a member. It stands until they are looked up, and
/// where that did not work; somebody who has left meanwhile is offered nothing any more.
#[test]
fn user_info_from_room_info_shows_who_has_left_as_gone() {
    let steps = [UserAction::Role, UserAction::Kick, UserAction::Ban].map(UserInfoRow::Action);
    let offered = |seat: &Seat| {
        let ctx = seat.app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &seat.app.modal else {
            panic!("user info");
        };
        let rows = popup.rows(&ctx);
        steps.map(|step| rows.contains(&step))
    };
    for (answer, still) in [(Membership::Gone, false), (Membership::Unknown, true)] {
        let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(50));
        seat.key(KeyCode::Enter);
        assert_eq!(offered(&seat), [true; 3]);
        assert!(seat.text().contains("In room"), "{}", seat.text());
        seat.looked_up(&bob(50), answer);
        assert_eq!(offered(&seat), [still; 3]);
        assert_eq!(seat.text().contains("In room"), still, "{}", seat.text());
    }
    // As after they were removed from here.
    let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(50));
    seat.key(KeyCode::Enter);
    seat.profile(&bob(50));
    seat.remove(Place::UserInfo);
    let request = seat.request();
    seat.done(request, Change::Kick, Ok(()));
    seat.looked_up(&bob(50), Membership::Gone);
    assert_eq!(offered(&seat), [false; 3]);
}

/// What somebody was about to do in User info when its answer came: that closes if the answer
/// says that they are gone, that it may not be done, or that this is not known yet, and stays
/// if it may be done.
#[test]
fn what_user_info_no_longer_offers_is_no_longer_open_there() {
    let may = || Membership::Member(bob(50));
    let may_not = || Membership::Member(untouchable());
    // What it says, whether the permissions are still to come, and whether it stays open.
    let answers = [
        ("gone", Membership::Gone, false, false),
        ("may not", may_not(), false, false),
        ("may not, not known", may_not(), true, false),
        ("may, not known", may(), true, false),
        ("may", may(), false, true),
        ("no answer", Membership::Unknown, false, true),
    ];
    type Open = fn(&Seat, &UserInfoPopup) -> bool;
    let steps: [(UserAction, Open); 3] = [
        (UserAction::Kick, |seat, _| {
            seat.text().contains("again to remove")
        }),
        (UserAction::Ban, |_, popup| popup.on_top.reason().is_some()),
        (UserAction::Role, |_, popup| popup.on_top.roles().is_some()),
    ];
    for (step, is_open) in steps {
        let open = |seat: &Seat| match &seat.app.modal {
            Some(Modal::UserInfo(popup)) => is_open(seat, popup),
            other => panic!("user info: {other:?}"),
        };
        for (said, answer, pending, stays) in &answers {
            let what = format!("{step:?}: {said}");
            let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(50));
            // The question about them is on its way.
            seat.key(KeyCode::Enter);
            seat.choose(step);
            assert!(open(&seat), "{what}\n{}", seat.text());
            seat.looked_up_with(&bob(50), answer.clone(), *pending);
            assert_eq!(open(&seat), *stays, "{what}\n{}", seat.text());
            seat.sent();
            if !stays {
                seat.key(KeyCode::Enter);
                let sent = seat.sent();
                let steps = |sent: &MatrixCmd| matches!(sent, MatrixCmd::Manage(_));
                assert!(!sent.iter().any(steps), "{what}: {sent:?}");
            }
        }
    }
}

/// The answer to a step of the last session is not taken for the answer to the next one's.
#[test]
fn a_step_of_the_last_session_answers_none_of_the_next() {
    let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(0));
    seat.remove(Place::RoomInfo);
    let first = seat.request();
    seat.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    sign_in(&mut seat.app);
    seat.open(Place::RoomInfo, &bob(0));
    seat.remove(Place::RoomInfo);
    assert!(seat.busy(), "{}", seat.text());
    assert_ne!(seat.request(), first);
}
