use super::*;
use crate::matrix::{MemberRole, RoomDetails, RoomMember, SpaceChild};
use crate::model::RoomKind;

pub(super) fn details(members: &[(&str, bool)]) -> RoomDetails {
    RoomDetails {
        name: "Rats".into(),
        can_rename: true,
        can_set_topic: true,
        can_invite: true,
        notify: Some(NotifyLevel::All),
        members: members
            .iter()
            .map(|(name, invited)| RoomMember {
                user_id: format!("@{name}:example.org"),
                name: (*name).to_owned(),
                role: MemberRole::User,
                invited: *invited,
                own: false,
                removable: false,
                ..RoomMember::default()
            })
            .collect(),
        ..RoomDetails::default()
    }
}

#[test]
fn debug_output_names_nothing_private() {
    let mut popup = NewPopup::new(Stage::Create);
    popup.name = "Secret plans".into();
    popup.user = "@bob:example.org".into();
    let text = format!("{popup:?}");
    assert!(!text.contains("Secret") && !text.contains("bob"));
    let mut info = InfoPopup::new("!r:example.org", "Secret plans", RoomKind::Room);
    info.set_details(details(&[("alice", false)]));
    info.details_failed("alice is not in Secret plans".into());
    let text = format!("{info:?}");
    assert!(!text.contains("Secret") && !text.contains("alice"));
}

fn child(id: &str) -> SpaceChild {
    SpaceChild {
        room_id: id.to_owned(),
        name: id.trim_start_matches('!').to_owned(),
        joined: true,
        ..SpaceChild::default()
    }
}

pub(super) fn space_details(children: &[&str], can_edit: bool) -> RoomDetails {
    RoomDetails {
        space: Some(crate::matrix::SpaceDetails {
            children: children.iter().map(|id| child(id)).collect(),
            more: false,
            can_edit,
            names_error: None,
        }),
        ..details(&[("alice", false)])
    }
}

#[test]
fn debug_output_of_addresses_and_questions() {
    let text = format!(
        "{:?} {:?} {:?} {:?} {:?} {:?}",
        parse_address("#secret:example.org").unwrap(),
        parse_address("@bob:example.org").unwrap(),
        Confirm::Remove("@bob:example.org".into()),
        Confirm::NewChat("@bob:example.org".into()),
        BrowseTarget::Room {
            target: "#secret:example.org".into(),
            via: vec!["hidden.example".into()],
        },
        BrowseTarget::Person("@bob:example.org".into()),
    );
    assert!(
        !text.contains("secret") && !text.contains("bob") && !text.contains("hidden"),
        "{text}"
    );
    assert!(text.contains("BrowseTarget::Room(via 1 servers)"), "{text}");
    assert_eq!(
        confirm_keys("Enter again, Esc to stay · and more"),
        "Enter again, Esc to stay"
    );
    assert_eq!(confirm_keys("no more"), "no more");
}
