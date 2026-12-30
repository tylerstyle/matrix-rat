use super::{allowed_spaces, short_confirm};
use crate::app::App;
use crate::app::question::About;
use crate::manage::{Click, InfoPopup, OnTop, PermAction, SettingSubview, SpaceChoice};
use crate::matrix::{RoomAllow, RoomDetails, RoomJoinRule};
use crate::modal::Modal;
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::roominfo::hit;
use crate::ui::roominfo::tests::full_settings_details;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

/// Two names at most, and every other condition counted.
#[test]
fn the_spaces_of_a_join_rule_fit_one_line_and_none_is_left_out_unsaid() {
    let line = |names: &[Option<&str>], others| {
        allowed_spaces(&RoomAllow {
            spaces: names
                .iter()
                .enumerate()
                .map(|(n, name)| crate::matrix::AllowedSpace {
                    id: format!("!hidden{n}:example.org"),
                    name: name.map(str::to_owned),
                })
                .collect(),
            others,
            locked: None,
        })
        .map(|(names, more)| format!("{names}{more}"))
    };
    assert_eq!(line(&[], 0), None);
    assert_eq!(line(&[], 1).as_deref(), Some("1 other condition"));
    assert_eq!(line(&[], 3).as_deref(), Some("3 other conditions"));
    assert_eq!(line(&[Some("A")], 0).as_deref(), Some("A"));
    assert_eq!(
        line(&[Some("A"), None], 0).as_deref(),
        Some("A, a space you are not in")
    );
    assert_eq!(
        line(&[None, None], 0).as_deref(),
        Some("a space you are not in (+1)")
    );
    assert_eq!(
        line(&[Some("A"), Some("B"), Some("C")], 2).as_deref(),
        Some("A, B (+3)")
    );
}

fn render_setting_subview_with_info_error(
    details: RoomDetails,
    subview: SettingSubview,
    platform: crate::platform::Platform,
    (info_error, asks_to_delete): (Option<&str>, Option<&str>),
    screen_w: u16,
    screen_h: u16,
) -> (App, Rect, Vec<String>) {
    let mut app = App::demo();
    app.set_platform(platform);
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(details);
    info.on_top = OnTop::Page(subview);
    info.error = info_error.map(str::to_owned);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    if let Some(address) = asks_to_delete {
        app.set_window_asks(Some(About::Address(address.to_owned())));
    }
    let mut terminal = Terminal::new(TestBackend::new(screen_w, screen_h)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay = app
        .hits
        .last_rect_of(HitId::Overlay)
        .unwrap_or_else(|| panic!("missing overlay at {screen_w}x{screen_h}"));
    let buf = terminal.backend().buffer();
    let inner = Rect::new(
        overlay.x + 2,
        overlay.y + 1,
        overlay.width.saturating_sub(4),
        overlay.height.saturating_sub(2),
    );
    let lines = (inner.y..inner.bottom())
        .map(|y| {
            (inner.x..inner.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    (app, inner, lines)
}

fn render_setting_subview(
    details: RoomDetails,
    subview: SettingSubview,
    platform: crate::platform::Platform,
    screen_w: u16,
    screen_h: u16,
) -> (App, Rect, Vec<String>) {
    let says = (None, None);
    render_setting_subview_with_info_error(details, subview, platform, says, screen_w, screen_h)
}

fn assert_subview_hits_inside(app: &App, inner: Rect, ctx: &str) {
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(hit(Click::SettingChoice(i)));
        ids.push(hit(Click::SettingSlot(i)));
        ids.push(hit(Click::AddressRow(i)));
        ids.push(hit(Click::AddressMakeMain(i)));
        ids.push(hit(Click::AddressPublishAlt(i)));
        ids.push(hit(Click::AddressUnpublish(i)));
        ids.push(hit(Click::AddressDeleteLocal(i)));
    }
    for row_idx in 0..PermAction::ALL.len() {
        for &(level, _) in &PermAction::LEVELS {
            ids.push(hit(Click::PermSet(row_idx, level)));
        }
    }
    for target in [
        InputTarget::RoomSettingEncrypt,
        InputTarget::RoomSettingAvatar,
        InputTarget::RoomSettingAlias,
    ] {
        ids.push(HitId::Input(target));
        ids.push(HitId::InputLabel(target));
    }
    for id in ids {
        if let Some(r) = app.hits.rect_of(id) {
            assert!(
                r.x >= inner.x
                    && r.right() <= inner.right()
                    && r.y >= inner.y
                    && r.bottom() <= inner.bottom(),
                "{ctx}: hit {id:?} rect {r:?} lies outside inner {inner:?}"
            );
        }
    }
}

/// Tab went to `[Back]` of the room's picture on a phone, where there was no room for it.
#[test]
fn a_button_tab_reaches_in_a_room_setting_is_drawn_at_every_width_of_a_phone() {
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::lineedit::LineEdit;
    use crate::matrix::PermissionsEdit;
    use crate::platform::Platform;

    let focused = |app: &App| -> Option<usize> {
        let Some(Modal::RoomInfo(info)) = &app.modal else {
            panic!("room info is not open");
        };
        match info.on_top.page().expect("a setting is open") {
            SettingSubview::EncryptConfirm { focus, .. }
            | SettingSubview::JoinSpaces { focus, .. }
            | SettingSubview::ListConfirm { focus, .. }
            | SettingSubview::UpgradeConfirm { focus, .. }
            | SettingSubview::Picture { focus, .. }
            | SettingSubview::Addresses { focus, .. } => (*focus > 0).then_some(*focus),
            SettingSubview::Permissions { selected, .. } => {
                selected.checked_sub(PermAction::ALL.len())
            }
            SettingSubview::JoinRule { .. }
            | SettingSubview::GuestAccess { .. }
            | SettingSubview::History { .. } => None,
        }
    };
    let settings = || {
        let picture = || SettingSubview::Picture {
            path: LineEdit::default(),
            focus: 0,
            error: None,
            notice: None,
            picked: None,
        };
        [
            (
                "encryption",
                2,
                SettingSubview::EncryptConfirm {
                    confirm: LineEdit::default(),
                    focus: 0,
                    error: None,
                },
            ),
            (
                "spaces",
                2,
                SettingSubview::JoinSpaces {
                    rule: RoomJoinRule::Restricted,
                    rows: Vec::new(),
                    selected: 0,
                    focus: 0,
                    error: None,
                },
            ),
            (
                "listed",
                2,
                SettingSubview::ListConfirm {
                    focus: 1,
                    scroll: 0,
                },
            ),
            (
                "upgrade",
                2,
                SettingSubview::UpgradeConfirm {
                    focus: 1,
                    error: None,
                    scroll: 0,
                },
            ),
            ("no picture", 2, picture()),
            ("picture", 3, picture()),
            (
                "addresses",
                3,
                SettingSubview::Addresses {
                    input: LineEdit::default(),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                },
            ),
            (
                "permissions",
                2,
                SettingSubview::Permissions {
                    draft: PermissionsEdit::default(),
                    selected: 0,
                    error: None,
                },
            ),
        ]
    };
    let mut wrong = Vec::new();
    for (width, height) in [(36, 7), (36, 23), (41, 7), (41, 23), (60, 20), (80, 24)] {
        for (name, buttons, subview) in settings() {
            let mut details = full_settings_details();
            details.avatar_url = (name == "picture").then(|| "mxc://example.org/pic".to_owned());
            let (mut app, ..) =
                render_setting_subview(details, subview, Platform::Terminal, width, height);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut reached = std::collections::BTreeSet::new();
            for _ in 0..5 {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Tab,
                    KeyModifiers::NONE,
                )));
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let Some(slot) = focused(&app) else {
                    continue;
                };
                reached.insert(slot);
                if app.hits.rect_of(hit(Click::SettingSlot(slot))).is_none() {
                    wrong.push(format!("{name}, button {slot}, {width}x{height}"));
                }
            }
            assert_eq!(reached.len(), buttons, "{name}: {reached:?}");
        }
    }
    assert!(wrong.is_empty(), "not drawn: {wrong:#?}");
}

