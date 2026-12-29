use super::{PermissionsEdit, RoomDetails, RoomHistory, RoomJoinRule, RoomRetention};
use crate::matrix::access::{RoomAllow, RoomGuestAccess};
use crate::matrix::manage::ManageCmd;
use crate::picture_metadata::Metadata;
use std::time::Duration;

#[test]
fn room_settings_debug_redacts_private_fields() {
    let cmds = [
        ManageCmd::SetJoinRule {
            room_id: "!secret_r:example.org".into(),
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        },
        ManageCmd::SetJoinRule {
            room_id: "!secret_r:example.org".into(),
            rule: RoomJoinRule::Restricted,
            add: vec!["!secret_added:example.org".into()],
            remove: vec!["!secret_removed:example.org".into()],
        },
        ManageCmd::SetGuestAccess {
            room_id: "!secret_r:example.org".into(),
            access: RoomGuestAccess::CanJoin,
        },
        ManageCmd::SetListed {
            room_id: "!secret_r:example.org".into(),
            listed: true,
        },
        ManageCmd::Access {
            request: 1,
            room_id: "!secret_r:example.org".into(),
        },
        ManageCmd::SetHistoryVisibility {
            room_id: "!secret_r:example.org".into(),
            visibility: RoomHistory::Joined,
        },
        ManageCmd::EnableEncryption {
            room_id: "!secret_r:example.org".into(),
        },
        ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: "!secret_r:example.org".into(),
            source: std::path::PathBuf::from("/tmp/secret-room-avatar.png").into(),
        },
        ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: "!secret_r:example.org".into(),
            source: crate::files::Source::Bytes {
                name: "secret-room-avatar.png".into(),
                mime: "image/png".into(),
                data: b"secret bytes".to_vec().into(),
                video: None,
                small: None,
            },
        },
        ManageCmd::RemoveRoomAvatar {
            room_id: "!secret_r:example.org".into(),
        },
        ManageCmd::SetAddresses {
            room_id: "!secret_r:example.org".into(),
            canonical: Some("#secret-main:example.org".into()),
            alt_aliases: vec!["#secret-alt:example.org".into()],
        },
        ManageCmd::CreateLocalAlias {
            room_id: "!secret_r:example.org".into(),
            alias: "#secret-local:example.org".into(),
        },
        ManageCmd::DeleteLocalAlias {
            room_id: "!secret_r:example.org".into(),
            alias: "#secret-local:example.org".into(),
        },
        ManageCmd::SetDirect {
            room_id: "!secret_r:example.org".into(),
            direct: true,
        },
        ManageCmd::SetPermissions {
            room_id: "!secret_r:example.org".into(),
            edit: PermissionsEdit::default(),
        },
    ];
    let details = RoomDetails {
        name: "SecretRoom".into(),
        topic: "SecretTopic".into(),
        avatar_url: Some("mxc://example.org/secret-mxc".into()),
        canonical_alias: Some("#secret-main:example.org".into()),
        alt_aliases: vec!["#secret-alt:example.org".into()],
        local_aliases: vec!["#secret-local:example.org".into()],
        own_homeserver: Some("secret-hs.org".into()),
        in_spaces: vec![
            "SecretParentSpace".into(),
            "!secret_space:example.org".into(),
        ],
        allow: RoomAllow {
            spaces: vec![crate::matrix::access::AllowedSpace {
                id: "!secret_allowed:example.org".into(),
                name: Some("SecretAllowedSpace".into()),
            }],
            others: 2,
            locked: None,
        },
        retention: Some(RoomRetention {
            min_lifetime: Some(Duration::from_secs(3600)),
            max_lifetime: Some(Duration::from_secs(86400)),
        }),
        ..RoomDetails::default()
    };
    let cmds_dbg = format!("{cmds:?}");
    for secret in [
        "secret-room-avatar",
        "secret bytes",
        "secret-main",
        "secret-alt",
        "secret-local",
        "secret_r",
        "secret_added",
        "secret_removed",
    ] {
        assert!(!cmds_dbg.contains(secret), "{secret} leaked in {cmds_dbg}");
    }
    let details_dbg = format!("{details:?}");
    for secret in [
        "secret-main",
        "secret-alt",
        "secret-local",
        "SecretRoom",
        "SecretTopic",
        "secret-mxc",
        "secret-hs",
        "SecretParentSpace",
        "!secret_space:example.org",
        "secret_allowed",
        "SecretAllowedSpace",
    ] {
        assert!(
            !details_dbg.contains(secret),
            "{secret} leaked in {details_dbg}"
        );
    }
    assert!(details_dbg.contains("2 spaces"), "{details_dbg}");
    assert!(
        details_dbg.contains("RoomAllow(1 spaces, 2 others, locked: None)"),
        "{details_dbg}"
    );
    assert!(details_dbg.contains("retention: Some("), "{details_dbg}");
    assert!(
        RoomRetention {
            min_lifetime: None,
            max_lifetime: None,
        }
        .is_empty()
    );
    assert!(
        !RoomRetention {
            min_lifetime: Some(Duration::from_secs(1)),
            max_lifetime: None,
        }
        .is_empty()
    );
}
