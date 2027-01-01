use super::{
    Asked, BRIDGED_NO_UPGRADE, NO_UPGRADE_RIGHTS, PERMISSIONS_NOT_YET, RoomSetting, SettingSubview,
    SpaceChoice, UPGRADED_ALREADY, address_entries, follow_allow, normalize_alias_input,
    space_choices, validate_permissions_draft,
};
use crate::lineedit::LineEdit;
use crate::manage::tests::details;
use crate::manage::{InfoPopup, InfoRow, OnTop, Pending};
use crate::matrix::{AllowLock, PermissionsEdit, RoomAllow, RoomJoinRule, RoomPermissions};
use crate::model::RoomKind;

#[test]
fn address_entries_normalize_and_permissions_validation() {
    let mut d = details(&[("admin", false)]);
    d.canonical_alias = Some("#main:example.org".into());
    d.alt_aliases = vec!["#alt:example.org".into(), "#main:example.org".into()];
    d.local_aliases = vec!["#main:example.org".into(), "#local-only:example.org".into()];
    let entries = address_entries(&d);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].alias, "#main:example.org");
    assert!(entries[0].is_canonical && entries[0].is_alt && entries[0].is_local);
    assert_eq!(entries[1].alias, "#alt:example.org");
    assert!(!entries[1].is_canonical && entries[1].is_alt && !entries[1].is_local);
    assert_eq!(entries[2].alias, "#local-only:example.org");
    assert!(!entries[2].is_canonical && !entries[2].is_alt && entries[2].is_local);

    assert_eq!(
        normalize_alias_input("chat", Some("example.org")).as_deref(),
        Ok("#chat:example.org")
    );
    assert_eq!(
        normalize_alias_input(" #other:matrix.org ", Some("example.org")).as_deref(),
        Ok("#other:matrix.org")
    );
    assert!(normalize_alias_input("chat", None).is_err());
    assert!(normalize_alias_input("   ", Some("example.org")).is_err());
    assert!(normalize_alias_input("bad alias", Some("example.org")).is_err());

    // Permissions draft validation: non-creator level cap & self-lockout guard.
    let mut perm_details = details(&[("mod", false)]);
    perm_details.own_power_level = 50;
    perm_details.settings_power.can_permissions = true;
    perm_details.permissions = RoomPermissions {
        change_settings: 50,
        power_levels_event_level: 50,
        explicit_power_levels_rule: false,
        ..RoomPermissions::default()
    };
    let mut too_high = PermissionsEdit::of(perm_details.permissions);
    too_high.next.ban = 100;
    assert!(validate_permissions_draft(&perm_details, &too_high).is_err());

    // Without permission, validation refuses.
    perm_details.settings_power.can_permissions = false;
    let unchanged = PermissionsEdit::of(perm_details.permissions);
    assert!(validate_permissions_draft(&perm_details, &unchanged).is_err());

    // Self-lockout when raising `change_settings` above own level even with lower PL cap check.
    perm_details.settings_power.can_permissions = true;
    perm_details.own_power_level = 75;
    let mut ok_mod = PermissionsEdit::of(perm_details.permissions);
    ok_mod.next.ban = 50;
    assert!(validate_permissions_draft(&perm_details, &ok_mod).is_ok());

    // Another admin lowered one while the window was open: it was not raised here.
    let mut left_alone = PermissionsEdit::of(RoomPermissions {
        ban: 100,
        change_settings: 100,
        ..perm_details.permissions
    });
    left_alone.next.invite = 50;
    assert_eq!(
        validate_permissions_draft(&perm_details, &left_alone),
        Ok(())
    );

    // Creator bypasses numeric limits.
    perm_details.own_is_creator = true;
    perm_details.own_power_level = i64::MAX;
    assert!(validate_permissions_draft(&perm_details, &too_high).is_ok());
}

