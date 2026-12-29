use super::{BanPrompt, RoleChooser, member_role_display};
use crate::manage::Confirm;
use crate::matrix::{MemberRole, RoomMember};
use crate::person::{Own, Person};

#[test]
fn role_display_and_moderation_prompts_cover_custom_levels_guard_and_redacted_debug() {
    assert_eq!(member_role_display(MemberRole::Owner, i64::MAX), "owner");
    assert_eq!(member_role_display(MemberRole::Admin, 100), "admin");
    assert_eq!(member_role_display(MemberRole::Moderator, 50), "moderator");
    assert_eq!(member_role_display(MemberRole::User, 0), "");
    assert_eq!(member_role_display(MemberRole::Moderator, 75), "75");
    assert_eq!(member_role_display(MemberRole::User, -5), "-5");

    let custom_mod = RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        role: MemberRole::Moderator,
        power_level: 75,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    };
    let mut chooser = RoleChooser::new(
        &Person::from_member(&custom_mod, true),
        Own {
            creator: false,
            level: 80,
            admins: 1,
        },
    );
    assert_eq!(
        chooser.options,
        [(75, "Custom"), (50, "Moderator"), (0, "Default")]
    );
    assert_eq!(chooser.chosen(), Some((75, "Custom")));
    assert!(!chooser.needs_last_admin_confirm(50));
    assert!(chooser.select(2));
    assert_eq!(chooser.chosen(), Some((0, "Default")));

    let sole_admin = RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        role: MemberRole::Admin,
        power_level: 100,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    };
    let self_admin_chooser = RoleChooser::new(
        &Person::from_member(&sole_admin, true),
        Own {
            creator: false,
            level: 100,
            admins: 1,
        },
    );
    assert!(self_admin_chooser.needs_last_admin_confirm(50));
    assert!(!self_admin_chooser.needs_last_admin_confirm(100));

    let other = RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        role: MemberRole::Admin,
        power_level: 100,
        own: false,
        role_editable: true,
        ..RoomMember::default()
    };
    let chooser_other = RoleChooser::new(
        &Person::from_member(&other, true),
        Own {
            creator: true,
            level: 100,
            admins: 1,
        },
    );
    assert!(!chooser_other.needs_last_admin_confirm(50));

    let mut ban = BanPrompt::new("@bob:example.org".into(), "Bob Secret".into());
    ban.reason.set("spamming links");
    let debug = format!(
        "{:?} {:?} {:?}",
        ban,
        chooser_other,
        Confirm::Unban("@bob:example.org".into())
    );
    for secret in ["bob", "Bob", "Secret", "spamming", "alice"] {
        assert!(!debug.contains(secret), "{debug}");
    }
}
