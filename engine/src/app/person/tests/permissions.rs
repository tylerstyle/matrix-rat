//! Right after joining a room its permissions may not be known yet. Until they are, the windows and
//! the menu of a message say so: what goes by them is not done, and is not called forbidden either.
//! User info looks again when they are here.

use super::*;

/// What the menu of a message leaves out until the room's permissions are here, it says: once,
/// also where the message is our own, whole on a phone, and only until then. Of our own message
/// that cannot be decrypted it leaves out nothing, but to unpin it.
#[test]
fn the_menu_of_a_message_says_that_the_permissions_are_missing() {
    const WORDS: &str = "Permissions not here yet";
    let messages = [(MsgKind::Text, false), (MsgKind::Undecryptable, false)];
    let messages = messages.into_iter().chain([(MsgKind::Undecryptable, true)]);
    for (kind, pinned) in messages {
        for (size, own) in [(80, 24), (36, 23)]
            .iter()
            .flat_map(|s| [(*s, false), (*s, true)])
        {
            for levels_known in [false, true] {
                let mut seat = Seat::new(size);
                seat.app.on_matrix(MatrixEvent::RoomPower {
                    room_id: ROOM.into(),
                    power: RoomPower {
                        levels_known,
                        ..RoomPower::default()
                    },
                });
                let message = Message {
                    id: "e1".into(),
                    item: Some(ItemRef::Event("$e1:example.org".into())),
                    sender: "Bob".into(),
                    sender_id: Some(if own { ME } else { BOB }.into()),
                    body: "hello".into(),
                    own,
                    kind,
                    ..Message::default()
                };
                seat.app.on_matrix(MatrixEvent::Timeline {
                    room_id: ROOM.into(),
                    generation: seat.app.generation,
                    messages: vec![message],
                    reached_start: true,
                    detached: None,
                });
                if pinned {
                    seat.app.on_matrix(MatrixEvent::PinnedEvents {
                        room_id: ROOM.into(),
                        ids: vec!["$e1:example.org".into()],
                    });
                }
                seat.sent();
                seat.app.perform(Action::SelectOlder);
                seat.app.perform(Action::ContextMenu);
                seat.draw();
                let text = seat.text();
                let said = text.matches(WORDS).count();
                let leaves_out = !own || pinned || kind != MsgKind::Undecryptable;
                let says = !levels_known && leaves_out;
                let what = format!("{size:?} {kind:?} {own} {pinned}\n{text}");
                assert_eq!(said, usize::from(says), "{what}");
                if says {
                    // It only says so.
                    seat.tap(WORDS);
                    let sent = seat.sent();
                    assert!(sent.is_empty(), "{sent:?}");
                }
            }
        }
    }
}

/// Just joined, the room's permissions may not have arrived, and what the list says of them
/// goes by the defaults: Room info neither takes a step then nor says that it is not allowed.
#[test]
fn until_the_permissions_arrive_room_info_does_nothing_to_anybody() {
    let (plain, alt) = (KeyModifiers::NONE, KeyModifiers::ALT);
    let steps = [
        (InfoRow::Member(1), KeyCode::Delete, plain),
        (InfoRow::Member(1), KeyCode::Char('b'), alt),
        (InfoRow::Member(1), KeyCode::Char('r'), alt),
        (InfoRow::Member(2), KeyCode::Delete, plain),
        (InfoRow::KnockRequest(0), KeyCode::Enter, plain),
        (InfoRow::KnockRequest(0), KeyCode::Delete, plain),
        (InfoRow::KnockRequest(0), KeyCode::Char('b'), alt),
    ];
    // As the defaults have it: everything may be done, or nothing.
    for (may, pending) in [(false, true), (true, true), (false, false)] {
        let mut details = details(if may { bob(0) } else { untouchable() });
        details.members.push(RoomMember {
            user_id: "@dave:example.org".into(),
            banned: true,
            unbannable: may,
            ..untouchable()
        });
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@carol:example.org".into(),
            name: "Carol".into(),
            acceptable: may,
            declinable: may,
            bannable: may,
            ..RoomKnockRequest::default()
        }];
        details.permissions_pending = pending;
        for (row, code, mods) in steps {
            let what = format!("{row:?} {code:?}, may: {may}, pending: {pending}");
            let mut seat = Seat::new((100, 30));
            seat.app.open_info(Some(0), None);
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details.clone())),
            }));
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(row);
            }
            seat.sent();
            seat.press(code, mods);
            seat.press(code, mods);
            assert_eq!(seat.error() == Some(PERMISSIONS_NOT_YET), pending, "{what}");
            assert!(seat.error().is_some(), "{what}");
            assert!(seat.sent().is_empty(), "{what}");
        }
    }
    // What is known of ourselves does not wait for them.
    let mut details = details(bob(0));
    details.permissions_pending = true;
    let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
    seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(details)),
    }));
    if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
        info.select(InfoRow::Member(0));
    }
    seat.key(KeyCode::Delete);
    assert_eq!(seat.error(), Some("To go yourself, use “Leave”."));
}