#[test]
fn every_room_setting_subview_stays_usable_in_short_windows() {
    use crate::lineedit::LineEdit;
    use crate::matrix::{KnownRules, PermissionsEdit};
    use crate::platform::Platform;

    let sample_spaces = vec![
        SpaceChoice {
            id: "!s0:example.org".into(),
            name: Some("Alpha Space".into()),
            on: true,
            was: true,
        },
        SpaceChoice {
            id: "!s1:example.org".into(),
            name: Some("Beta Space".into()),
            on: false,
            was: false,
        },
        SpaceChoice {
            id: "!s2:example.org".into(),
            name: Some("Gamma Space".into()),
            on: false,
            was: false,
        },
        SpaceChoice {
            id: "!s3:example.org".into(),
            name: Some("Delta Space".into()),
            on: true,
            was: true,
        },
        SpaceChoice {
            id: "!s4:example.org".into(),
            name: Some("Omega Space".into()),
            on: false,
            was: false,
        },
    ];

    let widths = [36u16, 41, 60, 80, 100];
    let heights = 6u16..=24;

    for w in widths {
        for h in heights.clone() {
            let ctx = format!("{w}x{h}");
            let base = full_settings_details();

            // 1. JoinRule (first & last)
            for (sel, needle) in [(0, "▸ Invite only"), (4, "▸ Space members")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::JoinRule { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "JoinRule({sel}) {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "JoinRule({sel}) missing hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("JoinRule({sel}) {ctx}"));
            }

            // 2. GuestAccess (first & last)
            for (sel, needle) in [(0, "▸ Forbidden"), (1, "▸ Can join")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::GuestAccess { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "GuestAccess({sel}) {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "GuestAccess({sel}) missing hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("GuestAccess({sel}) {ctx}"));
            }

            // 3. History (first & last)
            for (sel, needle) in [(0, "▸ Shared"), (3, "▸ World readable")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::History { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "History({sel}) {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "History({sel}) missing hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("History({sel}) {ctx}"));
            }

            // 4. JoinSpaces (populated first/last + empty)
            for (sel, needle) in [(0, "Alpha Space"), (4, "Omega Space")] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::JoinSpaces {
                        rule: RoomJoinRule::Restricted,
                        rows: sample_spaces.clone(),
                        selected: sel,
                        focus: 0,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains(needle), "JoinSpaces({sel}) {ctx}:\n{text}");
                assert!(
                    text.contains("[Save]"),
                    "JoinSpaces({sel}) [Save] {ctx}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "JoinSpaces({sel}) choice hit {ctx}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "JoinSpaces({sel}) Save hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("JoinSpaces({sel}) {ctx}"));
            }
            {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::JoinSpaces {
                        rule: RoomJoinRule::KnockRestricted,
                        rows: Vec::new(),
                        selected: 0,
                        focus: 0,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("You are not in any space"),
                    "JoinSpaces(empty) {ctx}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "JoinSpaces(empty) Save hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("JoinSpaces(empty) {ctx}"));
            }

            // 5. ListConfirm
            {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::ListConfirm {
                        focus: 1,
                        scroll: 0,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    !lines[0].trim().is_empty(),
                    "ListConfirm top {ctx}:\n{text}"
                );
                assert!(text.contains("[List room]"), "ListConfirm {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "ListConfirm hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("ListConfirm {ctx}"));
            }

            // 6. UpgradeConfirm (top & bottom scroll)
            for scroll in [0usize, usize::MAX] {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::UpgradeConfirm {
                        focus: 1,
                        error: None,
                        scroll,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    !lines[0].trim().is_empty(),
                    "UpgradeConfirm({scroll}) top {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Upgrade room]"),
                    "UpgradeConfirm({scroll}) {ctx}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "UpgradeConfirm({scroll}) hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("UpgradeConfirm({scroll}) {ctx}"));
            }

            // 7. EncryptConfirm
            {
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::EncryptConfirm {
                        confirm: LineEdit::default(),
                        focus: 0,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("Type ENCRYPT"),
                    "EncryptConfirm field {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Turn encryption on]"),
                    "EncryptConfirm button {ctx}:\n{text}"
                );
                assert!(
                    app.hits
                        .rect_of(HitId::Input(InputTarget::RoomSettingEncrypt))
                        .is_some(),
                    "EncryptConfirm input hit {ctx}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "EncryptConfirm slot hit {ctx}"
                );
                let btn_rect = app
                    .hits
                    .rect_of(hit(Click::SettingSlot(1)))
                    .expect("encrypt button");
                assert!(
                    btn_rect.y < inner.bottom() - 1,
                    "EncryptConfirm button collided with status at {ctx} (inner={inner:?}, btn={btn_rect:?}):\n{text}"
                );
                if inner.height == 3 {
                    let expected = if inner.width >= 39 {
                        "Turning on encryption cannot be undone."
                    } else {
                        "This cannot be undone."
                    };
                    assert!(
                        lines.last().unwrap().contains(expected),
                        "EncryptConfirm h=3 lost warning {ctx}:\n{text}"
                    );
                }
                if inner.height == 6 {
                    let below = usize::from(btn_rect.bottom() - inner.y);
                    assert!(
                        lines[below].contains("Type ENCRYPT in capitals"),
                        "EncryptConfirm inner.height=6 mismatch {ctx}:\n{text}"
                    );
                }
                assert_subview_hits_inside(&app, inner, &format!("EncryptConfirm {ctx}"));
            }

            // 8. Picture (native & browser)
            for (platform, has_pic, label) in [
                (Platform::Terminal, false, "Image path"),
                (Platform::Browser, true, "Picture"),
            ] {
                let mut details = base.clone();
                details.avatar_url = has_pic.then(|| "mxc://example.org/pic".to_owned());
                let (app, inner, lines) = render_setting_subview(
                    details,
                    SettingSubview::Picture {
                        path: LineEdit::default(),
                        focus: 0,
                        error: None,
                        notice: None,
                        picked: None,
                    },
                    platform,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains(label),
                    "Picture({platform:?}) label {ctx}:\n{text}"
                );
                // Beside "[Remove]" there is no room for more on a narrow phone.
                let set = match has_pic && inner.width < 31 {
                    true => "[Set]",
                    false => "[Set picture]",
                };
                assert!(
                    text.contains(set),
                    "Picture({platform:?}) button {ctx}:\n{text}"
                );
                assert!(
                    app.hits
                        .rect_of(HitId::Input(InputTarget::RoomSettingAvatar))
                        .is_some(),
                    "Picture({platform:?}) input hit {ctx}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                    "Picture({platform:?}) slot hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Picture({platform:?}) {ctx}"));
            }

            // 9. Addresses (editable, empty, confirm_delete, error+confirm_delete, read-only)
            for (sel, focus) in [(0, 0), (3, 0), (3, 1)] {
                let expected = ["#main", "#alt1", "#alt2", "#local"][sel];
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus,
                        selected: sel,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                let row_r = app
                    .hits
                    .rect_of(hit(Click::AddressRow(sel)))
                    .unwrap_or_else(|| panic!("Addresses({sel},{focus}) row hit {ctx}"));
                let row_line = &lines[(row_r.y - inner.y) as usize];
                assert!(
                    row_line.contains(expected),
                    "Addresses({sel},{focus}) row {ctx} missing {expected}:\n{text}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Addresses({sel},{focus}) {ctx}"));
                if sel == 3 && (w == 36 || w == 41) {
                    let has_two_rows = inner.height == 5 || inner.height == 6 || inner.height >= 8;
                    for click in [
                        Click::AddressMakeMain(3),
                        Click::AddressPublishAlt(3),
                        Click::AddressDeleteLocal(3),
                    ] {
                        let pill_r = app.hits.rect_of(hit(click));
                        if has_two_rows {
                            let pr = pill_r.unwrap_or_else(|| {
                                panic!("Addresses(3,{focus}) missing {click:?} at {ctx} (inner={inner:?}):\n{text}")
                            });
                            assert!(
                                pr.y == row_r.y + 1 && pr.y < inner.bottom() - 1,
                                "Addresses(3,{focus}) {click:?} wrong row at {ctx} (row={row_r:?}, pill={pr:?}, inner={inner:?}):\n{text}"
                            );
                        } else {
                            assert!(
                                pill_r.is_none(),
                                "Addresses(3,{focus}) unexpected inline {click:?} when avail==1 at {ctx} (inner={inner:?}):\n{text}"
                            );
                        }
                    }
                }
                if inner.height >= 4 || focus == 0 {
                    assert!(
                        app.hits
                            .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                            .is_some(),
                        "Addresses({sel},{focus}) input hit {ctx}"
                    );
                }
                if inner.height >= 4 || focus > 0 {
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "Addresses({sel},{focus}) button hit {ctx}"
                    );
                }
            }
            {
                let mut empty = base.clone();
                empty.canonical_alias = None;
                empty.alt_aliases.clear();
                empty.local_aliases.clear();
                let (app, inner, lines) = render_setting_subview(
                    empty,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 0,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(text.contains("Address"), "Addresses(empty) {ctx}:\n{text}");
                assert!(
                    text.contains("[Create local]"),
                    "Addresses(empty) button {ctx}:\n{text}"
                );
                assert!(
                    app.hits
                        .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                        .is_some(),
                    "Addresses(empty) input hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Addresses(empty) {ctx}"));
            }
            for with_local_err in [false, true] {
                let mut details = base.clone();
                if with_local_err {
                    details.local_aliases_error = Some("Alias fetch failed".into());
                }
                let (app, inner, lines) = render_setting_subview_with_info_error(
                    details,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 3,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    (None, Some("#local:example.org")),
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("click again to confirm."),
                    "Addresses(confirm,err={with_local_err}) {ctx}:\n{text}"
                );
                if inner.height >= 7 {
                    assert!(
                        text.contains("Delete local"),
                        "Addresses(confirm,err={with_local_err}) heading {ctx}:\n{text}"
                    );
                }
                let row_r = app
                    .hits
                    .rect_of(hit(Click::AddressRow(3)))
                    .unwrap_or_else(|| panic!("Addresses(confirm,err={with_local_err}) hit {ctx}"));
                let row_line = &lines[(row_r.y - inner.y) as usize];
                assert!(
                    row_line.contains("#local"),
                    "Addresses(confirm,err={with_local_err}) row {ctx}:\n{text}"
                );
                assert_subview_hits_inside(
                    &app,
                    inner,
                    &format!("Addresses(confirm,err={with_local_err}) {ctx}"),
                );
                if with_local_err && inner.height >= 7 {
                    assert!(
                        text.contains("Alias fetch failed"),
                        "Addresses(confirm+err) lost local error {ctx}:\n{text}"
                    );
                }
            }
            // An error, of the room before or in this window since, does not hide the
            // question in short windows.
            for error in [None, Some("Could not publish it")] {
                let (app, inner, lines) = render_setting_subview_with_info_error(
                    base.clone(),
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 3,
                        error: error.map(str::to_owned),
                        notice: None,
                    },
                    Platform::Terminal,
                    (Some("Old room error"), Some("#local:example.org")),
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("click again to confirm."),
                    "Addresses(confirm+old info.error) {ctx}:\n{text}"
                );
                if inner.height >= 7 {
                    assert!(
                        text.contains("Delete local"),
                        "Addresses(confirm+old info.error) heading {ctx}:\n{text}"
                    );
                }
                let row_r = app
                    .hits
                    .rect_of(hit(Click::AddressRow(3)))
                    .unwrap_or_else(|| panic!("Addresses(confirm+old info.error) row hit {ctx}"));
                assert!(
                    lines[(row_r.y - inner.y) as usize].contains("#local"),
                    "Addresses(confirm+old info.error) row {ctx}:\n{text}"
                );
                assert_subview_hits_inside(
                    &app,
                    inner,
                    &format!("Addresses(confirm+old info.error) {ctx}"),
                );
            }
            {
                let mut ro = base.clone();
                ro.settings_power.can_aliases = false;
                ro.local_aliases_error = Some("Alias fetch failed".into());
                let (app, inner, lines) = render_setting_subview(
                    ro,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 3,
                        error: None,
                        notice: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains("Main address:"),
                    "Addresses(ro) {ctx}:\n{text}"
                );
                assert!(text.contains("#local"), "Addresses(ro) row {ctx}:\n{text}");
                assert!(
                    app.hits.rect_of(hit(Click::AddressRow(3))).is_some(),
                    "Addresses(ro) hit {ctx}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Addresses(ro) {ctx}"));
                if inner.height >= 4 {
                    assert!(
                        text.contains("Alias fetch failed"),
                        "Addresses(ro) lost local error {ctx}:\n{text}"
                    );
                }
            }

            // 10. Permissions (editable: first, last action, Save button; read-only)
            for sel in [0usize, 5, 6] {
                let action_idx = sel.min(PermAction::ALL.len() - 1);
                let (app, inner, lines) = render_setting_subview(
                    base.clone(),
                    SettingSubview::Permissions {
                        draft: PermissionsEdit::default(),
                        selected: sel,
                        error: None,
                    },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                assert!(
                    text.contains(PermAction::ALL[action_idx].label()),
                    "Permissions({sel}) label {ctx}:\n{text}"
                );
                assert!(
                    text.contains("[Save]"),
                    "Permissions({sel}) Save {ctx}:\n{text}"
                );
                if inner.width >= 32 {
                    assert!(
                        app.hits
                            .rect_of(hit(Click::PermSet(action_idx, 0)))
                            .is_some(),
                        "Permissions({sel}) perm hit {ctx}"
                    );
                }
                let save_rect = app
                    .hits
                    .rect_of(hit(Click::SettingSlot(0)))
                    .expect("Permissions Save hit");
                assert!(
                    save_rect.y < inner.bottom() - 1,
                    "Permissions({sel}) Save collided with status at {ctx} (inner={inner:?}, save={save_rect:?}):\n{text}"
                );
                assert_subview_hits_inside(&app, inner, &format!("Permissions({sel}) {ctx}"));
            }
            {
                let mut ro = base;
                ro.settings_power.can_permissions = false;
                ro.known_rules = Some(KnownRules {
                    knock: true,
                    restricted: true,
                    knock_restricted: true,
                });
                for sel in [0usize, 5] {
                    let (app, inner, lines) = render_setting_subview(
                        ro.clone(),
                        SettingSubview::Permissions {
                            draft: PermissionsEdit::default(),
                            selected: sel,
                            error: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains(PermAction::ALL[sel].label()),
                        "Permissions(ro,{sel}) {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "Permissions(ro,{sel}) Back hit {ctx}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("Permissions(ro,{sel}) {ctx}"),
                    );
                }
            }
        }
    }
}