#[test]
fn upgrading_is_greyed_without_the_power_in_a_bridged_room_and_once_replaced() {
    use crate::matrix::RoomSettingsPower;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    // Nothing known yet: nothing to do.
    assert_eq!(popup.upgrade_refused(), None);
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    let mut d = details(&[("admin", false)]);
    d.settings_power = RoomSettingsPower {
        can_upgrade: true,
        ..RoomSettingsPower::default()
    };
    popup.set_details(d.clone());
    assert_eq!(popup.upgrade_refused(), None);
    assert!(popup.setting_editable(RoomSetting::Upgrade));
    assert!(popup.settings().contains(&RoomSetting::Upgrade));
    // Bridged: that is said as the reason.
    popup.bridged = true;
    assert_eq!(popup.upgrade_refused(), Some(BRIDGED_NO_UPGRADE));
    assert_eq!(BRIDGED_NO_UPGRADE, "A bridged room can't be upgraded here.");
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    popup.bridged = false;
    // Without the power to close the room.
    let mut weak = d.clone();
    weak.settings_power.can_upgrade = false;
    popup.set_details(weak);
    assert_eq!(popup.upgrade_refused(), Some(NO_UPGRADE_RIGHTS));
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    // Without the power, bridged or not, the power is the reason.
    popup.bridged = true;
    assert_eq!(popup.upgrade_refused(), Some(NO_UPGRADE_RIGHTS));
    popup.bridged = false;
    // The permissions not arrived yet (just joined): that is the reason, not the
    // rights, whatever the defaults meanwhile say; and an open confirmation goes.
    let mut pending = d.clone();
    pending.settings_power.can_upgrade = false;
    pending.permissions_pending = true;
    popup.set_details(pending.clone());
    assert_eq!(popup.upgrade_refused(), Some(PERMISSIONS_NOT_YET));
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
        focus: 2,
        error: None,
        scroll: 0,
    });
    popup.set_details(pending);
    assert!(popup.on_top.page().is_none());
    assert_eq!(popup.error.as_deref(), Some(PERMISSIONS_NOT_YET));
    popup.error = None;
    popup.set_details(d.clone());
    assert_eq!(popup.upgrade_refused(), None);
    // Replaced already.
    let mut done = d.clone();
    done.tombstoned = true;
    popup.set_details(done);
    assert_eq!(popup.upgrade_refused(), Some(UPGRADED_ALREADY));
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    // A space is not upgraded from here: its rooms would stay with the old one.
    let mut space = InfoPopup::for_space("!s:example.org", "Space");
    space.set_details(d);
    assert!(!space.settings().contains(&RoomSetting::Upgrade));
    assert!(!space.setting_editable(RoomSetting::Upgrade));
}

#[test]
fn the_upgrade_confirmation_goes_with_the_power_but_waits_for_its_own_answer() {
    use crate::matrix::RoomSettingsPower;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut d = details(&[("admin", false)]);
    d.settings_power = RoomSettingsPower {
        can_upgrade: true,
        ..RoomSettingsPower::default()
    };
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
        focus: 2,
        error: None,
        scroll: 0,
    });
    let mut weak = d.clone();
    weak.settings_power.can_upgrade = false;
    popup.set_details(weak);
    assert!(popup.on_top.page().is_none());
    assert!(
        popup
            .error
            .as_deref()
            .is_some_and(|e| e.contains("upgrade"))
    );
    // Under way: the tombstone the upgrade itself makes does not withdraw it.
    popup.error = None;
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
        focus: 1,
        error: None,
        scroll: 0,
    });
    popup.wait_for(Pending::Upgrade(7), "Upgrading the room…");
    let mut done = d.clone();
    done.tombstoned = true;
    popup.set_details(done.clone());
    assert!(popup.on_top.page().is_some());
    // Not under way (upgraded elsewhere): withdrawn, and said why.
    assert!(popup.answered(Pending::Upgrade(7)));
    popup.set_details(done);
    assert!(popup.on_top.page().is_none());
    assert_eq!(popup.notice.as_deref(), Some(UPGRADED_ALREADY));
}

#[test]
fn bridges_found_while_the_upgrade_is_confirmed_withdraw_it() {
    use crate::matrix::RoomSettingsPower;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut d = details(&[("admin", false)]);
    d.settings_power = RoomSettingsPower {
        can_upgrade: true,
        ..RoomSettingsPower::default()
    };
    popup.set_details(d);
    let confirm = || {
        OnTop::Page(SettingSubview::UpgradeConfirm {
            focus: 2,
            error: None,
            scroll: 0,
        })
    };
    // None found: it stays.
    popup.on_top = confirm();
    popup.set_bridged(false);
    assert!(popup.on_top.page().is_some());
    assert_eq!(popup.error, None);
    // Found: withdrawn, with the reason the row gives too.
    popup.set_bridged(true);
    assert!(popup.on_top.page().is_none());
    assert_eq!(popup.error.as_deref(), Some(BRIDGED_NO_UPGRADE));
    assert_eq!(popup.upgrade_refused(), Some(BRIDGED_NO_UPGRADE));
    // Under way already: its answer is waited for.
    popup.error = None;
    popup.set_bridged(false);
    popup.on_top = confirm();
    popup.wait_for(Pending::Upgrade(3), "Upgrading the room…");
    popup.set_bridged(true);
    assert!(popup.on_top.page().is_some());
    assert_eq!(popup.error, None);
}

