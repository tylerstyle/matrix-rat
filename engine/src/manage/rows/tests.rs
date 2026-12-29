use super::InfoRow;
use crate::manage::tests::details;
use crate::manage::{InfoPopup, SpaceRef};
use crate::model::RoomKind;

#[test]
fn info_rows_follow_permissions_and_the_filter() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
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
    popup.set_details(details(&[
        ("alice", false),
        ("bob", false),
        ("carol", true),
    ]));
    assert_eq!(popup.rows().len(), 11 + 3);
    popup.set_filter("BO".into());
    assert_eq!(popup.rows().len(), 11 + 1);
    assert_eq!(popup.selected_member().unwrap().name, "bob");
    // Emptying the filter keeps the member selected, wherever it is now.
    popup.set_filter(String::new());
    assert_eq!(popup.selected_member().unwrap().name, "bob");
    popup.set_filter("zzz".into());
    assert_eq!(popup.current(), Some(InfoRow::SettingsToggle));
    // The selection stays with the member when the list changes under it.
    popup.set_filter(String::new());
    popup.select(InfoRow::Member(1));
    popup.set_details(details(&[("zed", false), ("alice", false), ("bob", false)]));
    assert_eq!(popup.selected_member().unwrap().name, "bob");
    // Nothing to edit or invite to without the rights.
    let mut plain = details(&[("alice", false)]);
    plain.can_rename = false;
    plain.can_set_topic = false;
    plain.can_invite = false;
    popup.set_details(plain);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Favourite,
            InfoRow::LowPriority,
            InfoRow::Pinned,
            InfoRow::Gallery,
            InfoRow::Notify,
            InfoRow::OwnName,
            InfoRow::Leave,
            InfoRow::SettingsToggle,
            InfoRow::Member(0)
        ]
    );
    popup.step(100);
    assert_eq!(popup.current(), Some(InfoRow::Member(0)));
    popup.step(-100);
    assert_eq!(popup.current(), Some(InfoRow::Favourite));
}

#[test]
fn an_invitation_can_only_be_declined() {
    let popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Invite);
    assert_eq!(popup.rows(), [InfoRow::Leave]);
    assert_eq!(popup.leave_label(), "Decline invitation");
}

#[test]
fn info_rows_are_cached_until_inputs_change() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.set_details(details(&[
        ("Alice", false),
        ("Bob", false),
        ("Übung", false),
    ]));
    let base_builds = popup.rows_build_count();

    // Repeated reads and navigation within unchanged state must not recompute rows.
    let first = popup.rows();
    let _ = popup.current();
    let _ = popup.selected_member();
    let _ = popup.typing_blind();
    popup.step(1);
    popup.step(-1);
    let second = popup.rows();
    assert_eq!(first, second);
    assert_eq!(popup.rows_build_count(), base_builds);

    // Changing the filter recomputes once and matches Unicode case-insensitively.
    popup.set_filter("üb".into());
    assert_eq!(popup.rows_build_count(), base_builds + 1);
    assert_eq!(popup.selected_member().unwrap().name, "Übung");
    assert_eq!(popup.rows_build_count(), base_builds + 1);

    // Direct field mutation on settings_open invalidates the cache on next read.
    popup.settings_open = true;
    assert!(
        popup
            .rows()
            .iter()
            .any(|row| matches!(row, InfoRow::Setting(_)))
    );
    assert_eq!(popup.rows_build_count(), base_builds + 2);
    let _ = popup.rows();
    assert_eq!(popup.rows_build_count(), base_builds + 2);

    // Updating space context rebuilds once.
    popup.set_space_context(
        Some(SpaceRef {
            id: "!s:example.org".into(),
            name: "Space".into(),
            can_edit: true,
        }),
        true,
    );
    assert!(popup.rows().contains(&InfoRow::AddToSpace));
    assert!(popup.rows().contains(&InfoRow::RemoveFromSpace));
    assert_eq!(popup.rows_build_count(), base_builds + 3);

    // Replacing details with the same member count still invalidates via details_rev.
    popup.set_filter(String::new());
    let before_details = popup.rows_build_count();
    popup.set_details(details(&[("Zoe", false), ("Yara", false), ("Xan", false)]));
    assert_eq!(popup.rows_build_count(), before_details + 1);

    // Switching kind to pending invalidates and drops joined-only action rows.
    popup.set_kind(RoomKind::Invite);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Leave,
            InfoRow::Member(0),
            InfoRow::Member(1),
            InfoRow::Member(2),
        ]
    );
    assert_eq!(popup.rows_build_count(), before_details + 2);
}