/// What is not for the highlighted row has nothing to wait for: a request to join has no role,
/// and nobody declines a member.
#[test]
fn only_what_is_for_the_row_waits_for_the_permissions() {
    let mut waiting = details(bob(0));
    waiting.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".into(),
        name: "Carol".into(),
        ..RoomKnockRequest::default()
    }];
    waiting.permissions_pending = true;
    let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
    seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(waiting)),
    }));
    let (member, request) = (InfoRow::Member(1), InfoRow::KnockRequest(0));
    let steps = [
        (Click::MemberRole, member),
        (Click::MemberRemove, member),
        (Click::MemberUnban, member),
        (Click::KnockDecline, request),
    ];
    let mut wrong = Vec::new();
    for (step, its) in steps {
        for row in [member, request] {
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(row);
                info.error = None;
            }
            seat.app.clicks_apart();
            seat.app.perform(Action::Manage(step));
            let waits = seat.error() == Some(PERMISSIONS_NOT_YET);
            if waits != (row == its) {
                wrong.push(format!("{step:?} on {row:?}: waits: {waits}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The permissions came while the person was still being looked up without them: they are
/// looked up again, once.
#[test]
fn user_info_looks_again_if_the_permissions_overtook_its_answer() {
    let mut seat = Seat::new((80, 24));
    let power = |levels_known| MatrixEvent::RoomPower {
        room_id: ROOM.into(),
        power: RoomPower {
            levels_known,
            ..RoomPower::default()
        },
    };
    seat.app.on_matrix(power(false));
    seat.open_user_info(BOB);
    seat.app.on_matrix(power(true));
    let member = || Membership::Member(untouchable());
    seat.looked_up_with(&bob(0), member(), true);
    // The answer to the second question, which says so again.
    seat.looked_up_with(&bob(0), member(), true);
    let sent = seat.sent();
    assert!(sent.is_empty(), "{sent:?}");
}

/// User info says why nothing is offered, and looks again when the permissions are here.
#[test]
fn user_info_waits_for_the_permissions_and_looks_again() {
    let may = [UserAction::Role, UserAction::Kick, UserAction::Ban].map(UserInfoRow::Action);
    let ignore = UserInfoRow::Action(UserAction::IgnoreToggle);
    let offered = |seat: &Seat, row: &UserInfoRow| {
        let ctx = seat.app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &seat.app.modal else {
            panic!("user info");
        };
        popup.rows(&ctx).contains(row)
    };
    let power = |room: &str, levels_known| MatrixEvent::RoomPower {
        room_id: room.into(),
        power: RoomPower {
            levels_known,
            ..RoomPower::default()
        },
    };
    for size in [(80, 24), (41, 23)] {
        // From Room info, where the row goes by the defaults.
        let mut details = details(bob(0));
        details.permissions_pending = true;
        let mut seat = Seat::at(Place::RoomInfo, size, &bob(0));
        seat.app.on_matrix(power(ROOM, false));
        seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        }));
        seat.key(KeyCode::Enter);
        assert!(!may.iter().any(|row| offered(&seat, row)));
        let member = Membership::Member(untouchable());
        seat.looked_up_with(&untouchable(), member, true);
        assert!(!may.iter().any(|row| offered(&seat, row)));
        assert!(offered(&seat, &ignore));
        assert!(seat.text().contains("have not"), "{}", seat.text());
        assert!(seat.text().contains("in a moment."), "{}", seat.text());
        // Not for another room, nor for news without them.
        for event in [power("!other:example.org", true), power(ROOM, false)] {
            seat.app.on_matrix(event);
            assert!(seat.sent().is_empty());
        }
        seat.app.on_matrix(power(ROOM, true));
        seat.profile(&bob(0));
        assert!(may.iter().all(|row| offered(&seat, row)));
        assert!(!seat.text().contains("in a moment."), "{}", seat.text());
        // They are known now.
        seat.app.on_matrix(power(ROOM, true));
        assert!(seat.sent().is_empty());
    }
}

/// Only where the permissions are on their way: they never come to a room that we are not in.
#[test]
fn a_room_that_we_are_not_in_has_no_permissions_on_their_way() {
    let mut seat = Seat::new((80, 24));
    let room = &mut seat.app.rooms[0];
    room.power.levels_known = false;
    assert_eq!(room.refusal("Not allowed."), PERMISSIONS_NOT_YET);
    for kind in [RoomKind::Invite, RoomKind::Knock] {
        room.kind = kind;
        assert_eq!(room.refusal("Not allowed."), "Not allowed.");
    }
    room.kind = RoomKind::Room;
    room.power.levels_known = true;
    assert_eq!(room.refusal("Not allowed."), "Not allowed.");
}

/// Where only moderators may invite, that is said before the form opens. Of a room whose
/// permissions are not known it is not, and the form opens.
#[test]
fn who_may_not_invite_is_told_before_the_form_opens() {
    for (levels_known, can_invite, opens) in [
        (true, false, false),
        (true, true, true),
        (false, false, true),
    ] {
        let mut seat = Seat::new((80, 24));
        seat.app.on_matrix(MatrixEvent::RoomPower {
            room_id: ROOM.into(),
            power: RoomPower {
                levels_known,
                can_invite,
                ..RoomPower::default()
            },
        });
        seat.app.toast = None;
        seat.app.perform(Action::InviteUser);
        assert_eq!(matches!(seat.app.modal, Some(Modal::New(_))), opens);
        let told = seat.app.toast.as_ref().map(|toast| toast.0.as_str());
        let why = "You are not allowed to invite people here";
        assert_eq!(told, (!opens).then_some(why));
        seat.app.modal = None;
        assert_eq!(seat.app.palette_context().may_not_invite, !opens);
    }
}