#[test]
fn setting_picker_keeps_selected_choice_visible_across_heights_and_widths() {
    use crate::matrix::KnownRules;
    use crate::platform::Platform;

    let mut details = full_settings_details();
    details.known_rules = Some(KnownRules {
        knock: false,
        restricted: false,
        knock_restricted: false,
    });

    for w in [36u16, 41, 60, 80, 100] {
        for h in 6u16..=24 {
            for (sel, rule) in RoomJoinRule::EDITABLE.iter().enumerate() {
                let (app, _, lines) = render_setting_subview(
                    details.clone(),
                    SettingSubview::JoinRule { selected: sel },
                    Platform::Terminal,
                    w,
                    h,
                );
                let text = lines.join("\n");
                let start = format!("▸ {}", rule.label().split(' ').next().unwrap());
                assert!(
                    lines.iter().any(|l| l.starts_with(&start)),
                    "JoinRule wrapped selected choice {sel} ({rule:?}) lost its label line at {w}x{h}:\n{text}"
                );
                assert!(
                    app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                    "JoinRule wrapped selected choice {sel} missing hit at {w}x{h}"
                );
            }
        }
    }
}

/// R8 #1: tapping [Delete] / [Delete local] twice at the exact same screen coordinates
/// must confirm and delete the local alias, and the confirmation question must be whole
/// (not truncated) at upright phone widths (36 and 41 columns) as well as desktop.
#[test]
fn address_delete_button_stays_under_finger_and_question_is_whole() {
    use crate::config::Config;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::lineedit::LineEdit;
    use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle};
    use crate::platform::Platform;

    let click_at = |column: u16, row: u16| {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let rejoin = |lines: &[String]| -> String {
        lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };

    let long_alias = "#very-long-local-room-address-name-for-phone-testing-12345:example.org";
    assert_eq!(long_alias.len(), 70);

    for (w, h, many_aliases, local_alias) in [
        (36u16, 23u16, false, "#local:example.org"),
        (41, 23, false, "#local:example.org"),
        (41, 23, true, "#local:example.org"),
        (36, 23, false, long_alias),
        (41, 23, false, long_alias),
        (60, 23, false, "#local:example.org"),
        (80, 24, false, "#local:example.org"),
        (80, 24, false, long_alias),
    ] {
        let (handle, mut rx) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        app.set_platform(Platform::Browser);
        app.set_key_bar(w < 60);
        app.rooms.push(crate::model::Room::new(
            "!room:example.org",
            "rust",
            crate::model::RoomKind::Room,
        ));
        app.active = 0;

        let mut details = full_settings_details();
        details.local_aliases = vec![local_alias.to_owned()];
        if many_aliases {
            details.alt_aliases = (1..=16)
                .map(|i| format!("#alt{i:02}:example.org"))
                .collect();
        }
        let target_idx = 1 + details.alt_aliases.len();

        let mut info = InfoPopup::new("!room:example.org", "rust", crate::model::RoomKind::Room);
        info.details = Some(details);
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: target_idx,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));

        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let draw_inner =
            |app: &mut App, terminal: &mut Terminal<TestBackend>| -> (Rect, Vec<String>) {
                terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
                let buf = terminal.backend().buffer();
                let top = (0..h)
                    .find(|&y| {
                        let row_str: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                        row_str.contains(" Room addresses ")
                    })
                    .unwrap_or_else(|| panic!("missing Room addresses popup at {w}x{h}"));
                let left = (0..w)
                    .take_while(|&x| {
                        let prefix: String = (0..=x).map(|c| buf[(c, top)].symbol()).collect();
                        !prefix.contains(" Room addresses ")
                    })
                    .filter(|&x| buf[(x, top)].symbol() == "╭")
                    .last()
                    .unwrap_or_else(|| panic!("missing popup left border at {w}x{h}"));
                let right = (left + 1..w)
                    .find(|&x| buf[(x, top)].symbol() == "╮")
                    .unwrap_or_else(|| panic!("missing popup right border at {w}x{h}"));
                let bottom = (top + 1..h)
                    .find(|&y| buf[(left, y)].symbol() == "╰")
                    .unwrap_or_else(|| panic!("missing popup bottom border at {w}x{h}"));
                let inner = Rect::new(
                    left + 2,
                    top + 1,
                    (right - left + 1).saturating_sub(4),
                    (bottom - top + 1).saturating_sub(2),
                );
                let lines = (inner.y..inner.bottom())
                    .map(|y| {
                        (inner.x..inner.right())
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect();
                (inner, lines)
            };

        let (inner1, lines1) = draw_inner(&mut app, &mut terminal);
        let del1 = app
            .hits
            .rect_of(hit(Click::AddressDeleteLocal(target_idx)))
            .unwrap_or_else(|| {
                panic!(
                    "missing Delete hit before tap 1 at {w}x{h} (many={many_aliases}):\n{}",
                    lines1.join("\n")
                )
            });
        assert!(
            del1.x >= inner1.x
                && del1.right() <= inner1.right()
                && del1.y >= inner1.y
                && del1.bottom() <= inner1.bottom(),
            "Delete hit outside inner at {w}x{h} (many={many_aliases}): del1={del1:?} inner1={inner1:?}"
        );
        assert_subview_hits_inside(&app, inner1, &format!("tap1 {w}x{h} many={many_aliases}"));

        // First tap arms confirmation without sending a delete command.
        app.on_event(click_at(del1.x, del1.y));
        let mut cmds = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        assert!(
            cmds.is_empty(),
            "first tap should only ask at {w}x{h} (many={many_aliases})"
        );

        let (inner2, lines2) = draw_inner(&mut app, &mut terminal);
        let del2 = app
            .hits
            .rect_of(hit(Click::AddressDeleteLocal(target_idx)))
            .unwrap_or_else(|| {
                panic!(
                    "missing Delete hit after tap 1 at {w}x{h} (many={many_aliases}):\n{}",
                    lines2.join("\n")
                )
            });
        assert_eq!(
            del2,
            del1,
            "Delete button moved under the finger at {w}x{h} (many={many_aliases}):\nbefore:\n{}\nafter:\n{}",
            lines1.join("\n"),
            lines2.join("\n")
        );
        // L1: the Address field and all three action buttons stay visible and clickable
        // while the confirmation is up (even with a 70-character address).
        assert!(
            app.hits
                .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                .is_some(),
            "Address input hidden while confirming at {w}x{h} ({local_alias}):\n{}",
            lines2.join("\n")
        );
        for slot in [1usize, 2, 3] {
            assert!(
                app.hits.rect_of(hit(Click::SettingSlot(slot))).is_some(),
                "SettingSlot({slot}) hidden while confirming at {w}x{h} ({local_alias}):\n{}",
                lines2.join("\n")
            );
        }
        assert_subview_hits_inside(&app, inner2, &format!("tap2 {w}x{h} many={many_aliases}"));

        // L2: the action prompt stays whole even with a 70-char address at 36 and 41 columns.
        let whole = rejoin(&lines2);
        let expected_short = short_confirm(w < 60);
        assert!(
            whole.contains("Delete local ") && whole.contains(expected_short),
            "confirmation question truncated at {w}x{h} ({local_alias}):\n{}",
            lines2.join("\n")
        );
        if w >= 80 && local_alias == "#local:example.org" {
            assert!(
                whole.contains(
                    "Delete local #local:example.org? Press Del or click again to confirm."
                ),
                "wide confirmation question changed at {w}x{h}:\n{}",
                lines2.join("\n")
            );
        }

        // Second tap at the exact same coordinates must delete the alias.
        app.clicks_apart();
        app.on_event(click_at(del1.x, del1.y));
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        assert!(
            cmds.iter().any(|cmd| matches!(
                cmd,
                MatrixCmd::Manage(ManageCmd::DeleteLocalAlias { room_id, alias })
                    if room_id == "!room:example.org" && alias == local_alias
            )),
            "second tap at same coords did not delete at {w}x{h} (many={many_aliases}): cmds={cmds:?}"
        );
    }

    // (The last address of the list is the long one.)
    let with_long_alias = || crate::matrix::RoomDetails {
        local_aliases: vec![long_alias.to_owned()],
        ..full_settings_details()
    };

    // L2 short sideways phone (41x9, 41x10, with/without key bar): the short confirmation
    // stays whole on the status row without shifting the list.
    for (w, h, key_bar) in [
        (41u16, 9u16, true),
        (41, 9, false),
        (41, 10, true),
        (41, 10, false),
        (36, 9, true),
    ] {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(with_long_alias());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Address(long_alias.to_owned())));
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let screen_text: String = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let expected_short = short_confirm(key_bar);
        assert!(
            screen_text.contains(expected_short),
            "short confirmation truncated at {w}x{h} key_bar={key_bar}:\n{screen_text}"
        );
    }

    // Narrow widths (< 36 cols): short confirmation wraps cleanly across two lines
    // without truncating or moving the delete pill between presses.
    for (w, h, key_bar, check_btn) in [
        (35u16, 20u16, false, true),
        (34, 20, false, true),
        (32, 20, false, true),
        (24, 20, false, false),
        (24, 20, true, false),
    ] {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(with_long_alias());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let before = check_btn.then(|| {
            app.hits
                .rect_of(hit(Click::AddressDeleteLocal(3)))
                .expect("delete button")
        });
        app.set_window_asks(Some(About::Address(long_alias.to_owned())));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        if let Some(before) = before {
            assert_eq!(
                app.hits.rect_of(hit(Click::AddressDeleteLocal(3))),
                Some(before),
                "delete button shifted at {w}x{h}"
            );
        }
        let buf = terminal.backend().buffer();
        let words = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
            .split(|c: char| c.is_whitespace() || matches!(c, '│' | '╭' | '╮' | '╰' | '╯'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let expected_short = short_confirm(key_bar);
        assert!(
            words.contains(expected_short),
            "short_confirm({key_bar}) cut at {w}x{h}: {words}"
        );
    }

    // When a narrow short window (24x16 + key_bar -> 4 inner rows, room=18 < 21) cannot fit
    // the wrapped confirmation without covering the field, buttons, or selected row, the
    // pending confirmation is withdrawn rather than shown truncated.
    {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(with_long_alias());
        info.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::default(),
            focus: 0,
            selected: 3,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app.set_window_asks(Some(About::Address(long_alias.to_owned())));
        let mut terminal = Terminal::new(TestBackend::new(24, 16)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(
            app.window_asks(),
            None,
            "unreadable confirmation should be cleared at 24x16+key_bar"
        );
    }
}

/// R8 #2 + L3: both irreversible encryption warning sentences must wrap and stay whole at
/// upright phone widths (36 and 41 columns), and at short sideways heights (e.g. 41x8)
/// "cannot be undone." stays whole without being cut off mid-word.
#[test]
fn encrypt_warning_is_whole_at_phone_width() {
    use crate::lineedit::LineEdit;
    use crate::platform::Platform;

    let draw_encrypt = |w: u16, h: u16, key_bar: bool| -> (App, Rect, Vec<String>) {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(full_settings_details());
        info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
            confirm: LineEdit::default(),
            focus: 0,
            error: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let top = (0..h)
            .find(|&y| {
                let row_str: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                row_str.contains(" Turn encryption ON ")
            })
            .unwrap_or_else(|| panic!("missing Turn encryption ON popup at {w}x{h}"));
        let left = (0..w)
            .take_while(|&x| {
                let prefix: String = (0..=x).map(|c| buf[(c, top)].symbol()).collect();
                !prefix.contains(" Turn encryption ON ")
            })
            .filter(|&x| buf[(x, top)].symbol() == "╭")
            .last()
            .unwrap_or_else(|| panic!("missing popup left border at {w}x{h}"));
        let right = (left + 1..w)
            .find(|&x| buf[(x, top)].symbol() == "╮")
            .unwrap_or_else(|| panic!("missing popup right border at {w}x{h}"));
        let bottom = (top + 1..h)
            .find(|&y| buf[(left, y)].symbol() == "╰")
            .unwrap_or_else(|| panic!("missing popup bottom border at {w}x{h}"));
        let inner = Rect::new(
            left + 2,
            top + 1,
            (right - left + 1).saturating_sub(4),
            (bottom - top + 1).saturating_sub(2),
        );
        let lines: Vec<String> = (inner.y..inner.bottom())
            .map(|y| {
                (inner.x..inner.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        (app, inner, lines)
    };

    for (w, h) in [(36u16, 23u16), (41, 23), (60, 23), (80, 24)] {
        let (app, inner, lines) = draw_encrypt(w, h, w < 60);
        let joined = lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        for sentence in [
            "Turning on encryption cannot be undone.",
            "You will not be able to turn encryption off later.",
        ] {
            assert!(
                joined.contains(sentence),
                "EncryptConfirm lost {sentence:?} at {w}x{h}:\n{}",
                lines.join("\n")
            );
        }
        assert!(
            joined.contains("Type ENCRYPT") && joined.contains("[Turn encryption on]"),
            "EncryptConfirm missing field/buttons at {w}x{h}:\n{}",
            lines.join("\n")
        );
        assert_subview_hits_inside(&app, inner, &format!("EncryptConfirm whole {w}x{h}"));
    }

    // L3: short sideways heights (3..=5 inner rows) keep "cannot be undone." whole.
    for (w, h, key_bar) in [
        (41u16, 8u16, true),
        (41, 9, true),
        (41, 8, false),
        (41, 7, false),
        (36, 8, true),
        (36, 9, true),
        (36, 7, false),
    ] {
        let (app, inner, lines) = draw_encrypt(w, h, key_bar);
        let joined = lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains("cannot be undone."),
            "EncryptConfirm cut warning at {w}x{h} key_bar={key_bar} (inner={inner:?}):\n{}",
            lines.join("\n")
        );
        assert!(
            joined.contains("Type ENCRYPT") && joined.contains("[Turn encryption on]"),
            "EncryptConfirm missing field/buttons at {w}x{h} key_bar={key_bar}:\n{}",
            lines.join("\n")
        );
        assert_subview_hits_inside(
            &app,
            inner,
            &format!("EncryptConfirm short {w}x{h} kb={key_bar}"),
        );
    }
}

#[test]
fn addresses_and_permissions_subviews_show_loading_without_details() {
    for subview in [
        SettingSubview::Addresses {
            input: crate::lineedit::LineEdit::new(),
            focus: 0,
            selected: 0,
            error: None,
            notice: None,
        },
        SettingSubview::Permissions {
            draft: crate::matrix::PermissionsEdit::default(),
            selected: 0,
            error: None,
        },
    ] {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        info.on_top = OnTop::Page(subview);
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(format!("{}", terminal.backend()).contains("Loading…"));
    }
}

/// A long refusal gives way to it.
#[test]
fn that_encryption_stays_on_is_said_beside_a_long_error() {
    use crate::lineedit::LineEdit;
    use crate::platform::Platform;

    let error = ["The homeserver could not turn it on just now"; 4].join(": ");
    for (w, h) in (36..=80).flat_map(|w| (6..=24).map(move |h| (w, h))) {
        let page = SettingSubview::EncryptConfirm {
            confirm: LineEdit::default(),
            focus: 0,
            error: Some(error.clone()),
        };
        let details = full_settings_details();
        let (_, inner, lines) = render_setting_subview(details, page, Platform::Terminal, w, h);
        let text = lines.join(" ");
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains("The homeserver"), "{w}x{h}: {words}");
        // With three rows there is none beside the field, the buttons and the error.
        let said = words.contains("cannot be undone.");
        assert!(said || inner.height == 3, "{w}x{h}: {words}");
    }
}

/// In these windows there is room for it, or for the second line of the hint.
#[test]
fn that_encryption_stays_on_is_said_before_the_rest_of_the_hint() {
    use crate::lineedit::LineEdit;
    use crate::platform::Platform;

    for (w, h) in [(48, 9), (35, 10)] {
        let page = SettingSubview::EncryptConfirm {
            confirm: LineEdit::default(),
            focus: 0,
            error: None,
        };
        let details = full_settings_details();
        let (_, _, lines) = render_setting_subview(details, page, Platform::Terminal, w, h);
        let text = lines.join(" ");
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let after = "You will not be able to turn encryption off later.";
        assert!(words.contains(after), "{w}x{h}: {words}");
        assert!(words.contains("Type ENCRYPT in"), "{w}x{h}: {words}");
    }
}
