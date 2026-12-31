//! More windows for the tests that look at what is drawn ([`extra_sweep_fixtures`]): the same ones
//! as in `windows.rs`, but with rows and long texts in them, after an error, or on another page.
//! These are the ones in which something gets too wide or lies over something else.

use super::Fixture;
use super::windows::room_info_base;
use crate::action::Action;
use crate::app::collect::{self, CatchUpPopup, CatchUpStage, Of};
use crate::app::question::About;
use crate::devices::{KeysPopup, KeysStage, SessionStage, SessionsPopup, SignOut};
use crate::lineedit::LineEdit;
use crate::manage::{
    Click, InfoPopup, InfoRow, NewPopup, OnTop, SettingSubview, Stage as NewStage,
};
use crate::matrix::{RoomMember, VerifyStage, VerifyUpdate};
use crate::modal::{LoginForm, Modal, PollFormPopup};
use crate::verify::VerifyPopup;

fn full_room_details_for_sweep() -> crate::matrix::RoomDetails {
    use crate::matrix::{
        KnownRules, MemberRole, RoomDetails, RoomHistory, RoomJoinRule, RoomPermissions,
        RoomSettingsPower,
    };
    RoomDetails {
        name: "rust".into(),
        topic: "A moderately long room topic for narrow phone layout checking.".into(),
        alias: Some("#main:example.org".into()),
        joined: 5,
        invited: 1,
        encrypted: Some(false),
        join_rule: Some(RoomJoinRule::Invite),
        known_rules: Some(KnownRules {
            knock: true,
            restricted: true,
            knock_restricted: true,
        }),
        history_visibility: Some(RoomHistory::Shared),
        canonical_alias: Some("#main:example.org".into()),
        alt_aliases: vec!["#alt1:example.org".into(), "#alt2:example.org".into()],
        local_aliases: vec!["#local:example.org".into()],
        own_homeserver: Some("example.org".into()),
        version: Some("10".into()),
        settings_power: RoomSettingsPower {
            can_join_rule: true,
            can_history: true,
            can_guests: true,
            can_encrypt: true,
            can_avatar: true,
            can_aliases: true,
            can_permissions: true,
            can_upgrade: true,
        },
        permissions: RoomPermissions::default(),
        can_rename: true,
        can_set_topic: true,
        can_invite: true,
        own_power_level: 100,
        admin_count: 2,
        members: vec![
            RoomMember {
                user_id: "@alice:example.org".into(),
                name: "Alice".into(),
                role: MemberRole::Admin,
                power_level: 100,
                own: true,
                ..RoomMember::default()
            },
            RoomMember {
                user_id: "@bob:example.org".into(),
                name: "Bob".into(),
                role: MemberRole::Moderator,
                power_level: 50,
                removable: true,
                bannable: true,
                role_editable: true,
                ..RoomMember::default()
            },
            RoomMember {
                user_id: "@carol:example.org".into(),
                name: "Carol".into(),
                role: MemberRole::User,
                power_level: 0,
                invited: true,
                removable: true,
                ..RoomMember::default()
            },
            RoomMember {
                user_id: "@mallory:example.org".into(),
                name: "Mallory".into(),
                role: MemberRole::User,
                power_level: 0,
                banned: true,
                unbannable: true,
                ..RoomMember::default()
            },
        ],
        ..RoomDetails::default()
    }
}

/// Room info, once the details of the room are there.
pub(super) fn populated_room_info() -> InfoPopup {
    let mut info = room_info_base();
    info.set_details(full_room_details_for_sweep());
    info
}