#[test]
fn room_settings_rows_debug_redaction_and_permission_withdrawal() {
    use crate::matrix::{RoomJoinRule, RoomSettingsPower};

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut d = details(&[("admin", false)]);
    d.encrypted = Some(false);
    d.join_rule = Some(RoomJoinRule::Invite);
    d.settings_power = RoomSettingsPower {
        can_join_rule: true,
        can_history: true,
        can_guests: true,
        can_encrypt: true,
        can_avatar: true,
        can_aliases: true,
        can_permissions: true,
        can_upgrade: true,
    };
    d.local_aliases = vec!["#secret-alias:example.org".into()];
    popup.set_details(d.clone());

    let collapsed = popup.rows();
    let st_idx = collapsed
        .iter()
        .position(|r| *r == InfoRow::SettingsToggle)
        .unwrap();
    let mem_idx = collapsed
        .iter()
        .position(|r| *r == InfoRow::Member(0))
        .unwrap();
    assert_eq!(st_idx + 1, mem_idx);
    assert!(!collapsed.iter().any(|r| matches!(r, InfoRow::Setting(_))));

    popup.settings_open = true;
    let expanded = popup.rows();
    let exp_st = expanded
        .iter()
        .position(|r| *r == InfoRow::SettingsToggle)
        .unwrap();
    for (i, s) in RoomSetting::ALL.iter().enumerate() {
        assert_eq!(expanded[exp_st + 1 + i], InfoRow::Setting(*s));
    }
    assert_eq!(
        expanded[exp_st + 1 + RoomSetting::ALL.len()],
        InfoRow::Member(0)
    );

    assert!(popup.setting_editable(RoomSetting::JoinRule));
    assert!(popup.setting_editable(RoomSetting::Encryption));
    assert!(popup.setting_editable(RoomSetting::Direct));

    // A rule that lets the members of a space in can be changed, as the plain ones.
    for rule in RoomJoinRule::EDITABLE {
        let mut other = d.clone();
        other.join_rule = Some(rule);
        popup.set_details(other);
        assert!(popup.setting_editable(RoomSetting::JoinRule), "{rule:?}");
    }
    // A private or custom one is not, even if the power permits state events.
    for rule in [RoomJoinRule::Private, RoomJoinRule::Custom] {
        let mut other = d.clone();
        other.join_rule = Some(rule);
        other.encrypted = Some(true);
        popup.set_details(other);
        assert!(!popup.setting_editable(RoomSetting::JoinRule), "{rule:?}");
        assert!(!popup.setting_editable(RoomSetting::Encryption));
        assert!(popup.setting_editable(RoomSetting::Direct));
    }

    // Debug redaction across all SettingSubview variants.
    let views = [
        SettingSubview::JoinRule { selected: 0 },
        SettingSubview::JoinSpaces {
            rule: RoomJoinRule::Restricted,
            rows: vec![SpaceChoice {
                id: "!secret-space:example.org".into(),
                name: Some("SECRET_SPACE".into()),
                on: true,
                was: false,
            }],
            selected: 0,
            focus: 0,
            error: Some("SECRET_ERR".into()),
        },
        SettingSubview::GuestAccess { selected: 0 },
        SettingSubview::ListConfirm {
            focus: 1,
            scroll: 0,
        },
        SettingSubview::History { selected: 1 },
        SettingSubview::EncryptConfirm {
            confirm: LineEdit::with_text("SECRET_CONFIRM"),
            focus: 0,
            error: Some("SECRET_ERR".into()),
        },
        SettingSubview::Picture {
            path: LineEdit::with_text("/tmp/secret-pic.png"),
            focus: 0,
            error: Some("SECRET_ERR".into()),
            notice: Some("SECRET_NOTE".into()),
            picked: Some(crate::files::Source::Bytes {
                name: "secret-picked.png".into(),
                mime: "image/png".into(),
                data: b"SECRET_BYTES".to_vec().into(),
                video: None,
                small: None,
            }),
        },
        SettingSubview::Addresses {
            input: LineEdit::with_text("#secret-typed:example.org"),
            focus: 0,
            selected: 0,
            error: Some("SECRET_ERR".into()),
            notice: Some("SECRET_NOTE".into()),
        },
        SettingSubview::Permissions {
            draft: PermissionsEdit::default(),
            selected: 0,
            error: Some("SECRET_ERR".into()),
        },
        SettingSubview::UpgradeConfirm {
            focus: 1,
            error: Some("SECRET_ERR".into()),
            scroll: 0,
        },
    ];
    let dbg = format!("{views:?}");
    for secret in [
        "SECRET_CONFIRM",
        "SECRET_ERR",
        "SECRET_NOTE",
        "secret-pic",
        "SECRET_BYTES",
        "secret-typed",
        "secret-space",
        "SECRET_SPACE",
    ] {
        assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
    }

    // Permission loss withdraws active editing subviews in set_details.
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::Picture {
        path: LineEdit::new(),
        focus: 0,
        error: None,
        notice: None,
        picked: None,
    });
    let mut revoked = d.clone();
    revoked.settings_power.can_avatar = false;
    popup.set_details(revoked);
    assert!(popup.on_top.page().is_none());
    assert!(popup.error.is_some());

    // Encryption becoming true withdraws EncryptConfirm with notice.
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
        confirm: LineEdit::new(),
        focus: 0,
        error: None,
    });
    let mut now_enc = d;
    now_enc.encrypted = Some(true);
    popup.set_details(now_enc);
    assert!(popup.on_top.page().is_none());
    assert!(popup.notice.is_some());
}

