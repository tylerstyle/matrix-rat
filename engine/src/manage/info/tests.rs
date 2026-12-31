use super::{Confirm, InfoPopup, OnTop, Pending, SpaceRef};
use crate::lineedit::LineEdit;
use crate::manage::tests::{details, space_details};
use crate::manage::{BanPrompt, InfoRow, SettingSubview, address_entries};
use crate::matrix::RoomKnockRequest;
use crate::model::RoomKind;
use crate::way_out::WayOut;

#[test]
fn a_space_keeps_the_selection_on_its_room_and_drops_questions_that_no_longer_apply() {
    let mut popup = InfoPopup::for_space("!s:example.org", "Space");
    assert_eq!(popup.leave_label(), "Leave space");
    popup.set_details(space_details(&["!a", "!b"], true));
    popup.select(InfoRow::Child(1));
    let question = Confirm::RemoveChild("!b".into());
    assert!(popup.question_stands(&question));
    // A room added in front: the selection and the question stay with "!b".
    popup.set_details(space_details(&["!new", "!a", "!b"], true));
    assert_eq!(popup.selected_child().unwrap().room_id, "!b");
    assert!(popup.question_stands(&question));
    // The right is gone: so is the question.
    popup.set_details(space_details(&["!new", "!a", "!b"], false));
    assert!(!popup.question_stands(&question));
    popup.set_details(space_details(&["!new", "!a", "!b"], true));
    assert!(popup.question_stands(&question));
    // Not known (any more), it goes by the defaults, and is as good as none.
    let mut pending = space_details(&["!new", "!a", "!b"], true);
    pending.permissions_pending = true;
    popup.set_details(pending);
    assert!(!popup.question_stands(&question));
    popup.set_details(space_details(&["!new", "!a"], true));
    assert!(!popup.question_stands(&question));

    // A room's info: the question about its space goes when the space does.
    let mut room = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let work = SpaceRef {
        id: "!work:example.org".into(),
        name: "Work".into(),
        can_edit: true,
    };
    room.set_space_context(Some(work.clone()), true);
    room.select(InfoRow::RemoveFromSpace);
    let question = Confirm::RemoveFromSpace(work.id.clone());
    room.set_space_context(Some(work.clone()), false);
    assert!(room.question_stands(&question));
    assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
    // Another space is not the one it was asked about.
    let other = SpaceRef {
        id: "!other:example.org".into(),
        ..work.clone()
    };
    room.set_space_context(Some(other), false);
    assert!(!room.question_stands(&question));
    assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
    // Nor while we may no longer change the space.
    let read_only = SpaceRef {
        can_edit: false,
        ..work
    };
    room.set_space_context(Some(read_only), false);
    assert!(!room.question_stands(&question));
    assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
    room.set_space_context(None, false);
    assert!(!room.question_stands(&question));
    // Its row is gone, and none is highlighted: not Leave, which has come to its place.
    assert_eq!(room.current(), None);
    assert!(
        !format!(
            "{:?}",
            SpaceRef {
                id: "!secret:example.org".into(),
                name: "Secret".into(),
                can_edit: true
            }
        )
        .contains("ecret")
    );
}