/// Extra populated / subview fixtures beyond `fixtures()` so narrow-phone and
/// border/overlap checks exercise real member rows, aliases, settings subviews,
/// populated sessions, emoji verification, and login/new sub-stages.
///
/// New ones go to the end: the runs written down in `app::random` name a window by its place.
pub(in crate::app) fn extra_sweep_fixtures() -> Vec<Fixture> {
    use crate::manage::SpaceChoice;
    use crate::matrix::{RoomJoinRule, SasEmoji, Session, SessionList, SessionTrust};
    vec![
        Fixture {
            name: "extra: room info populated",
            setup: |app| {
                app.modal = Some(Modal::RoomInfo(Box::new(populated_room_info())));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info member selected",
            setup: |app| {
                let mut info = populated_room_info();
                info.select(InfoRow::Member(1));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info permissions",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::Permissions {
                    draft: crate::matrix::PermissionsEdit::default(),
                    selected: 0,
                    error: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info permissions no details",
            setup: |app| {
                let mut info = room_info_base();
                info.on_top = OnTop::Page(SettingSubview::Permissions {
                    draft: crate::matrix::PermissionsEdit::default(),
                    selected: 0,
                    error: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info upgrade confirm",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
                    focus: 2,
                    error: None,
                    scroll: 0,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info join rule",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::JoinRule { selected: 0 });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info join spaces populated",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::JoinSpaces {
                    rule: RoomJoinRule::Restricted,
                    rows: vec![
                        SpaceChoice {
                            id: "!s1:example.org".into(),
                            name: Some("Engineering".into()),
                            on: true,
                            was: true,
                        },
                        SpaceChoice {
                            id: "!s2:example.org".into(),
                            name: Some("Rust Working Group".into()),
                            on: false,
                            was: false,
                        },
                    ],
                    selected: 0,
                    focus: 0,
                    error: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info guest access",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::GuestAccess { selected: 0 });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info encrypt confirm",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                    confirm: LineEdit::new(),
                    focus: 0,
                    error: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info history",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::History { selected: 0 });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info picture",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::Picture {
                    path: LineEdit::from("room.png"),
                    focus: 0,
                    error: None,
                    notice: None,
                    picked: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info addresses populated",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::Addresses {
                    input: LineEdit::from("#new:example.org"),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info addresses confirm populated",
            setup: |app| {
                let mut info = populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::Addresses {
                    input: LineEdit::new(),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
                app.set_window_asks(Some(About::Address("#local:example.org".into())));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: sessions list populated",
            setup: |app| {
                app.devices.list = Some(Ok(SessionList {
                    vouched: true,
                    sessions: vec![
                        Session {
                            device_id: "THISDEV".into(),
                            name: Some("matrix-rat desktop".into()),
                            last_seen: Some(1_797_430_000_000),
                            last_ip: Some("198.51.100.1".into()),
                            current: true,
                            trust: SessionTrust::Verified,
                        },
                        Session {
                            device_id: "OTHERDEV".into(),
                            name: Some("Android phone".into()),
                            last_seen: Some(1_797_420_000_000),
                            last_ip: Some("192.0.2.2".into()),
                            current: false,
                            trust: SessionTrust::Unverified,
                        },
                    ],
                }));
                app.modal = Some(Modal::Sessions(Box::default()));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: verify compare flow emoji",
            setup: |app| {
                app.verify.flow = Some(VerifyUpdate {
                    flow: 1,
                    peer: "phone".into(),
                    own: true,
                    one_device: false,
                    this_device: false,
                    peer_verified: false,
                    stage: VerifyStage::Compare {
                        emoji: vec![
                            SasEmoji {
                                symbol: "🐶".into(),
                                name: "Dog".into(),
                            },
                            SasEmoji {
                                symbol: "🐱".into(),
                                name: "Cat".into(),
                            },
                            SasEmoji {
                                symbol: "🦊".into(),
                                name: "Fox".into(),
                            },
                            SasEmoji {
                                symbol: "🐸".into(),
                                name: "Frog".into(),
                            },
                            SasEmoji {
                                symbol: "🐼".into(),
                                name: "Panda".into(),
                            },
                            SasEmoji {
                                symbol: "🦄".into(),
                                name: "Unicorn".into(),
                            },
                            SasEmoji {
                                symbol: "🐙".into(),
                                name: "Octopus".into(),
                            },
                        ],
                        decimals: (123, 456, 789),
                    },
                });
                app.modal = Some(Modal::Verify(VerifyPopup::flow()));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: new create",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Choose);
                popup.go(NewStage::Create);
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: new space",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Choose);
                popup.go(NewStage::CreateSpace);
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: invite",
            setup: |app| app.perform(Action::Manage(Click::Stage(NewStage::Invite))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: new browse",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Choose);
                popup.go(NewStage::Browse);
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: summary",
            setup: |app| {
                app.open_modal(Modal::Collect(collect::Popup::CatchUp(CatchUpPopup {
                    room_name: "Lunch".into(),
                    program: "summary".into(),
                    last: None,
                    stage: CatchUpStage::Done {
                        summary: (1..=30).map(|at| format!("Point {at}\n")).collect(),
                        messages: 30,
                        cut: false,
                        of: Of::Unread,
                    },
                    lines: crate::scroll::Text::default(),
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: login error",
            setup: |app| {
                let mut form = LoginForm::new(None);
                form.error = Some("Wrong password. Check your username and try again.".into());
                app.modal = Some(Modal::Login(form));
            },
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: login reauth password",
            setup: |app| {
                let target = crate::matrix::ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: "@alice:example.org".into(),
                    device_id: "DEV1".into(),
                    kind: crate::matrix::ReauthKind::Password,
                    client_id: None,
                };
                app.modal = Some(Modal::Login(LoginForm::reauth(
                    target,
                    "Session expired. Sign in again.".into(),
                )));
            },
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: login reauth browser",
            setup: |app| {
                let target = crate::matrix::ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: "@alice:example.org".into(),
                    device_id: "DEV1".into(),
                    kind: crate::matrix::ReauthKind::Browser,
                    client_id: None,
                };
                app.modal = Some(Modal::Login(LoginForm::reauth(
                    target,
                    "Session expired. Sign in again.".into(),
                )));
            },
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: verify setup password",
            setup: |app| {
                let mut popup = VerifyPopup::set_up();
                popup.password = Some(LineEdit::secret());
                app.modal = Some(Modal::Verify(popup));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: verify keys missing",
            setup: |app| {
                app.verify.security = Some(crate::matrix::Security {
                    other_devices: true,
                    recovery: crate::matrix::RecoveryStatus::NeedsKey,
                    ..crate::matrix::Security::default()
                });
                app.modal = Some(Modal::Verify(VerifyPopup::keys_missing()));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: sessions sign out password",
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::SignOut(SignOut {
                        device_id: "DEV".into(),
                        label: "laptop".into(),
                        request: None,
                        password: Some(LineEdit::secret()),
                        web: None,
                        error: None,
                        on_confirm: false,
                    }),
                    ..SessionsPopup::default()
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: poll form many answers",
            setup: |app| {
                let mut form = PollFormPopup::create("!room:example.org".into(), "Lunch?");
                for extra in ["Sushi", "Tacos", "Pasta", "Salad"] {
                    form.answers.push(LineEdit::from(extra));
                }
                app.modal = Some(Modal::PollForm(form));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: verify in place of the password",
            setup: |app| app.modal = Some(Modal::Verify(VerifyPopup::set_up_elsewhere())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: verify in place of the recovery key",
            setup: |app| app.modal = Some(Modal::Verify(VerifyPopup::keys_here())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "extra: keys new recovery key",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(true, false)),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: keys new recovery key asked again",
            setup: |app| {
                let mut form = crate::recovery::SetUpForm::new(true, false);
                form.show(crate::recovery::SetUpStep::Sure);
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(form),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: new chat starting",
            setup: |app| {
                let mut popup = first_message("Hello Bob,\nare you there?");
                popup.busy = Some("Starting the chat…");
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: new chat starting asked again",
            setup: |app| {
                let mut popup = first_message("Hello Bob,\nare you there?");
                popup.busy = Some("Starting the chat…");
                app.modal = Some(Modal::New(Box::new(popup)));
                app.set_window_asks(Some(About::Message));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: new chat not started",
            setup: |app| {
                let mut popup = first_message("Hello Bob,\nare you there?");
                popup.error = Some("Could not start the chat: the server took too long".into());
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
    ]
}

/// "New chat" with somebody, and the first message to them, begun already.
fn first_message(text: &str) -> NewPopup {
    let mut popup = NewPopup::new(NewStage::Direct);
    popup.user.set("@bob:example.org");
    popup.message.set(text);
    popup
}