fn allowed(id: &str, name: Option<&str>) -> crate::matrix::AllowedSpace {
    crate::matrix::AllowedSpace {
        id: id.to_owned(),
        name: name.map(str::to_owned),
    }
}

#[test]
fn an_answer_counts_only_for_the_request_waited_for() {
    let mut asked = Asked::<bool>::default();
    assert!(asked.value().is_none());
    // Never asked.
    asked.answer(1, Ok(true));
    assert!(asked.value().is_none());
    asked.ask(2);
    asked.ask(3);
    asked.answer(2, Ok(true));
    assert!(asked.value().is_none());
    asked.answer(3, Ok(false));
    assert_eq!(asked.known(), Some(&false));
    // Asked again, what is known stays until the answer; a failure does not.
    asked.ask(4);
    assert_eq!(asked.known(), Some(&false));
    asked.answer(4, Err("no".into()));
    assert_eq!(asked.known(), None);
    assert!(asked.value().is_some());
    asked.ask(5);
    assert!(asked.value().is_none());
    // A change of ours is newer than an answer still on its way.
    asked.set(Ok(true));
    asked.answer(5, Ok(false));
    assert_eq!(asked.known(), Some(&true));
    // The connection goes: what is known stays, what is waited for does not come.
    asked.ask(6);
    asked.give_up();
    assert_eq!(asked.known(), Some(&true));
    let mut asked = Asked::<bool>::default();
    asked.give_up();
    assert!(asked.value().is_none());
    asked.ask(7);
    asked.give_up();
    assert!(matches!(asked.value(), Some(Err(_))));
}