/// The first row of all may be the one that leaves the space, and Enter would ask about that.
#[test]
fn a_space_opens_on_the_first_row_that_changes_nothing() {
    let opened = || {
        let mut popup = InfoPopup::for_space("!s:example.org", "Space");
        assert_eq!(popup.rows(), [InfoRow::Leave]);
        assert_eq!(popup.current(), None);
        let work = SpaceRef {
            id: "!work:example.org".into(),
            name: "Work".into(),
            can_edit: true,
        };
        popup.set_space_context(Some(work), true);
        assert_eq!(popup.rows().len(), 3);
        assert_eq!(popup.current(), None);
        popup
    };
    // Where we may change the space, and where we may not.
    let ours = space_details(&["!a"], true);
    let mut theirs = space_details(&["!a"], false);
    (theirs.can_rename, theirs.can_set_topic, theirs.can_invite) = (false, false, false);
    let mut popup = opened();
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), Some(InfoRow::Name));

    let mut popup = InfoPopup::for_space("!s:example.org", "Space");
    let mut asked = theirs.clone();
    asked.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".into(),
        acceptable: true,
        ..RoomKnockRequest::default()
    }];
    popup.set_details(asked);
    assert_eq!(popup.rows()[0], InfoRow::Leave);
    assert_eq!(popup.current(), Some(InfoRow::AddChild));
    // The rows that come with a later answer do not move it.
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), Some(InfoRow::AddChild));
    popup.set_space_context(None, true);
    popup.set_details(theirs.clone());
    assert_eq!(popup.current(), Some(InfoRow::AddChild));

    // A choice that was made before the details came stays: a step, a click, the row the
    // window was opened for.
    let mut popup = opened();
    popup.step(1);
    assert_eq!(popup.current(), Some(InfoRow::AddToSpace));
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), Some(InfoRow::AddToSpace));
    let mut popup = opened();
    popup.point_at(2);
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), Some(InfoRow::Leave));
    for row in [InfoRow::Child(0), InfoRow::Leave] {
        let mut popup = opened();
        popup.select(row);
        popup.set_details(ours.clone());
        assert_eq!(popup.current(), Some(row));
    }
    // Who was looked for by then is highlighted, or nobody.
    let mut popup = opened();
    popup.set_filter("ali".to_owned());
    assert_eq!(popup.current(), None);
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), Some(InfoRow::Member(0)));
    let mut popup = opened();
    popup.set_filter("zoe".to_owned());
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), None);
    // Nobody is looked for any more: as where nobody was.
    popup.set_filter(String::new());
    assert_eq!(popup.current(), Some(InfoRow::Name));
    // Not before the details are in.
    let mut popup = opened();
    popup.set_filter("zoe".to_owned());
    popup.set_filter(String::new());
    assert_eq!(popup.current(), None);
    popup.set_details(ours.clone());
    assert_eq!(popup.current(), Some(InfoRow::Name));
    // The row that the window was opened for may not be there.
    let mut popup = opened();
    popup.select(InfoRow::Child(7));
    assert_eq!(popup.current(), None);
    popup.set_details(ours);
    assert_eq!(popup.current(), Some(InfoRow::Name));
}

#[test]
fn questions_and_edits_end_when_their_reason_does() {
    let mut list = details(&[("alice", false), ("bob", false)]);
    list.members[1].removable = true;
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.set_details(list.clone());
    popup.select(InfoRow::Member(1));
    // The member is still there and still removable: the question stands.
    let remove = Confirm::Remove("@bob:example.org".into());
    popup.set_details(list.clone());
    assert!(popup.question_stands(&remove));
    // No longer removable, or gone.
    let mut demoted = list.clone();
    demoted.members[1].removable = false;
    popup.set_details(demoted);
    assert!(!popup.question_stands(&remove));
    let chat = Confirm::NewChat("@bob:example.org".into());
    assert!(popup.question_stands(&chat));
    // (Of somebody else it is not, and those who are not banned cannot be let in again.)
    popup.select(InfoRow::Member(0));
    assert!(!popup.question_stands(&chat));
    popup.select(InfoRow::Member(1));
    let unban = Confirm::Unban("@bob:example.org".into());
    assert!(!popup.question_stands(&unban));
    let mut banned = list.clone();
    banned.members[1].unbannable = true;
    popup.set_details(banned);
    assert!(popup.question_stands(&unban) && popup.question_stands(&chat));
    popup.set_details(details(&[("alice", false)]));
    assert!(!popup.question_stands(&chat));
    // It is about the row that is selected, and only while nothing is under way.
    popup.select(InfoRow::Leave);
    assert!(popup.question_stands(&Confirm::Leave));
    popup.wait_for(Pending::Leave, WayOut::Leave.busy());
    assert!(!popup.question_stands(&Confirm::Leave));
    assert!(popup.answered(Pending::Leave));
    popup.select(InfoRow::Favourite);
    assert!(!popup.question_stands(&Confirm::Leave));
    // An edit we lost the right to make is over, and says why.
    popup.on_top = OnTop::Field(InfoRow::Topic, "new".into());
    let mut plain = details(&[("alice", false)]);
    plain.can_set_topic = false;
    popup.set_details(plain);
    assert!(popup.on_top.field().is_none() && popup.error.is_some());
}

/// The one that is highlighted, if it is on our own server and we may change them.
#[test]
fn a_question_about_an_address_is_about_one_that_can_be_deleted() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut list = details(&[("alice", true)]);
    list.canonical_alias = Some("#main:elsewhere.org".into());
    list.local_aliases = vec!["#rats:example.org".into(), "#mice:example.org".into()];
    list.settings_power.can_aliases = true;
    popup.set_details(list.clone());
    let entries = address_entries(&list);
    for (at, entry) in entries.iter().enumerate() {
        popup.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::new(),
            focus: 1,
            selected: at,
            error: None,
            notice: None,
        });
        for other in &entries {
            let may = other.alias == entry.alias && entry.is_local;
            assert_eq!(popup.may_delete(&other.alias), may);
        }
        popup.busy = Some("Saving…");
        assert!(!popup.may_delete(&entry.alias));
        popup.busy = None;
        popup.details.as_mut().unwrap().settings_power.can_aliases = false;
        assert!(!popup.may_delete(&entry.alias));
        popup.set_details(list.clone());
    }
    assert_eq!(entries.iter().filter(|entry| entry.is_local).count(), 2);
    popup.on_top = OnTop::Nothing;
    assert!(!popup.may_delete("#rats:example.org"));
}

#[test]
fn an_accepted_invitation_becomes_a_room() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Invite);
    popup.set_kind(RoomKind::Favourite);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Favourite,
            InfoRow::LowPriority,
            InfoRow::Pinned,
            InfoRow::Gallery,
            InfoRow::Leave
        ]
    );
    assert_eq!(popup.leave_label(), "Leave room");
}

#[test]
fn up_from_the_first_row_scrolls_to_the_top() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.set_details(details(&[("alice", false)]));
    popup.scroll = 5;
    popup.step(-1);
    assert_eq!((popup.selected, popup.scroll), (0, 4));
    popup.step(-10);
    assert_eq!(popup.scroll, 0);
    assert!(!popup.reveal);
    popup.step(1);
    assert!(popup.selected == 1 && popup.reveal);
}

#[test]
fn only_the_awaited_answer_ends_the_wait() {
    use crate::matrix::Change;
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.wait_for(Pending::Step(2), "Removing…");
    assert!(!popup.answered(Pending::Change(Change::Name)));
    assert!(!popup.answered(Pending::Step(1)));
    assert!(!popup.answered(Pending::Chat(1)));
    assert!(popup.busy.is_some());
    assert!(popup.answered(Pending::Step(2)));
    assert!(popup.busy.is_none() && popup.pending.is_none());
    assert!(!popup.answered(Pending::Step(2)));
}

#[test]
fn knock_requests_rows_selection_and_permission_guards() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let alice = RoomKnockRequest {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        reason: Some("secret reason".into()),
        acceptable: true,
        declinable: true,
        bannable: true,
    };
    let bob = RoomKnockRequest {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        reason: None,
        acceptable: true,
        declinable: true,
        bannable: true,
    };
    let mut d = details(&[("mod", false)]);
    d.knock_requests = vec![alice.clone(), bob.clone()];
    popup.set_details(d);

    // Knock requests appear above Members and remain visible when filtering members.
    popup.set_filter("zzz".to_owned());
    let rows = popup.rows();
    assert!(rows.contains(&InfoRow::KnockRequest(0)));
    assert!(rows.contains(&InfoRow::KnockRequest(1)));
    assert!(!rows.iter().any(|r| matches!(r, InfoRow::Member(_))));

    // Select Bob (index 1); removing Alice shifts Bob to index 0, keeping Bob selected.
    popup.select(InfoRow::KnockRequest(1));
    assert_eq!(
        popup.selected_knock_request().map(|k| k.user_id.as_str()),
        Some("@bob:example.org")
    );
    let question = Confirm::DeclineKnock("@bob:example.org".into());
    assert!(popup.question_stands(&question));
    popup.on_top = OnTop::Reason(BanPrompt::for_knock(
        "@bob:example.org".into(),
        "Bob".into(),
    ));
    let dbg = format!("{:?} {:?}", question, popup.on_top.reason().unwrap());
    assert!(!dbg.contains("bob") && !dbg.contains("Bob"), "{dbg}");

    let mut d2 = details(&[("mod", false)]);
    let mut bob_no_ban = bob;
    bob_no_ban.declinable = false;
    bob_no_ban.bannable = false;
    d2.knock_requests = vec![bob_no_ban];
    popup.set_details(d2);
    assert_eq!(popup.current(), Some(InfoRow::KnockRequest(0)));
    assert!(!popup.question_stands(&question));
    assert!(popup.on_top.reason().is_none());
    assert!(
        popup
            .error
            .as_deref()
            .is_some_and(|e| e.contains("no longer allowed to ban"))
    );
}