#[test]
fn the_spaces_to_choose_from_are_the_rooms_own_first_and_follow_it() {
    let mut allow = RoomAllow {
        spaces: vec![allowed("!a", None), allowed("!b", Some("Old name"))],
        ..RoomAllow::default()
    };
    let mut rows = space_choices(
        &allow,
        [
            ("!c".to_owned(), "C".to_owned()),
            ("!b".to_owned(), "B".to_owned()),
            ("!d".to_owned(), "D".to_owned()),
        ],
    );
    let shown = |rows: &[SpaceChoice]| -> Vec<(String, Option<String>, bool, bool)> {
        rows.iter()
            .map(|row| (row.id.clone(), row.name.clone(), row.on, row.was))
            .collect()
    };
    let row =
        |id: &str, name: Option<&str>, on, was| (id.to_owned(), name.map(str::to_owned), on, was);
    assert_eq!(
        shown(&rows),
        [
            row("!a", None, true, true),
            row("!b", Some("B"), true, true),
            row("!c", Some("C"), false, false),
            row("!d", Some("D"), false, false),
        ]
    );
    // The user takes out B and lets C in; someone else takes out A and B, and lets
    // D and one more in. No row moves, and what the user did stays.
    rows[1].on = false;
    rows[2].on = true;
    allow.spaces = vec![allowed("!d", None), allowed("!e", None)];
    follow_allow(&mut rows, &allow);
    assert_eq!(
        shown(&rows),
        [
            row("!a", None, false, false),
            row("!b", Some("B"), false, false),
            row("!c", Some("C"), true, false),
            row("!d", Some("D"), true, true),
            row("!e", None, true, true),
        ]
    );
    // The user gets into E: its name is known from now on. D is called as the room list
    // calls it, whatever the room says.
    allow.spaces = vec![allowed("!d", Some("Other")), allowed("!e", Some("E"))];
    follow_allow(&mut rows, &allow);
    assert_eq!(
        shown(&rows)[3..],
        [
            row("!d", Some("D"), true, true),
            row("!e", Some("E"), true, true),
        ]
    );
}

/// The versions the reasons name are the ones ruma's own rules for them begin with.
#[test]
fn the_versions_named_for_the_rules_of_spaces_are_the_ones_that_have_them() {
    use matrix_sdk::ruma::RoomVersionId as Version;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    assert_eq!(popup.join_rule_refused(RoomJoinRule::Restricted), None);
    for (version, knock, restricted, knock_restricted) in [
        (Version::V1, false, false, false),
        (Version::V6, false, false, false),
        (Version::V7, true, false, false),
        (Version::V8, true, true, false),
        (Version::V9, true, true, false),
        (Version::V10, true, true, true),
        (Version::V11, true, true, true),
        (Version::V12, true, true, true),
    ] {
        let mut d = details(&[]);
        d.join_rule = Some(RoomJoinRule::Invite);
        d.known_rules = crate::matrix::KnownRules::of(&version);
        assert!(d.known_rules.is_some(), "{version}");
        popup.set_details(d);
        let refused = |rule| popup.join_rule_refused(rule);
        assert_eq!(
            refused(RoomJoinRule::Restricted),
            (!restricted).then_some("needs room version 8 or newer"),
            "{version}"
        );
        assert_eq!(
            refused(RoomJoinRule::KnockRestricted),
            (!knock_restricted).then_some("needs room version 10 or newer"),
            "{version}"
        );
        assert_eq!(
            refused(RoomJoinRule::Knock),
            (!knock).then_some("needs room version 7 or newer"),
            "{version}"
        );
        for rule in [RoomJoinRule::Invite, RoomJoinRule::Public] {
            assert_eq!(refused(rule), None, "{version}");
        }
    }
    // The rule a room has already was possible, whatever its version is said to know;
    // and of a version not known here, knocking is left to the server.
    let mut d = details(&[]);
    d.join_rule = Some(RoomJoinRule::Knock);
    d.known_rules = crate::matrix::KnownRules::of(&Version::V1);
    popup.set_details(d.clone());
    assert_eq!(popup.join_rule_refused(RoomJoinRule::Knock), None);
    d.join_rule = Some(RoomJoinRule::Invite);
    d.known_rules = None;
    popup.set_details(d);
    assert_eq!(popup.join_rule_refused(RoomJoinRule::Knock), None);
}

#[test]
fn a_locked_list_of_spaces_locks_the_rule_that_uses_it_and_no_other() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    for lock in [AllowLock::TooLong, AllowLock::Unreadable] {
        for rule in RoomJoinRule::EDITABLE {
            let mut d = details(&[]);
            d.settings_power.can_join_rule = true;
            d.join_rule = Some(rule);
            d.allow.locked = Some(lock);
            popup.set_details(d.clone());
            assert_eq!(
                popup.setting_editable(RoomSetting::JoinRule),
                !rule.through_spaces(),
                "{lock:?} {rule:?}"
            );
            assert_eq!(
                popup.join_rule_locked(),
                rule.through_spaces().then(|| lock.reason())
            );
            assert!(popup.join_rule_refused(RoomJoinRule::Restricted).is_some());
            assert_eq!(popup.join_rule_refused(RoomJoinRule::Public), None);
            d.allow.locked = None;
            popup.set_details(d);
            assert!(popup.setting_editable(RoomSetting::JoinRule));
        }
    }
}
