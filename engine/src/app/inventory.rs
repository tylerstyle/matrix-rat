//! Step 5 inventory tests (`docs/WEB-PHASE-2.md` §3 "Two tests keep it so"):
//!
//! 1. Every action in `keymap::ACTIONS` has a way on a phone: a default key a phone
//!    keyboard or the key bar has (no Esc, Ctrl or Alt), the command palette, or an
//!    entry in one short list naming its tap target (checked wide and at 40 columns) or
//!    `BROWSER_HIDDEN_ACTIONS` (shared from `crate::platform`, never copied).
//! 2. Across every `Modal` variant and sub-state named in §3 (plus help and picture
//!    viewer), Esc and a tap on the footer's `Esc` part leave the same state; a backdrop
//!    tap leaves that state too except on Login, Recovery, Verify and busy
//!    UserInfo/OwnProfile (where a stray tap does nothing); and at 40 columns the
//!    footer's `Esc` part is drawn and tappable, with nothing on the border cut.
//!
//! The windows of its table are also where the runs of `app::random` start, in the tests
//! and in the fuzzer (the `fuzzing` feature), which has no use for the rest.

#![cfg_attr(
    not(test),
    allow(
        dead_code,
        unused_imports,
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "the tables of the tests, of which the fuzzer takes the windows"
    )
)]

use std::collections::BTreeSet;
use std::path::Path;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::App;
use super::global_search::GlobalSearch;
use crate::action::{Action, Dir, Pane};
use crate::details::DetailsPopup;
use crate::devices::{
    ExportForm, ImportForm, KeysPopup, KeysStage, Rename, SessionStage, SessionsPopup, SignOut,
};
use crate::grant::{Grant, Modules, Refusal, Step};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::keymap::{ACTIONS, DEFAULT, Editor, EditorStage, Keymap};
use crate::keywords::KeywordsPopup;
use crate::lineedit::LineEdit;
use crate::manage::{
    BanPrompt, Confirm, InfoPopup, InfoRow, NewPopup, RoleChooser, SettingSubview,
    Stage as NewStage,
};
use crate::matrix::{
    EmoteCatalog, EmotePack, GrantEnd, MatrixHandle, RoomMember, SpaceSummary, StickerItem,
    SyncStatus, VerifyStage, VerifyUpdate,
};
use crate::menu::{self, Run};
use crate::modal::{
    EmojiPicker, IgnoredUsersPopup, LoginForm, Modal, PinnedPopup, PollFormPopup, PollVotePopup,
    ReasonConfirmPopup, RecoveryForm, ReportForm, SettingsMenu, StickerPicker, ThreadsPopup,
};
use crate::model::{
    DEMO_IMAGE, ImageInfo, ImageSource, Message, PollAnswer, PollInfo, Room, RoomKind, ThreadInfo,
};
use crate::palette::{Category, ForwardTarget, Palette, Pick as RoomPick, PickItem, Target};
use crate::people::{OwnProfilePopup, UserInfoPopup};
use crate::platform::{BROWSER_HIDDEN_ACTIONS, Platform};
use crate::saved::{RemindForm, SavedPopup};
use crate::ui;
use crate::ui::hit::{Button, HitId};
use crate::verify::VerifyPopup;

fn render(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal
}

fn click(app: &mut App, col: u16, row: u16) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

fn esc(app: &mut App) {
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
}

fn cells_text(terminal: &Terminal<TestBackend>, rect: ratatui::layout::Rect) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for x in rect.x..rect.right() {
        out.push_str(buf.cell((x, rect.y)).unwrap().symbol());
    }
    out
}

/// What a popup draws on its bottom border, the row of its footer's `Esc` part: the
/// cells between the corners of the topmost `HitId::Overlay`, without the border's
/// dashes in front.
///
/// Nothing there may be cut: `popup_footer` pads what it hands the border with a space
/// on each side and makes it fit, so it starts and ends with a space. A footer too wide
/// for the row is cut from the left by ratatui instead, which leaves footer text in the
/// first cell after the corner, or in the last one before the other.
fn border_footer(label: &str, app: &App, terminal: &Terminal<TestBackend>, row: u16) -> String {
    let overlay = app
        .hits
        .last_rect_of(HitId::Overlay)
        .unwrap_or_else(|| panic!("{label}: no HitId::Overlay"));
    let cols = terminal.backend().buffer().area.width;
    assert!(
        overlay.width > 2 && overlay.bottom() == row + 1,
        "{label}: at {cols} cols the Esc part is not on the overlay's bottom border: {overlay:?}"
    );
    let inner = ratatui::layout::Rect::new(overlay.x + 1, row, overlay.width - 2, 1);
    let footer = cells_text(terminal, inner)
        .trim_start_matches('─')
        .to_owned();
    assert!(
        footer.len() > 2 && footer.starts_with(' ') && footer.ends_with(' '),
        "{label}: at {cols} cols the footer on the border was cut: {footer:?}"
    );
    footer
}

/// Actions whose default keys all require Esc, Ctrl, Alt, or a non-phone key (F-keys,
/// PgUp/PgDn, Del, Home/End, Shift-Tab, Shift-Enter) and that the command palette leaves
/// out, with the tap/gesture way that reaches each (`docs/WEB-PHASE-2.md` §3). Where
/// that way is a tap target, its `HitId` is checked in rendered demo frames: the first
/// in a wide one (160 columns), the second on a phone (40 columns: the chat, or the room
/// list shown in its place).
const TOUCH_WAYS: &[(Action, Option<HitId>, Option<HitId>, &str)] = &[
    (
        Action::OpenPalette,
        Some(HitId::Button(Button::Palette)),
        None,
        "status bar Button::Palette; browser key bar ☰ (ShellCommand::Palette)",
    ),
    (
        Action::Back,
        None,
        None,
        "popup footer HitId::PopupEscape, backdrop, CancelCompose, CloseThread, CloseChat",
    ),
    (
        Action::FocusPrev,
        Some(HitId::Pane(Pane::Sidebar)),
        Some(HitId::Do(Action::CloseChat)),
        "tap on pane (HitId::Pane), on a phone the rooms bar's label; Tab",
    ),
    (
        Action::FocusDir(Dir::Left),
        Some(HitId::Pane(Pane::Sidebar)),
        Some(HitId::Do(Action::CloseChat)),
        "tap on pane (HitId::Pane), on a phone the rooms bar's label",
    ),
    (
        Action::FocusDir(Dir::Right),
        Some(HitId::Pane(Pane::Timeline)),
        Some(HitId::Pane(Pane::Timeline)),
        "tap on pane (HitId::Pane)",
    ),
    (
        Action::FocusDir(Dir::Up),
        Some(HitId::Pane(Pane::Timeline)),
        Some(HitId::Pane(Pane::Timeline)),
        "tap on pane (HitId::Pane)",
    ),
    (
        Action::FocusDir(Dir::Down),
        Some(HitId::Pane(Pane::Composer)),
        Some(HitId::Pane(Pane::Composer)),
        "tap on pane (HitId::Pane)",
    ),
    (
        Action::RoomPrev,
        Some(HitId::Room(0)),
        Some(HitId::Room(0)),
        "tap on room (HitId::Room / HitId::BarRoom)",
    ),
    (
        Action::RoomNext,
        Some(HitId::Room(0)),
        Some(HitId::Room(0)),
        "tap on room (HitId::Room / HitId::BarRoom)",
    ),
    (
        Action::PageUp,
        None,
        None,
        "scroll the messages (swipe or wheel)",
    ),
    (
        Action::PageDown,
        None,
        None,
        "scroll the messages (swipe or wheel)",
    ),
    (
        Action::SpacePrev,
        Some(HitId::Do(Action::SpacePrev)),
        Some(HitId::Do(Action::SpacePrev)),
        "sidebar space header (HitId::Do(Action::SpacePrev)) and palette space entries",
    ),
];

/// Every action in `keymap::ACTIONS` has a way without Esc, Ctrl, Alt, or desktop-only
/// keys: a plain phone/key-bar default key, the command palette, an entry in
/// `TOUCH_WAYS`, or `BROWSER_HIDDEN_ACTIONS`.
#[test]
fn every_action_has_a_way_without_esc_ctrl_or_alt() {
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    app.user_id = Some("@you:example.org".into());
    app.set_platform(Platform::Browser);

    // Collect palette actions across normal, reply, space-selected, invite, and knock
    // states so contextual palette entries (CancelCompose, SpaceInfo, AcceptInvite,
    // DeclineInvite, WithdrawKnock) are included.
    let mut palette_actions = Vec::new();
    let collect_palette = |app: &App, out: &mut Vec<Action>| {
        let palette = Palette::open(app.palette_context());
        for entry in palette.entries {
            if let Target::Action(action) = entry.target
                && !out.contains(&action)
            {
                out.push(action);
            }
        }
    };
    collect_palette(&app, &mut palette_actions);
    app.compose_mode = crate::app::ComposeMode::Reply(0);
    collect_palette(&app, &mut palette_actions);
    app.compose_mode = crate::app::ComposeMode::Normal;
    app.spaces.push(SpaceSummary {
        id: "!space:example.org".into(),
        name: "Work".into(),
        level: 0,
        rooms: Vec::new(),
        children: Vec::new(),
        can_edit: true,
    });
    app.space_at = Some(0);
    collect_palette(&app, &mut palette_actions);
    // Render once at a wide width with a space present so every wide `HitId` in
    // `TOUCH_WAYS` (including the status bar's palette button where it fits) is verified
    // as actually registered on screen.
    app.space_at = None;
    let _ = render(&mut app, 160, 35);
    let wide_hits: Vec<HitId> = TOUCH_WAYS
        .iter()
        .filter_map(|&(_, hit, _, _)| hit)
        .filter(|&hit| app.hits.rect_of(hit).is_some())
        .collect();
    // And on a phone, where one pane fills the screen: the chat with the rooms bar
    // above it, then the room list shown in its place.
    let focus = app.focus;
    let mut phone_hits: Vec<HitId> = Vec::new();
    for list in [false, true] {
        if list {
            app.set_focus(Pane::Sidebar);
        }
        let _ = render(&mut app, 40, 30);
        assert_eq!(
            app.hits.rect_of(HitId::Pane(Pane::Sidebar)).is_some(),
            list,
            "40 columns show the chat or the room list, one at a time"
        );
        phone_hits.extend(
            TOUCH_WAYS
                .iter()
                .filter_map(|&(_, _, hit, _)| hit)
                .filter(|&hit| app.hits.rect_of(hit).is_some()),
        );
    }
    app.set_focus(focus);
    for kind in [RoomKind::Invite, RoomKind::Knock] {
        let idx = app.rooms.len();
        app.rooms
            .push(Room::new("!pending:example.org", "Pending", kind));
        app.active = idx;
        collect_palette(&app, &mut palette_actions);
    }
    // A room in a chain of replaced rooms: the ways to the new room and the old one.
    let idx = app.rooms.len();
    app.rooms.push(Room {
        lineage: crate::replaced::Lineage {
            tombstoned: true,
            successor: Some("!newer:example.org".into()),
            predecessor: Some("!older:example.org".into()),
            ..crate::replaced::Lineage::default()
        },
        ..Room::new("!middle:example.org", "Middle", RoomKind::Room)
    });
    app.active = idx;
    collect_palette(&app, &mut palette_actions);
    app.ringing_call = Some(crate::matrix::RingingCall {
        room_id: "!ring:example.org".into(),
        room_name: "Ring".into(),
        caller: "Alice".into(),
        event_id: "$ring:example.org".into(),
    });
    collect_palette(&app, &mut palette_actions);
    app.ringing_call = None;
    // People whose identity changed: what to do about them is offered.
    let room = app.room().map(|room| room.id.clone()).unwrap_or_default();
    let watch = app.identities.watch(room);
    app.identities.listed(watch, changed_people(), 2);
    collect_palette(&app, &mut palette_actions);
    app.identities.unwatch();

    // Only keys present on a phone keyboard or the browser's key bar count as plain keys
    // (no Esc, Ctrl, Alt, Shift-Enter, F-keys, PgUp/PgDn, Del, Home/End, Insert, Menu,
    // or Shift-Tab).
    let has_plain_key = |action: Action| -> bool {
        DEFAULT.iter().any(|b| {
            b.action == action
                && b.mods.is_empty()
                && matches!(
                    b.code,
                    KeyCode::Char(_)
                        | KeyCode::Enter
                        | KeyCode::Backspace
                        | KeyCode::Tab
                        | KeyCode::Left
                        | KeyCode::Right
                        | KeyCode::Up
                        | KeyCode::Down
                )
        })
    };
    let in_touch_ways =
        |action: Action| -> bool { TOUCH_WAYS.iter().any(|&(a, _, _, _)| a == action) };

    let mut uncovered = Vec::new();
    for spec in ACTIONS {
        let action = spec.action;
        let reachable = BROWSER_HIDDEN_ACTIONS.contains(&action)
            || has_plain_key(action)
            || palette_actions.contains(&action)
            || in_touch_ways(action);
        if !reachable {
            uncovered.push((action, spec.name));
        }
    }
    assert!(
        uncovered.is_empty(),
        "actions with no plain phone/key-bar default key, palette entry, touch way or browser-hidden entry: {uncovered:?}"
    );

    // No stale or redundant entries in `TOUCH_WAYS`, and every declared `HitId` is live.
    for (i, &(action, wide, phone, way)) in TOUCH_WAYS.iter().enumerate() {
        assert!(
            !TOUCH_WAYS[..i].iter().any(|&(a, _, _, _)| a == action),
            "duplicate TOUCH_WAYS entry: {action:?}"
        );
        assert!(
            !way.is_empty(),
            "TOUCH_WAYS entry for {action:?} must name its tap target"
        );
        if let Some(hit) = wide {
            assert!(
                wide_hits.contains(&hit),
                "TOUCH_WAYS hit target {hit:?} for {action:?} was not registered in a wide demo frame"
            );
        }
        if let Some(hit) = phone {
            assert!(
                phone_hits.contains(&hit),
                "TOUCH_WAYS hit target {hit:?} for {action:?} was not registered in a 40-column demo frame"
            );
        }
        assert!(
            !BROWSER_HIDDEN_ACTIONS.contains(&action),
            "TOUCH_WAYS entry {action:?} is already in BROWSER_HIDDEN_ACTIONS"
        );
        assert!(
            !has_plain_key(action),
            "TOUCH_WAYS entry {action:?} already has a plain phone/key-bar default key"
        );
        assert!(
            !palette_actions.contains(&action),
            "TOUCH_WAYS entry {action:?} is already in the command palette"
        );
    }

    // Verify "Line break" in the composer context menu works on both Terminal and Browser.
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = App::demo();
        app.set_platform(platform);
        app.set_focus(Pane::Composer);
        app.composer.set_text("ab");
        app.composer.set_cursor(1);
        app.open_menu_by_key();
        let index = match &app.modal {
            Some(Modal::Menu(menu)) => menu
                .items
                .iter()
                .position(|item| {
                    item.label == "Line break" && item.run == Some(Run::Do(Action::Newline))
                })
                .expect("\"Line break\" entry in composer menu"),
            other => panic!("expected composer menu, got {other:?}"),
        };
        app.run_menu_at(index);
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), "a\nb", "{platform:?}");
        assert_eq!(app.composer.cursor(), 2, "{platform:?}");
    }
}

/// Two people of the open room whose identity changed, one of them verified before.
fn changed_people() -> Vec<crate::identity::ChangedPerson> {
    use crate::identity::{ChangedPerson, Warning};
    vec![
        ChangedPerson::new(
            "@carol:example.org".into(),
            Some("Carol"),
            false,
            Warning::VerifiedChanged,
        ),
        ChangedPerson::new(
            "@bob:example.org".into(),
            Some("Bob"),
            false,
            Warning::Changed,
        ),
    ]
}

/// Exhaustive modal variant name so any new `Modal` variant fails to compile here until
/// the fixture table below covers it.
pub(super) fn modal_variant(modal: &Modal) -> &'static str {
    match modal {
        Modal::Login(_) => "Login",
        Modal::Recovery(_) => "Recovery",
        Modal::Emoji(_) => "Emoji",
        Modal::QuickReact(_) => "QuickReact",
        Modal::Settings(_) => "Settings",
        Modal::Verify(_) => "Verify",
        Modal::Palette(_) => "Palette",
        Modal::Search(_) => "Search",
        Modal::GlobalSearch(_) => "GlobalSearch",
        Modal::New(_) => "New",
        Modal::RoomInfo(_) => "RoomInfo",
        Modal::UserInfo(_) => "UserInfo",
        Modal::OwnProfile(_) => "OwnProfile",
        Modal::Menu(_) => "Menu",
        Modal::Keybinds(_) => "Keybinds",
        Modal::IgnoredUsers(_) => "IgnoredUsers",
        Modal::Report(_) => "Report",
        Modal::Pinned(_) => "Pinned",
        Modal::ReasonConfirm(_) => "ReasonConfirm",
        Modal::Sessions(_) => "Sessions",
        Modal::Keys(_) => "Keys",
        Modal::PollForm(_) => "PollForm",
        Modal::PollVote(_) => "PollVote",
        Modal::Stickers(_) => "Stickers",
        Modal::Details(_) => "Details",
        Modal::Threads(_) => "Threads",
        Modal::Keywords(_) => "Keywords",
        Modal::Identities(_) => "Identities",
        Modal::Doctor(_) => "Doctor",
        Modal::CrashNote(_) => "CrashNote",
        Modal::Saved(_) => "Saved",
        Modal::Collect(_) => "Collect",
        Modal::Gallery(_) => "Gallery",
        Modal::Toast(_) => "Toast",
    }
}

/// Captures the observable popup state, including sub-states that `Debug` omits or redacts.
pub(super) fn popup_state(app: &App) -> String {
    let detail = match &app.modal {
        None => "None".to_owned(),
        Some(modal) => {
            let tag = modal_variant(modal);
            let sub = match modal {
                Modal::Login(f) => format!("busy={} code={:?}", f.busy.is_some(), f.code),
                Modal::Recovery(f) => format!("busy={}", f.busy),
                Modal::Settings(m) => format!("editing={}", m.editing.is_some()),
                Modal::Keybinds(e) => format!(
                    "stage={}",
                    match e.stage {
                        EditorStage::Browse => "Browse",
                        EditorStage::Capture => "Capture",
                        EditorStage::Conflict { .. } => "Conflict",
                    }
                ),
                Modal::New(p) => format!("stage={:?},busy={}", p.stage, p.busy.is_some()),
                Modal::RoomInfo(i) => {
                    let addr_confirm = matches!(
                        &i.setting_view,
                        Some(SettingSubview::Addresses {
                            confirm_delete: Some(_),
                            ..
                        })
                    );
                    format!(
                        "editing={},ban={},role={},setting_view={},join_spaces={},addr_confirm={},confirm={},filter_empty={}",
                        i.editing.is_some(),
                        i.ban_prompt.is_some(),
                        i.role_chooser.is_some(),
                        i.setting_view.is_some(),
                        matches!(i.setting_view, Some(SettingSubview::JoinSpaces { .. })),
                        addr_confirm,
                        i.confirm.is_some(),
                        i.filter.is_empty()
                    )
                }
                Modal::UserInfo(u) => format!(
                    "busy={},ban={},role={},confirm={}",
                    u.busy.is_some(),
                    u.ban_prompt.is_some(),
                    u.role_chooser.is_some(),
                    u.confirm.is_some()
                ),
                Modal::OwnProfile(p) => format!("busy={}", p.busy.is_some()),
                Modal::Details(d) => format!("view={:?}", d.view),
                Modal::Sessions(s) => format!(
                    "stage={}",
                    match s.stage {
                        SessionStage::List => "List",
                        SessionStage::Rename(_) => "Rename",
                        SessionStage::SignOut(_) => "SignOut",
                        SessionStage::Grant(_) => "Grant",
                    }
                ),
                Modal::Keys(k) => format!(
                    "stage={}",
                    match &k.stage {
                        KeysStage::Status => "Status",
                        KeysStage::Export(_) => "Export",
                        KeysStage::Import(_) => "Import",
                        KeysStage::SetUp(form) if form.request.is_some() => "SetUp busy",
                        KeysStage::SetUp(_) => "SetUp",
                        KeysStage::Key(shown) if shown.save.is_some() => "Key saving",
                        KeysStage::Key(_) => "Key",
                        KeysStage::Catch(form) if form.request.is_some() => "Catch busy",
                        KeysStage::Catch(_) => "Catch",
                    }
                ),
                Modal::Keywords(k) => format!("confirm={}", k.confirm.is_some()),
                Modal::Saved(s) => format!(
                    "stage={}",
                    match s.stage {
                        crate::saved::Stage::List => "List",
                        crate::saved::Stage::Remind(_) => "Remind",
                    }
                ),
                Modal::Palette(p) => format!("pick={}", p.pick.is_some()),
                Modal::Verify(v) => format!("kind={:?}", v.kind),
                Modal::Emoji(_)
                | Modal::QuickReact(_)
                | Modal::Search(_)
                | Modal::GlobalSearch(_)
                | Modal::Menu(_)
                | Modal::IgnoredUsers(_)
                | Modal::Report(_)
                | Modal::Pinned(_)
                | Modal::ReasonConfirm(_)
                | Modal::PollForm(_)
                | Modal::PollVote(_)
                | Modal::Stickers(_)
                | Modal::Threads(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Collect(_)
                | Modal::Gallery(_)
                | Modal::Toast(_) => String::new(),
            };
            format!("Some({tag}:{sub})")
        }
    };
    format!(
        "{detail}|help={}|viewer={}|verify_flow={}",
        app.help_open,
        app.images.viewer_open(),
        app.verify.flow.is_some()
    )
}

pub(super) struct Fixture {
    pub(super) name: &'static str,
    pub(super) setup: fn(&mut App),
    /// True when the drawn popup has a `HitId::PopupEscape` footer target naming `Esc`.
    has_esc_footer: bool,
    /// True when a stray tap on the backdrop must leave the state unchanged.
    backdrop_ignored: bool,
}

/// A recovery key on its page, made up for the tests.
fn test_shown_key() -> crate::recovery::ShownKey {
    crate::recovery::ShownKey::new(
        crate::matrix::RecoveryKey::new(
            "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC".to_owned(),
        ),
        false,
        false,
    )
}

fn user_info_base() -> UserInfoPopup {
    UserInfoPopup::new(
        "@bob:example.org".into(),
        Some("!room:example.org".into()),
        Some("Bob".into()),
        None,
        false,
        0,
        1,
        1,
        true,
    )
}

fn room_info_base() -> InfoPopup {
    InfoPopup::new("!room:example.org", "Room", RoomKind::Room)
}

/// The sessions popup while a device is added with a QR code, at `step`.
fn add_device(app: &mut App, step: Step) {
    app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
        stage: SessionStage::Grant(Box::new(Grant::new(Some(1), step))),
        ..SessionsPopup::default()
    })));
}

/// The login screen while a login by a QR code is at `step`.
fn by_code(app: &mut App, step: crate::qr_login::Step) {
    let mut login = crate::qr_login::QrLogin::new(1);
    login.go(step);
    let mut form = LoginForm::new(None);
    form.show_code(login);
    app.modal = Some(Modal::Login(form));
}

pub(super) fn fixtures() -> Vec<Fixture> {
    vec![
        // Login: idle (no Esc footer; Esc and backdrop do nothing) and busy (Esc cancels,
        // footer Esc cancels, backdrop does nothing).
        Fixture {
            name: "login idle",
            setup: |app| app.modal = Some(Modal::Login(LoginForm::new(None))),
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login busy",
            setup: |app| {
                let mut form = LoginForm::new(None);
                form.busy = Some("Logging in…".into());
                app.modal = Some(Modal::Login(form));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // A login by a QR code: Esc stops it (or asks first), or goes back from its end.
        Fixture {
            name: "login code",
            setup: |app| {
                let code = crate::grant::Modules::new(&[7; 118]).unwrap();
                by_code(app, crate::qr_login::Step::Code(code));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code digits",
            setup: |app| {
                by_code(
                    app,
                    crate::qr_login::Step::Digits(crate::grant::Digits::new()),
                );
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code approve",
            setup: |app| {
                let user_code = Some("ABCD-EFGH".into());
                by_code(app, crate::qr_login::Step::Approve { user_code });
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code keys",
            setup: |app| by_code(app, crate::qr_login::Step::Keys { asked: None }),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code keys asked",
            setup: |app| {
                let asked = Some(crate::qr_login::KeysFocus::GoOn);
                by_code(app, crate::qr_login::Step::Keys { asked });
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code ended",
            setup: |app| {
                by_code(
                    app,
                    crate::qr_login::Step::Ended {
                        end: crate::matrix::QrLoginEnd::WrongDigits,
                        left: crate::matrix::Left::Nothing,
                    },
                );
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Recovery: idle and busy (Esc & footer close, backdrop does nothing).
        Fixture {
            name: "recovery idle",
            setup: |app| app.modal = Some(Modal::Recovery(RecoveryForm::default())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "recovery busy",
            setup: |app| {
                app.modal = Some(Modal::Recovery(RecoveryForm {
                    busy: true,
                    ..RecoveryForm::default()
                }));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Verify: status, running set-up (no buttons, only footer Esc), and compare flow
        // (backdrop does nothing on all).
        Fixture {
            name: "verify status",
            setup: |app| app.modal = Some(Modal::Verify(VerifyPopup::status())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "verify set-up running",
            setup: |app| {
                app.verify.setting_up = true;
                app.modal = Some(Modal::Verify(VerifyPopup::set_up()));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "verify compare flow",
            setup: |app| {
                app.verify.flow = Some(VerifyUpdate {
                    flow: 1,
                    peer: "phone".into(),
                    own: true,
                    this_device: true,
                    peer_verified: false,
                    stage: VerifyStage::Compare {
                        emoji: Vec::new(),
                        decimals: (1, 2, 3),
                    },
                });
                app.modal = Some(Modal::Verify(VerifyPopup::flow()));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Settings: browsing (closes) and editing a text value (steps back to browse).
        Fixture {
            name: "settings browse",
            setup: |app| app.modal = Some(Modal::Settings(SettingsMenu::default())),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "settings editing",
            setup: |app| {
                app.modal = Some(Modal::Settings(SettingsMenu {
                    editing: Some(LineEdit::from("~/Downloads")),
                    ..SettingsMenu::default()
                }));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Keybinds: browse (closes), capture (steps back), conflict (steps back).
        Fixture {
            name: "keybinds browse",
            setup: |app| {
                app.modal = Some(Modal::Keybinds(Editor::new_on(
                    &Keymap::default(),
                    app.platform,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keybinds capture",
            setup: |app| {
                let mut ed = Editor::new_on(&Keymap::default(), app.platform);
                ed.stage = EditorStage::Capture;
                app.modal = Some(Modal::Keybinds(ed));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keybinds conflict",
            setup: |app| {
                let mut ed = Editor::new_on(&Keymap::default(), app.platform);
                ed.stage = EditorStage::Conflict {
                    code: KeyCode::Char('x'),
                    mods: KeyModifiers::CONTROL,
                    displaced: Action::ToggleSidebar,
                };
                app.modal = Some(Modal::Keybinds(ed));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // New: Choose (closes), non-single sub-stage (steps back to Choose), Preview from
        // Browse (steps back to Browse).
        Fixture {
            name: "new choose",
            setup: |app| app.modal = Some(Modal::New(Box::new(NewPopup::new(NewStage::Choose)))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "new sub-stage back to choose",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Choose);
                popup.go(NewStage::Direct);
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "new preview from browse",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Browse);
                popup.go(NewStage::Preview);
                popup.preview_from_browse = true;
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // RoomInfo: main (closes), editing row, ban prompt, role chooser, setting view.
        Fixture {
            name: "room info main",
            setup: |app| app.modal = Some(Modal::RoomInfo(Box::new(room_info_base()))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info editing",
            setup: |app| {
                let mut info = room_info_base();
                info.editing = Some((InfoRow::Topic, LineEdit::from("hi")));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info ban prompt",
            setup: |app| {
                let mut info = room_info_base();
                info.ban_prompt = Some(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info role chooser",
            setup: |app| {
                let mut info = room_info_base();
                info.role_chooser = Some(RoleChooser::new(&RoomMember::default(), true, 100, 1));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info setting view",
            setup: |app| {
                let mut info = room_info_base();
                info.setting_view = Some(SettingSubview::EncryptConfirm {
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
            name: "room info spaces of a join rule",
            setup: |app| {
                let mut info = room_info_base();
                info.setting_view = Some(SettingSubview::JoinSpaces {
                    rule: crate::matrix::RoomJoinRule::Restricted,
                    rows: Vec::new(),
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
            name: "room info listing question",
            setup: |app| {
                let mut info = room_info_base();
                info.setting_view = Some(SettingSubview::ListConfirm {
                    focus: 2,
                    scroll: 0,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info confirm",
            setup: |app| {
                let mut info = room_info_base();
                info.confirm = Some(Confirm::Leave);
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info filter",
            setup: |app| {
                let mut info = room_info_base();
                info.filter = LineEdit::from("bob");
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info addresses confirm delete",
            setup: |app| {
                let mut info = room_info_base();
                info.setting_view = Some(SettingSubview::Addresses {
                    input: LineEdit::new(),
                    focus: 0,
                    selected: 0,
                    confirm_delete: Some("#old:example.org".into()),
                    error: None,
                    notice: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // UserInfo: idle (closes), ban/role/confirm sub-states (step back), busy (Esc &
        // footer close; backdrop does nothing).
        Fixture {
            name: "user info idle",
            setup: |app| app.modal = Some(Modal::UserInfo(Box::new(user_info_base()))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info ban prompt",
            setup: |app| {
                let mut popup = user_info_base();
                popup.ban_prompt = Some(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info role chooser",
            setup: |app| {
                let mut popup = user_info_base();
                popup.role_chooser = Some(RoleChooser::new(&RoomMember::default(), true, 100, 1));
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info confirm",
            setup: |app| {
                let mut popup = user_info_base();
                popup.confirm = Some(Confirm::Leave);
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info busy",
            setup: |app| {
                let mut popup = user_info_base();
                popup.busy = Some("Working…");
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // OwnProfile: idle (closes) and busy (Esc, footer tap, and backdrop all wait —
        // leaving the state unchanged, asserted explicitly below).
        Fixture {
            name: "own profile idle",
            setup: |app| {
                app.modal = Some(Modal::OwnProfile(OwnProfilePopup::new(
                    Some("@me:example.org".into()),
                    None,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "own profile busy",
            setup: |app| {
                let mut form = OwnProfilePopup::new(Some("@me:example.org".into()), None);
                form.busy = Some("Saving…");
                app.modal = Some(Modal::OwnProfile(form));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Details: Facts view (closes) and Source view (flips back to Facts).
        Fixture {
            name: "details facts",
            setup: |app| {
                let msg = Message {
                    id: "m".into(),
                    body: "hello".into(),
                    ..Message::default()
                };
                app.modal = Some(Modal::Details(Box::new(DetailsPopup::new(
                    &msg, true, true, 1,
                ))));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "details source",
            setup: |app| {
                let msg = Message {
                    id: "m".into(),
                    body: "hello".into(),
                    ..Message::default()
                };
                let mut details = DetailsPopup::new(&msg, true, true, 1);
                details.flip();
                app.modal = Some(Modal::Details(Box::new(details)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Remaining Modal variants.
        Fixture {
            name: "emoji picker",
            setup: |app| {
                app.modal = Some(Modal::Emoji(EmojiPicker::for_reaction(
                    0,
                    "$event:example.org".into(),
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "palette",
            setup: |app| app.perform(Action::OpenPalette),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "palette picker",
            setup: |app| {
                let items = vec![PickItem {
                    id: "!r:example.org".into(),
                    name: "Room".into(),
                    hint: None,
                    category: Category::Room,
                }];
                let target = ForwardTarget {
                    from_room_id: "!here:example.org".into(),
                    event_id: "$e".into(),
                    preview: "hi".into(),
                };
                app.modal = Some(Modal::Palette(Palette::open_pick(
                    &items,
                    RoomPick::Forward(target),
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "find in room",
            setup: |app| {
                app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
                app.perform(Action::Search);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "global search",
            setup: |app| app.modal = Some(Modal::GlobalSearch(GlobalSearch::new(1))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "context menu",
            setup: |app| {
                app.set_focus(Pane::Composer);
                app.open_menu_by_key();
            },
            has_esc_footer: false,
            backdrop_ignored: false,
        },
        Fixture {
            name: "ignored users",
            setup: |app| {
                app.modal = Some(Modal::IgnoredUsers(IgnoredUsersPopup::new(&[
                    "@bob:example.org".to_owned(),
                ])));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "report form",
            setup: |app| {
                app.modal = Some(Modal::Report(ReportForm::new(
                    "!room:example.org".into(),
                    "$e".into(),
                    Some("@bob:example.org".into()),
                    "Bob".into(),
                    false,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "pinned popup",
            setup: |app| {
                app.modal = Some(Modal::Pinned(PinnedPopup::open(
                    "!room:example.org".into(),
                    "Room".into(),
                    true,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "reason confirm",
            setup: |app| {
                app.modal = Some(Modal::ReasonConfirm(ReasonConfirmPopup::ban(
                    "!room:example.org".into(),
                    "@bob:example.org".into(),
                    "Bob".into(),
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions list",
            setup: |app| app.modal = Some(Modal::Sessions(Box::default())),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions rename",
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::Rename(Rename {
                        device_id: "DEV".into(),
                        name: LineEdit::from("laptop"),
                        request: None,
                        error: None,
                    }),
                    ..SessionsPopup::default()
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions sign out",
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::SignOut(SignOut {
                        device_id: "DEV".into(),
                        label: "laptop".into(),
                        request: None,
                        password: None,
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
            name: "sessions grant asking",
            setup: |app| add_device(app, Step::Asking),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant refused",
            setup: |app| add_device(app, Step::Refused(Refusal::KeysMissing)),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant code",
            setup: |app| add_device(app, Step::Code(Modules::new(&[7; 118]).unwrap())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "sessions grant digits",
            setup: |app| {
                let mut grant = Grant::new(Some(1), Step::Making);
                grant.ask_digits();
                add_device(app, grant.step);
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "sessions grant approve",
            setup: |app| {
                add_device(
                    app,
                    Step::Approve {
                        address: "https://account.example.org/link?code=ABCD-EFGH".into(),
                        at_login_server: false,
                        focus: 0,
                        opened: false,
                    },
                );
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "sessions grant done",
            setup: |app| add_device(app, Step::Done),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant ended",
            setup: |app| add_device(app, Step::Ended(GrantEnd::WrongDigits)),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys status",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Status,
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys export",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Export(ExportForm::new(Path::new("keys.txt"))),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys import",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Import(ImportForm::new()),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys set up recovery",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(false, false)),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // The hint after login: Esc is "Not now", which closes it.
        Fixture {
            name: "keys set up recovery hint",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(false, true)),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Under way: Esc steps back to the status page, and the request goes on.
        Fixture {
            name: "keys set up recovery busy",
            setup: |app| {
                let mut form = crate::recovery::SetUpForm::new(true, false);
                form.request = Some(1);
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(form),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys set up recovery password",
            setup: |app| {
                let mut form = crate::recovery::SetUpForm::new(false, false);
                form.step = crate::recovery::SetUpStep::Password {
                    field: crate::lineedit::LineEdit::secret(),
                    rejected: true,
                };
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(form),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // The key: neither Esc nor a stray tap takes it away, and the footer offers no
        // Esc.
        Fixture {
            name: "keys recovery key",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Key(test_shown_key()),
                    focus: None,
                })));
            },
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        // The switch: its recovery key is typed, Esc steps back to the status page.
        Fixture {
            name: "keys catch messages",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Catch(crate::catching::CatchForm::open(Some(
                        crate::matrix::Catching::Off,
                    ))),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Offered while the new recovery key is at hand: Esc is "Not now".
        Fixture {
            name: "keys catch messages offer",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Catch(crate::catching::CatchForm::offer(
                        test_shown_key().key().clone(),
                    )),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Naming its file: Esc steps back to the key.
        Fixture {
            name: "keys recovery key saving",
            setup: |app| {
                let mut shown = test_shown_key();
                shown.save = Some(crate::recovery::SaveForm {
                    path: crate::lineedit::LineEdit::from("recovery-key.txt"),
                    focus: 0,
                    request: None,
                    error: None,
                });
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Key(shown),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "poll form",
            setup: |app| {
                app.modal = Some(Modal::PollForm(PollFormPopup::create(
                    "!room:example.org".into(),
                    "Lunch?",
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "poll vote",
            setup: |app| {
                let poll = PollInfo {
                    question: "Lunch?".into(),
                    max_selections: 1,
                    answers: vec![PollAnswer {
                        id: "a".into(),
                        text: "Pizza".into(),
                        votes: 0,
                        own: false,
                    }],
                    ..PollInfo::default()
                };
                app.modal = Some(Modal::PollVote(PollVotePopup::from_poll(
                    "!room:example.org".into(),
                    "$poll".into(),
                    &poll,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "stickers",
            setup: |app| {
                let catalog = EmoteCatalog {
                    packs: vec![EmotePack {
                        id: "!room:example.org".into(),
                        name: "Pack".into(),
                        emojis: Vec::new(),
                        stickers: vec![StickerItem {
                            shortcode: "cat".into(),
                            name: "cat".into(),
                            url: "mxc://example.org/cat".into(),
                            pack_name: "Pack".into(),
                            dimensions: None,
                            size: None,
                            mime: None,
                        }],
                        ..EmotePack::default()
                    }],
                };
                app.modal = Some(Modal::Stickers(StickerPicker::new(
                    "!room:example.org".into(),
                    "",
                    &catalog,
                    false,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "threads",
            setup: |app| {
                app.modal = Some(Modal::Threads(ThreadsPopup::new(
                    "!room:example.org".into(),
                    "Room".into(),
                    1,
                    vec![ThreadInfo {
                        root: "$a".into(),
                        sender: "Ann".into(),
                        text: "hi".into(),
                        replies: 1,
                        latest_sender: None,
                        latest_when: None,
                        unread: false,
                        mine: false,
                    }],
                    false,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keywords",
            setup: |app| {
                app.modal = Some(Modal::Keywords(KeywordsPopup::new(Some((
                    vec!["lunch".into()],
                    1,
                )))));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keywords confirm",
            setup: |app| {
                let mut popup = KeywordsPopup::new(Some((vec!["lunch".into()], 1)));
                popup.confirm = Some("lunch".into());
                app.modal = Some(Modal::Keywords(popup));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "identities",
            setup: |app| {
                let room = app.room().map(|room| room.id.clone()).unwrap_or_default();
                let watch = app.identities.watch(room);
                app.identities.listed(watch, changed_people(), 2);
                app.perform(Action::IdentityChanges);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "doctor",
            setup: |app| app.perform(Action::Doctor),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "crash note",
            setup: |app| {
                app.set_crash_note(Some(crate::crash::format_note(
                    crate::platform::Platform::Terminal,
                    crate::crash::CrashPart::Ui,
                    Some("717c556 (release)"),
                    Some("x86_64-unknown-linux-gnu"),
                    Some("engine/src/ui/timeline.rs"),
                    Some(412),
                    Some(1_797_430_925),
                )));
                app.perform(Action::ShowCrashNote);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "saved list",
            setup: |app| app.modal = Some(Modal::Saved(SavedPopup::list())),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "saved remind form",
            setup: |app| {
                app.modal = Some(Modal::Saved(SavedPopup::form(RemindForm::new(
                    "!room:example.org".into(),
                    "$e".into(),
                    true,
                ))));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "saved remind form from list",
            setup: |app| {
                let mut popup = SavedPopup::list();
                popup.stage = crate::saved::Stage::Remind(Box::new(RemindForm::new(
                    "!room:example.org".into(),
                    "$e".into(),
                    true,
                )));
                popup.form_only = false;
                app.modal = Some(Modal::Saved(popup));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "collect archive asking",
            setup: |app| {
                let (handle, _commands) = MatrixHandle::for_test();
                app.matrix = Some(handle);
                app.focus = Pane::Timeline;
                app.timeline.selected = Some(0);
                app.perform(Action::ArchiveRoom);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "gallery list",
            setup: |app| {
                app.focus = Pane::Timeline;
                app.perform(Action::OpenGallery);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "toast details popup",
            setup: |app| {
                app.modal = Some(Modal::Toast(crate::modal::ToastPopup {
                    text: "Notifications: blocked by browser; allow them in site settings".into(),
                }));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Non-modal overlays: Help (has Esc footer + backdrop) and Picture viewer
        // (backdrop covers the whole area).
        Fixture {
            name: "help overlay",
            setup: |app| app.help_open = true,
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "picture viewer",
            setup: |app| {
                app.images.open_viewer(&ImageInfo {
                    key: DEMO_IMAGE.to_owned(),
                    source: ImageSource::Demo,
                    name: "photo.png".to_owned(),
                    caption: None,
                    dimensions: Some((10, 10)),
                    size: Some(10),
                    mime: None,
                    sticker: false,
                    blurhash: None,
                    animated: None,
                });
            },
            has_esc_footer: false,
            backdrop_ignored: false,
        },
    ]
}

fn find_backdrop_cell(app: &App, width: u16, height: u16) -> (u16, u16) {
    // Check corners first (fast path; Backdrop is always uncovered at (0, 0) for every
    // centered popup, and everywhere for the picture viewer).
    for (x, y) in [
        (0, 0),
        (width - 1, 0),
        (0, height - 1),
        (width - 1, height - 1),
    ] {
        if app.hits.at(x, y) == Some(HitId::Backdrop) {
            return (x, y);
        }
    }
    for y in 0..height {
        for x in 0..width {
            if app.hits.at(x, y) == Some(HitId::Backdrop) {
                return (x, y);
            }
        }
    }
    panic!("no Backdrop hit cell found");
}

/// Across every popup state (every `Modal` variant + sub-states, help, viewer) on both
/// platforms: Esc and a tap on the footer's `Esc` part leave the same state; a backdrop
/// tap leaves that state too except on Login, Recovery, Verify and busy
/// UserInfo/OwnProfile (where it does nothing); and at 40 columns the footer's `Esc`
/// part is drawn and works.
/// A shell gives a field to the browser by what it is said to hold: a recovery key that
/// passes for a password is offered to be saved as one.
#[test]
fn every_secret_field_says_what_it_holds() {
    use crate::app::TextKind;

    let mut keys = 0;
    for fixture in fixtures() {
        let mut app = App::demo();
        (fixture.setup)(&mut app);
        let Some(focus) = app.text_focus() else {
            continue;
        };
        let name = fixture.name;
        match focus.label() {
            "Password" => assert_eq!(focus.kind(), TextKind::ACCOUNT_PASSWORD, "{name}"),
            "Recovery key" => {
                keys += 1;
                assert_eq!(focus.kind(), TextKind::RECOVERY_KEY, "{name}");
            }
            "Passphrase" | "Once more" => {
                assert_eq!(focus.kind(), TextKind::PASSPHRASE, "{name}");
            }
            // A new secret: say here which kind it is.
            other => assert!(
                !matches!(focus.kind(), TextKind::Secret { .. }),
                "{name}: {other}"
            ),
        }
    }
    assert!(
        keys >= 2,
        "the recovery key is asked for in two places: {keys}"
    );
}

#[test]
fn every_popup_escape_footer_tap_and_backdrop_agree_and_fit_narrow() {
    let mut seen = BTreeSet::new();
    for platform in [Platform::Terminal, Platform::Browser] {
        for fixture in fixtures() {
            let label = format!("{} ({platform:?})", fixture.name);
            let make = || {
                let mut app = App::demo();
                app.set_platform(platform);
                (fixture.setup)(&mut app);
                app
            };

            // 1. Esc
            let mut app_esc = make();
            assert!(
                app_esc.modal.is_some() || app_esc.help_open || app_esc.images.viewer_open(),
                "{label}: fixture failed to open any modal or overlay"
            );
            if let Some(modal) = &app_esc.modal {
                seen.insert(modal_variant(modal));
            }
            let before = popup_state(&app_esc);
            let _ = render(&mut app_esc, 100, 35);
            esc(&mut app_esc);
            let after_esc = popup_state(&app_esc);
            // Only idle Login and busy OwnProfile intentionally wait on Esc; every other
            // fixture must change state (step back or close) so no fixture proves nothing.
            // The recovery key waits for "I've saved it" (`App::recovery_click`).
            if matches!(
                fixture.name,
                "login idle" | "own profile busy" | "keys recovery key"
            ) {
                assert_eq!(
                    after_esc, before,
                    "{label}: Esc should leave state unchanged"
                );
            } else {
                assert_ne!(after_esc, before, "{label}: Esc did not change popup state");
            }

            // 2. Footer Esc tap (wide)
            // On Browser, the emoji picker renders as the native HTML `#emoji-overlay`
            // (with its own Done/Cancel button and backdrop scrim instead of a TUI border).
            let has_tui_esc_footer = fixture.has_esc_footer
                && !(fixture.name == "emoji picker" && platform.is_browser());
            let mut wide_footer = String::new();
            let mut app_footer = make();
            let term_wide = render(&mut app_footer, 100, 35);
            if has_tui_esc_footer {
                let rect = app_footer
                    .hits
                    .last_rect_of(HitId::PopupEscape)
                    .unwrap_or_else(|| panic!("{label}: missing HitId::PopupEscape at 100 cols"));
                assert_eq!(
                    rect.height, 1,
                    "{label}: PopupEscape rect must be a single border row: {rect:?}"
                );
                let text = cells_text(&term_wide, rect);
                let trimmed = text.trim();
                assert!(
                    trimmed.contains("Esc")
                        && !trimmed.contains('·')
                        && !trimmed.contains('─')
                        && !trimmed.contains('╰')
                        && !trimmed.contains('╯'),
                    "{label}: PopupEscape rect at 100 cols must cover only the Esc part, got {text:?}"
                );
                wide_footer = border_footer(&label, &app_footer, &term_wide, rect.y);
                let cx = rect.x + rect.width / 2;
                assert_eq!(
                    app_footer.hits.at(cx, rect.y),
                    Some(HitId::PopupEscape),
                    "{label}: click target ({cx}, {}) at 100 cols did not hit PopupEscape",
                    rect.y
                );
                click(&mut app_footer, cx, rect.y);
                assert_eq!(
                    popup_state(&app_footer),
                    after_esc,
                    "{label}: footer Esc tap diverged from Esc"
                );
            } else {
                assert!(
                    app_footer.hits.last_rect_of(HitId::PopupEscape).is_none(),
                    "{label}: unexpected HitId::PopupEscape"
                );
            }

            // 3. Backdrop tap
            let mut app_bg = make();
            let _ = render(&mut app_bg, 100, 35);
            let (bx, by) = if matches!(app_bg.modal, Some(Modal::Menu(_))) {
                // Context menu closes on any click outside its overlay/items.
                (99, 34)
            } else {
                find_backdrop_cell(&app_bg, 100, 35)
            };
            click(&mut app_bg, bx, by);
            let expected_bg = if fixture.backdrop_ignored {
                &before
            } else {
                &after_esc
            };
            assert_eq!(
                &popup_state(&app_bg),
                expected_bg,
                "{label}: backdrop tap mismatch (backdrop_ignored={})",
                fixture.backdrop_ignored
            );

            // 4. Narrow 40-column screen: the footer's Esc part is drawn and works.
            if has_tui_esc_footer {
                let mut app_narrow = make();
                let term_narrow = render(&mut app_narrow, 40, 30);
                let rect = app_narrow
                    .hits
                    .last_rect_of(HitId::PopupEscape)
                    .unwrap_or_else(|| panic!("{label}: missing HitId::PopupEscape at 40 cols"));
                assert_eq!(
                    rect.height, 1,
                    "{label}: 40-col PopupEscape rect must be a single border row: {rect:?}"
                );
                let text = cells_text(&term_narrow, rect);
                let trimmed = text.trim();
                assert!(
                    trimmed.contains("Esc")
                        && !trimmed.contains('·')
                        && !trimmed.contains('─')
                        && !trimmed.contains('╰')
                        && !trimmed.contains('╯'),
                    "{label}: at 40 cols PopupEscape rect must cover only the Esc part, got {text:?}"
                );
                // The footer is drawn whole, as at 100 cols, or where it does not fit,
                // its Esc part alone; never cut. (The help's footer names scrolling
                // only where it scrolls, which may be at 40 cols alone.)
                let narrow_footer = border_footer(&label, &app_narrow, &term_narrow, rect.y);
                if narrow_footer.contains('·') {
                    if wide_footer.contains('·') {
                        assert_eq!(
                            narrow_footer, wide_footer,
                            "{label}: at 40 cols the whole footer differs from the one at 100 cols"
                        );
                    }
                } else {
                    assert_eq!(
                        narrow_footer.trim(),
                        trimmed,
                        "{label}: at 40 cols the collapsed footer drew extra text: {narrow_footer:?}"
                    );
                }
                let cx = rect.x + rect.width / 2;
                assert_eq!(
                    app_narrow.hits.at(cx, rect.y),
                    Some(HitId::PopupEscape),
                    "{label}: click target ({cx}, {}) at 40 cols did not hit PopupEscape",
                    rect.y
                );
                click(&mut app_narrow, cx, rect.y);
                assert_eq!(
                    popup_state(&app_narrow),
                    after_esc,
                    "{label}: 40-col footer Esc tap diverged from Esc"
                );
            }
        }
    }

    let all: BTreeSet<&str> = [
        "Login",
        "Recovery",
        "Emoji",
        "Settings",
        "Verify",
        "Palette",
        "Search",
        "GlobalSearch",
        "New",
        "RoomInfo",
        "UserInfo",
        "OwnProfile",
        "Menu",
        "Keybinds",
        "IgnoredUsers",
        "Report",
        "Pinned",
        "ReasonConfirm",
        "Sessions",
        "Keys",
        "PollForm",
        "PollVote",
        "Stickers",
        "Details",
        "Threads",
        "Keywords",
        "Identities",
        "Doctor",
        "Saved",
        "Collect",
        "Gallery",
        "Toast",
        "CrashNote",
    ]
    .into();
    assert_eq!(seen, all, "every Modal variant must have a fixture");
}

#[test]
fn composer_menu_has_line_break_next_to_clear_draft() {
    let items = menu::composer_items(
        true,
        false,
        false,
        menu::ComposerVoiceNote::None,
        true,
        &Keymap::default(),
    );
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    let lb = labels.iter().position(|&l| l == "Line break").unwrap();
    let cd = labels.iter().position(|&l| l == "Clear draft").unwrap();
    assert_eq!(
        lb + 1,
        cd,
        "Line break should sit next to Clear draft: {labels:?}"
    );
}

/// In Keybinds capture, a modified Esc (Alt-Esc, Shift-Esc) is still captured as a
/// binding (or conflict), while plain Esc steps back to Browse; in Conflict, Esc also
/// steps back to Browse and clears feedback.
#[test]
fn keybinds_capture_takes_modified_esc_and_plain_esc_steps_back() {
    let mut app = App::demo();
    let mut ed = Editor::new_on(&app.keymap, app.platform);
    // Pick the first row in Capture stage and press Alt-Esc.
    let target = ed.current_row().expect("at least one keybind row");
    ed.stage = EditorStage::Capture;
    app.modal = Some(Modal::Keybinds(ed));

    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::ALT,
    )));
    match &app.modal {
        Some(Modal::Keybinds(ed)) => match &ed.stage {
            EditorStage::Browse => {
                assert_eq!(
                    app.keymap.lookup(
                        target.context,
                        KeyEvent::new(KeyCode::Esc, KeyModifiers::ALT)
                    ),
                    Some(target.action),
                    "Alt-Esc in capture should rebind the selected action"
                );
            }
            EditorStage::Conflict { code, mods, .. } => {
                assert_eq!((*code, *mods), (KeyCode::Esc, KeyModifiers::ALT));
            }
            EditorStage::Capture => panic!("Alt-Esc left Keybinds stuck in Capture"),
        },
        other => panic!("Alt-Esc in capture unexpectedly closed Keybinds: {other:?}"),
    }

    // Pressing Shift-Esc in capture is also captured rather than cancelling.
    if let Some(Modal::Keybinds(ed)) = &mut app.modal {
        ed.stage = EditorStage::Capture;
        ed.feedback = None;
    }
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::SHIFT,
    )));
    match &app.modal {
        Some(Modal::Keybinds(ed)) => match &ed.stage {
            EditorStage::Browse => {
                assert_eq!(
                    app.keymap.lookup(
                        target.context,
                        KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT)
                    ),
                    Some(target.action),
                    "Shift-Esc in capture should rebind the selected action"
                );
            }
            EditorStage::Conflict { code, mods, .. } => {
                assert_eq!((*code, *mods), (KeyCode::Esc, KeyModifiers::SHIFT));
            }
            EditorStage::Capture => panic!("Shift-Esc left Keybinds stuck in Capture"),
        },
        other => panic!("Shift-Esc in capture unexpectedly closed Keybinds: {other:?}"),
    }

    // Plain Esc in Capture cancels back to Browse without altering bindings: plain Esc
    // means what it meant before, and nothing else changed either.
    let plain_esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let before_lookup = app.keymap.lookup(target.context, plain_esc);
    let before_bindings = app.keymap.bindings().to_vec();
    if let Some(Modal::Keybinds(ed)) = &mut app.modal {
        ed.stage = EditorStage::Capture;
        ed.feedback = Some(("press a key".into(), false));
    }
    esc(&mut app);
    match &app.modal {
        Some(Modal::Keybinds(ed)) => {
            assert!(matches!(ed.stage, EditorStage::Browse));
            assert!(ed.feedback.is_none());
        }
        other => panic!("plain Esc in capture should step back to Browse, got {other:?}"),
    }
    assert_eq!(app.keymap.lookup(target.context, plain_esc), before_lookup);
    assert_eq!(app.keymap.bindings(), before_bindings.as_slice());

    // Esc in Conflict also steps back to Browse and clears feedback.
    if let Some(Modal::Keybinds(ed)) = &mut app.modal {
        ed.stage = EditorStage::Conflict {
            code: KeyCode::Char('x'),
            mods: KeyModifiers::CONTROL,
            displaced: Action::ToggleSidebar,
        };
        ed.feedback = Some(("conflict".into(), true));
    }
    esc(&mut app);
    match &app.modal {
        Some(Modal::Keybinds(ed)) => {
            assert!(matches!(ed.stage, EditorStage::Browse));
            assert!(ed.feedback.is_none());
        }
        other => panic!("Esc in conflict should step back to Browse, got {other:?}"),
    }
}

#[test]
fn every_modal_chord_is_reported_by_app_binds() {
    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let alt = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    let plain = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);
    let ctrl_del = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
    let alt_bs = KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT);
    let alt_left = KeyEvent::new(KeyCode::Left, KeyModifiers::ALT);
    let alt_right = KeyEvent::new(KeyCode::Right, KeyModifiers::ALT);

    let all = fixtures();
    let open = |name: &str, platform: Platform| -> App {
        let fixture = all
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("missing fixture {name:?}"));
        let mut app = App::demo();
        app.set_platform(platform);
        (fixture.setup)(&mut app);
        app
    };

    // Every modal with Ctrl/Alt/F-key chords of its own (in step with App::binds and
    // each handler's `Keep App::binds in step` note).
    let cases: &[(&str, &[KeyEvent])] = &[
        ("settings browse", &[plain(KeyCode::F(2))]),
        ("keybinds browse", &[plain(KeyCode::F(2))]),
        (
            "room info main",
            &[plain(KeyCode::F(4)), alt('i'), alt('b'), alt('r')],
        ),
        ("find in room", &[ctrl('f')]),
        ("palette", &[ctrl('p'), ctrl('n'), alt('p')]),
        ("global search", &[ctrl('n'), alt('p')]),
        ("threads", &[ctrl('p'), ctrl('n')]),
        ("keywords", &[ctrl('p'), ctrl('n')]),
        ("stickers", &[ctrl('p'), ctrl('n')]),
        ("ignored users", &[alt('p'), ctrl('n')]),
        ("poll form", &[ctrl_del, alt_bs]),
        ("context menu", &[plain(KeyCode::Menu)]),
        ("emoji picker", &[alt_left, alt_right]),
    ];
    for &(name, chords) in cases {
        let app = open(name, Platform::Browser);
        for &chord in chords {
            assert!(
                app.binds(chord),
                "modal {name:?} must report binds=true for {chord:?}"
            );
        }
        for unbound in [ctrl('r'), plain(KeyCode::F(5))] {
            assert!(
                !app.binds(unbound),
                "modal {name:?} should leave {unbound:?} to the browser"
            );
        }
    }

    // GlobalSearch toggle (Ctrl-G) is hidden on Browser and bound on Terminal.
    let web_gs = open("global search", Platform::Browser);
    assert!(!web_gs.binds(ctrl('g')));
    let term_gs = open("global search", Platform::Terminal);
    assert!(term_gs.binds(ctrl('g')));

    // PollForm: Alt-Backspace edits text / removes an empty answer on text slots
    // (covered by line-edit + text focus), and is ignored on non-text slots.
    let mut poll = open("poll form", Platform::Browser);
    assert!(poll.binds(alt_bs));
    if let Some(Modal::PollForm(form)) = &mut poll.modal {
        while form.active_input_mut().is_some() {
            form.focus += 1;
        }
    }
    assert!(!poll.binds(alt_bs));
    assert!(poll.binds(ctrl_del));

    // Emoji picker (`app.rs`, not `emotes.rs::on_stickers_key`) has no Ctrl-P/Ctrl-N
    // handler, while line-edit chords like Ctrl-U edit its search query on Terminal
    // (on Browser, `#emoji-overlay` owns search editing natively and detaches `#field`).
    let emoji = open("emoji picker", Platform::Terminal);
    assert!(!emoji.binds(ctrl('p')));
    assert!(!emoji.binds(ctrl('n')));
    assert!(emoji.binds(ctrl('u')));
    let web_emoji = open("emoji picker", Platform::Browser);
    assert!(web_emoji.text_focus().is_none());
}

/// Every popup kind (all `Modal` variants + sub-states, Help, and the Picture viewer)
/// draws visibly (non-empty) at the smallest phone sizes (`100x8` landscape + Gboard,
/// `41x12` portrait + Gboard with a 6-line draft, and `36x12` narrow portrait).
#[test]
fn every_popup_draws_non_empty_at_smallest_phone_sizes() {
    let buffer_lines = |term: &Terminal<TestBackend>| -> Vec<String> {
        let buf = term.backend().buffer();
        let area = buf.area;
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    };
    let mut seen_variants = BTreeSet::new();
    let multi_line_draft = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6";
    for (w, h) in [(100u16, 8u16), (41, 12), (36, 12)] {
        let mut base_app = App::demo();
        base_app.set_platform(Platform::Browser);
        base_app.set_key_bar(true);
        base_app.composer.insert(multi_line_draft);
        let base_lines = buffer_lines(&render(&mut base_app, w, h));

        for fixture in fixtures() {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(true);
            app.composer.insert(multi_line_draft);
            // Draw once beforehand so popups anchored to composer/message geometry (Menu,
            // Emoji) have valid frame rects.
            let _ = render(&mut app, w, h);

            (fixture.setup)(&mut app);
            if let Some(modal) = &app.modal {
                seen_variants.insert(modal_variant(modal));
            }
            let drawn = buffer_lines(&render(&mut app, w, h));
            if fixture.name == "emoji picker" {
                // On Browser, `#emoji-overlay` renders natively above `#backdrop`, so
                // `#term` only emits the dimmed backdrop rather than an ASCII popup box.
                assert!(app.browser_emoji_open());
                assert!(!app.backdrop_dim().is_empty());
                continue;
            }
            let has_popup_hit = app.hits.rect_of(HitId::PopupEscape).is_some()
                || app.hits.rect_of(HitId::Menu(0)).is_some()
                || app
                    .hits
                    .rect_of(HitId::Input(crate::ui::hit::InputTarget::SearchQuery))
                    .is_some()
                || app
                    .hits
                    .rect_of(HitId::Overlay)
                    .is_some_and(|r| r.height >= 2)
                || app.images.viewer_open();
            assert!(
                drawn != base_lines && has_popup_hit,
                "popup {:?} drew empty at {w}x{h}:\n{}",
                fixture.name,
                drawn.join("\n")
            );
            let top_changed = drawn[..(h as usize - 2)]
                .iter()
                .zip(base_lines[..(h as usize - 2)].iter())
                .any(|(a, b)| a != b);
            assert!(
                top_changed,
                "popup {:?} left rows above key bar unchanged at {w}x{h}:\n{}",
                fixture.name,
                drawn.join("\n")
            );
        }
    }
    // Also verify the emoji picker's TUI touch layout (`coarse_pointer = true`) draws
    // non-empty at the smallest phone sizes (Browser uses the native HTML `#emoji-overlay`).
    let emoji_fixture = fixtures()
        .into_iter()
        .find(|f| f.name == "emoji picker")
        .expect("emoji picker fixture");
    for (w, h) in [(100u16, 8u16), (41, 12), (36, 12)] {
        let mut base = App::demo();
        base.set_platform(Platform::Terminal);
        base.set_key_bar(true);
        base.coarse_pointer = true;
        base.composer.insert(multi_line_draft);
        let base_lines = buffer_lines(&render(&mut base, w, h));

        let mut app = App::demo();
        app.set_platform(Platform::Terminal);
        app.set_key_bar(true);
        app.coarse_pointer = true;
        app.composer.insert(multi_line_draft);
        let _ = render(&mut app, w, h);
        (emoji_fixture.setup)(&mut app);
        let drawn = buffer_lines(&render(&mut app, w, h));
        assert!(
            drawn != base_lines
                && app
                    .hits
                    .rect_of(HitId::Overlay)
                    .is_some_and(|r| r.height >= 2),
            "touch emoji picker drew empty at {w}x{h}:\n{}",
            drawn.join("\n")
        );
    }
    assert_eq!(
        seen_variants.len(),
        33,
        "expected all 33 Modal variants tested, got {}",
        seen_variants.len()
    );
}

const SWEEP_SIZES: [(u16, u16); 6] = [(36, 23), (41, 23), (41, 12), (41, 8), (100, 8), (80, 24)];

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

fn populated_room_info() -> InfoPopup {
    let mut info = room_info_base();
    info.set_details(full_room_details_for_sweep());
    info
}

/// Extra populated / subview fixtures beyond `fixtures()` so narrow-phone and
/// border/overlap checks exercise real member rows, aliases, settings subviews,
/// populated sessions, emoji verification, and login/new sub-stages.
pub(super) fn extra_sweep_fixtures() -> Vec<Fixture> {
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
                info.setting_view = Some(SettingSubview::Permissions {
                    draft: crate::matrix::RoomPermissions::default(),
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
                info.setting_view = Some(SettingSubview::Permissions {
                    draft: crate::matrix::RoomPermissions::default(),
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
                info.setting_view = Some(SettingSubview::UpgradeConfirm {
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
                info.setting_view = Some(SettingSubview::JoinRule { selected: 0 });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info join spaces populated",
            setup: |app| {
                let mut info = populated_room_info();
                info.setting_view = Some(SettingSubview::JoinSpaces {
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
                info.setting_view = Some(SettingSubview::GuestAccess { selected: 0 });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info history",
            setup: |app| {
                let mut info = populated_room_info();
                info.setting_view = Some(SettingSubview::History { selected: 0 });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "extra: room info picture",
            setup: |app| {
                let mut info = populated_room_info();
                info.setting_view = Some(SettingSubview::Picture {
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
                info.setting_view = Some(SettingSubview::Addresses {
                    input: LineEdit::from("#new:example.org"),
                    focus: 0,
                    selected: 0,
                    confirm_delete: None,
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
                info.setting_view = Some(SettingSubview::Addresses {
                    input: LineEdit::new(),
                    focus: 0,
                    selected: 0,
                    confirm_delete: Some("#local:example.org".into()),
                    error: None,
                    notice: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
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
    ]
}

pub(super) fn is_bordered_popup(term: &Terminal<TestBackend>, rect: ratatui::layout::Rect) -> bool {
    if rect.width < 2 || rect.height < 2 {
        return false;
    }
    let buf = term.backend().buffer();
    buf[(rect.x, rect.y)].symbol() == "╭"
        && buf[(rect.right() - 1, rect.y)].symbol() == "╮"
        && buf[(rect.x, rect.bottom() - 1)].symbol() == "╰"
        && buf[(rect.right() - 1, rect.bottom() - 1)].symbol() == "╯"
}

fn is_allowed_parent_child_hit(
    parent_rect: ratatui::layout::Rect,
    parent: HitId,
    child_rect: ratatui::layout::Rect,
    child: HitId,
) -> bool {
    use crate::manage::Click;
    use crate::ui::hit::InputTarget;
    let contains = parent_rect.x <= child_rect.x
        && parent_rect.right() >= child_rect.right()
        && parent_rect.y <= child_rect.y
        && parent_rect.bottom() >= child_rect.bottom();
    if !contains {
        return false;
    }
    match (parent, child) {
        (HitId::InputLabel(t1), HitId::Input(t2)) => t1 == t2,
        (HitId::Field(n), HitId::Input(InputTarget::Login(m))) => n == m && n <= 2,
        (
            HitId::Field(0),
            HitId::Input(
                InputTarget::ReasonConfirm
                | InputTarget::ReportReason
                | InputTarget::VerifyPassword,
            ),
        ) => true,
        (
            HitId::Do(Action::Manage(Click::Slot(n))),
            HitId::InputLabel(InputTarget::NewField(m)),
        )
        | (HitId::Do(Action::Manage(Click::Slot(n))), HitId::Input(InputTarget::NewField(m))) => {
            n == m
        }
        (
            HitId::PollFormSlot(0),
            HitId::InputLabel(InputTarget::PollQuestion) | HitId::Input(InputTarget::PollQuestion),
        ) => true,
        (HitId::PollFormSlot(s), HitId::InputLabel(InputTarget::PollAnswer(a)))
        | (HitId::PollFormSlot(s), HitId::Input(InputTarget::PollAnswer(a))) => s == a + 1,
        (HitId::PollFormSlot(_), HitId::PollFormMaxStep(-1 | 1)) => true,
        (
            HitId::ReminderChoice(5),
            HitId::InputLabel(InputTarget::Reminder) | HitId::Input(InputTarget::Reminder),
        ) => true,
        (HitId::Setting(i, 0), HitId::Setting(j, -1 | 1)) => i == j,
        (HitId::IgnoredRow(i), HitId::IgnoredUnignore(j)) => i == j,
        (HitId::KeywordRow(i), HitId::KeywordRemove(j)) => i == j,
        (HitId::PinnedRow(i), HitId::PinnedUnpin(j)) => i == j,
        (HitId::SavedRow(i), HitId::SavedRemind(j) | HitId::SavedRemove(j)) => i == j,
        (HitId::SavedRow(_), HitId::SavedGap) => true,
        (HitId::UserSearchRow(i), HitId::UserSearchInfo(j)) => i == j,
        (
            HitId::Do(Action::Manage(Click::AddressRow(i))),
            HitId::Do(Action::Manage(
                Click::AddressMakeMain(j)
                | Click::AddressPublishAlt(j)
                | Click::AddressUnpublish(j)
                | Click::AddressDeleteLocal(j),
            )),
        ) => i == j,
        (
            HitId::Do(Action::Manage(Click::Row(_) | Click::Select(_))),
            HitId::Do(Action::Manage(
                Click::MemberChat
                | Click::MemberRemove
                | Click::MemberBan
                | Click::MemberUnban
                | Click::MemberRole
                | Click::MemberIgnore
                | Click::KnockAccept
                | Click::KnockDecline
                | Click::KnockBan,
            )),
        ) => true,
        _ => false,
    }
}

pub(super) fn popup_hits_slice(
    entries: &[(ratatui::layout::Rect, HitId)],
    w: u16,
    h: u16,
) -> &[(ratatui::layout::Rect, HitId)] {
    let mut end = entries
        .iter()
        .position(|(_, id)| matches!(id, HitId::KeyBar(_)))
        .unwrap_or(entries.len());
    if end < entries.len() && end > 0 && entries[end - 1].1 == HitId::Overlay {
        end -= 1;
    }
    if end < entries.len()
        && end > 0
        && entries[end - 1].1 == HitId::Backdrop
        && entries[end - 1].0.x == 0
        && entries[end - 1].0.width == w
        && entries[end - 1].0.y > 0
        && entries[end - 1].0.bottom() == h
    {
        end -= 1;
    }
    &entries[..end]
}

#[cfg(test)]
fn sweep_popup_geometry_issues(
    fixture: &Fixture,
    platform: Platform,
    w: u16,
    h: u16,
) -> Vec<String> {
    let mut app = App::demo();
    app.set_platform(platform);
    if platform.is_browser() {
        app.set_key_bar(w < 60 || h <= 12);
    } else {
        app.set_key_bar(false);
    }
    // Pre-draw once so popups anchored to composer/message geometry have valid rects.
    let _ = render(&mut app, w, h);
    (fixture.setup)(&mut app);
    let term = render(&mut app, w, h);
    let label = format!("{} ({platform:?} {w}x{h})", fixture.name);
    let mut issues = Vec::new();
    let entries = app.hits.entries();

    // 1. Screen bounds on every registered hit.
    for &(r, id) in entries {
        if r.width == 0 || r.height == 0 || r.right() > w || r.bottom() > h {
            issues.push(format!("{label}: out-of-bounds hit {id:?} {r:?}"));
        }
    }

    let before_kb = popup_hits_slice(entries, w, h);
    let no_popup_box = fixture.name == "picture viewer"
        || (fixture.name == "emoji picker" && platform.is_browser());
    if no_popup_box {
        return issues;
    }

    let Some(pop_idx) = before_kb.iter().rposition(|(_, id)| *id == HitId::Overlay) else {
        issues.push(format!("{label}: no popup HitId::Overlay found"));
        return issues;
    };
    let pop = before_kb[pop_idx].0;
    let bordered = is_bordered_popup(&term, pop);
    let is_grant_fullscreen =
        !bordered && matches!(fixture.name, "login code" | "sessions grant code");
    if !bordered && !is_grant_fullscreen {
        issues.push(format!(
            "{label}: expected bordered popup, got unbordered overlay {pop:?}"
        ));
    }

    let inside = &before_kb[pop_idx + 1..];

    // 2. Popup frame & interior bounds.
    for &(r, id) in inside {
        if matches!(id, HitId::Overlay | HitId::Backdrop) {
            issues.push(format!(
                "{label}: unexpected {id:?} {r:?} after popup Overlay {pop:?}"
            ));
            continue;
        }
        if id == HitId::PopupEscape {
            if bordered {
                if r.height != 1
                    || r.y != pop.bottom() - 1
                    || r.x < pop.x
                    || r.right() > pop.right()
                {
                    issues.push(format!(
                        "{label}: PopupEscape {r:?} off bottom border of {pop:?}"
                    ));
                }
            } else if r.x < pop.x
                || r.right() > pop.right()
                || r.y < pop.y
                || r.bottom() > pop.bottom()
            {
                issues.push(format!(
                    "{label}: unbordered PopupEscape {r:?} outside {pop:?}"
                ));
            }
            continue;
        }
        if bordered {
            if r.x <= pop.x
                || r.right() >= pop.right()
                || r.y <= pop.y
                || r.bottom() >= pop.bottom()
            {
                issues.push(format!(
                    "{label}: hit {id:?} {r:?} escapes interior of bordered popup {pop:?}"
                ));
            }
        } else if r.x < pop.x || r.right() > pop.right() || r.y < pop.y || r.bottom() > pop.bottom()
        {
            issues.push(format!(
                "{label}: hit {id:?} {r:?} outside unbordered popup {pop:?}"
            ));
        }
    }

    // 3. Non-overlapping distinct interactive hits inside the popup.
    let interactive: Vec<(ratatui::layout::Rect, HitId)> = inside
        .iter()
        .copied()
        .filter(|(_, id)| !matches!(id, HitId::Overlay | HitId::Backdrop))
        .collect();
    for i in 0..interactive.len() {
        let (ra, ida) = interactive[i];
        for &(rb, idb) in &interactive[i + 1..] {
            if ida != idb && ra.intersects(rb) && !is_allowed_parent_child_hit(ra, ida, rb, idb) {
                issues.push(format!(
                    "{label}: overlapping hits {ida:?} {ra:?} vs {idb:?} {rb:?} (pop {pop:?})"
                ));
            }
        }
    }

    // 4. Non-blank interior when inner.height >= 3.
    if bordered && pop.width >= 3 && pop.height >= 5 {
        let inner = ratatui::layout::Rect::new(pop.x + 1, pop.y + 1, pop.width - 2, pop.height - 2);
        let buf = term.backend().buffer();
        let has_ink = (inner.y..inner.bottom())
            .any(|y| (inner.x..inner.right()).any(|x| !buf[(x, y)].symbol().trim().is_empty()));
        if !has_ink {
            issues.push(format!(
                "{label}: bordered popup {pop:?} has blank interior {inner:?}"
            ));
        }
    }

    issues
}

/// Pre-existing 1.9.0 blank-interior findings: `draw_addresses_subview` and
/// `draw_permissions_subview` return an empty popup frame when `info.details` is `None`.
/// Remove entries here once 1.9.1 renders `"Loading…"`.
const KNOWN_1_9_1_BLANK_INTERIOR_FIXTURES: &[&str] = &[
    "room info addresses confirm delete",
    "extra: room info permissions no details",
];

#[test]
fn popup_geometry_hitmap_and_overlap_sweep() {
    let mut all_fixtures = fixtures();
    all_fixtures.extend(extra_sweep_fixtures());
    let mut unexpected = Vec::new();
    let mut seen_known = BTreeSet::new();
    let mut checked = 0usize;
    for platform in [Platform::Browser, Platform::Terminal] {
        for (w, h) in SWEEP_SIZES {
            for fixture in &all_fixtures {
                checked += 1;
                for issue in sweep_popup_geometry_issues(fixture, platform, w, h) {
                    if issue.contains("has blank interior")
                        && KNOWN_1_9_1_BLANK_INTERIOR_FIXTURES.contains(&fixture.name)
                    {
                        seen_known.insert((fixture.name, platform.is_browser(), w, h));
                    } else {
                        unexpected.push(issue);
                    }
                }
            }
        }
    }
    let mut missing_known = Vec::new();
    for &name in KNOWN_1_9_1_BLANK_INTERIOR_FIXTURES {
        for platform in [Platform::Browser, Platform::Terminal] {
            for (w, h) in SWEEP_SIZES {
                if !seen_known.contains(&(name, platform.is_browser(), w, h)) {
                    missing_known.push(format!("{name} ({platform:?} {w}x{h})"));
                }
            }
        }
    }
    assert!(
        unexpected.is_empty() && missing_known.is_empty(),
        "popup geometry sweep checked {checked} combinations:\nunexpected ({}):\n{}\nfixed known (remove from KNOWN_1_9_1_BLANK_INTERIOR_FIXTURES) ({}):\n{}",
        unexpected.len(),
        unexpected.join("\n"),
        missing_known.len(),
        missing_known.join("\n")
    );
}

/// Pre-existing 1.9.0 finding: `RoomInfo` main view reports `text_focus = Some("Filter")`
/// while `Members filter` is absent (`details == None`) or scrolled below the 12-row phone
/// popup.
const KNOWN_1_9_1_OFFSCREEN_INFO_FILTER: &[(&str, u16, u16, usize)] = &[
    ("room info main", 36, 23, 13),
    ("room info main", 41, 23, 13),
    ("extra: room info populated", 36, 23, 10),
    ("extra: room info populated", 41, 23, 10),
];

#[test]
fn key_interactive_popups_keep_controls_visible_on_narrow_phones() {
    let target_names = [
        "login idle",
        "extra: login error",
        "extra: login reauth password",
        "extra: login reauth browser",
        "verify status",
        "extra: verify setup password",
        "extra: verify keys missing",
        "verify compare flow",
        "extra: verify compare flow emoji",
        "new choose",
        "extra: new create",
        "extra: new browse",
        "new sub-stage back to choose",
        "poll form",
        "extra: poll form many answers",
        "sessions list",
        "extra: sessions list populated",
        "sessions rename",
        "sessions sign out",
        "extra: sessions sign out password",
        "keys status",
        "keys export",
        "keys import",
        "keys set up recovery",
        "keys set up recovery password",
        "keys catch messages",
        "room info main",
        "extra: room info populated",
        "extra: room info member selected",
        "extra: room info join rule",
        "extra: room info join spaces populated",
        "extra: room info guest access",
        "extra: room info history",
        "room info listing question",
        "room info setting view",
        "extra: room info picture",
        "extra: room info addresses populated",
        "extra: room info addresses confirm populated",
        "extra: room info permissions",
        "extra: room info upgrade confirm",
    ];
    let mut all_fixtures = fixtures();
    all_fixtures.extend(extra_sweep_fixtures());
    let mut unexpected = Vec::new();
    let mut offscreen_counts: std::collections::BTreeMap<(&str, u16, u16), usize> =
        std::collections::BTreeMap::new();

    for (w, h) in [(36u16, 23u16), (41, 23)] {
        for name in target_names {
            let fixture = all_fixtures
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing fixture {name}"));
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(true);
            let _ = render(&mut app, w, h);
            (fixture.setup)(&mut app);
            let term = render(&mut app, w, h);
            let entries = app.hits.entries();
            let before_kb = popup_hits_slice(entries, w, h);
            let Some(pop_idx) = before_kb.iter().rposition(|(_, id)| *id == HitId::Overlay) else {
                unexpected.push(format!("{name} ({w}x{h}): no popup Overlay"));
                continue;
            };
            let pop = before_kb[pop_idx].0;
            let bordered = is_bordered_popup(&term, pop);
            let inside = &before_kb[pop_idx + 1..];
            let controls: Vec<(ratatui::layout::Rect, HitId)> = inside
                .iter()
                .copied()
                .filter(|(_, id)| {
                    !matches!(id, HitId::Overlay | HitId::Backdrop | HitId::PopupEscape)
                })
                .collect();
            if controls.is_empty() {
                unexpected.push(format!(
                    "{name} ({w}x{h}): no interactive controls registered"
                ));
                continue;
            }
            if let Some(focus) = app.text_focus()
                && !controls.iter().any(|(_, id)| matches!(id, HitId::Input(_)))
            {
                if focus.label() == "Filter"
                    && KNOWN_1_9_1_OFFSCREEN_INFO_FILTER
                        .iter()
                        .any(|&(n, kw, kh, _)| n == name && kw == w && kh == h)
                {
                    *offscreen_counts.entry((name, w, h)).or_default() += 1;
                } else {
                    unexpected.push(format!(
                        "{name} ({w}x{h}): text_focus {:?} is Some but no HitId::Input rendered in popup",
                        focus.label()
                    ));
                }
            }
            // Step Tab up to 12 times and ensure any focused text input stays visible inside pop.
            for step in 0..12 {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Tab,
                    KeyModifiers::NONE,
                )));
                let _ = render(&mut app, w, h);
                if let Some(focus) = app.text_focus() {
                    let entries = app.hits.entries();
                    let before_kb = popup_hits_slice(entries, w, h);
                    let Some(pop_idx) = before_kb.iter().rposition(|(_, id)| *id == HitId::Overlay)
                    else {
                        unexpected.push(format!("{name} ({w}x{h}) tab {step}: lost popup Overlay"));
                        break;
                    };
                    let pop = before_kb[pop_idx].0;
                    let inside = &before_kb[pop_idx + 1..];
                    let has_input = inside.iter().any(|&(r, id)| {
                        matches!(id, HitId::Input(_))
                            && if bordered {
                                r.x > pop.x
                                    && r.right() < pop.right()
                                    && r.y > pop.y
                                    && r.bottom() < pop.bottom()
                            } else {
                                r.x >= pop.x
                                    && r.right() <= pop.right()
                                    && r.y >= pop.y
                                    && r.bottom() <= pop.bottom()
                            }
                    });
                    if !has_input {
                        if focus.label() == "Filter"
                            && KNOWN_1_9_1_OFFSCREEN_INFO_FILTER
                                .iter()
                                .any(|&(n, kw, kh, _)| n == name && kw == w && kh == h)
                        {
                            *offscreen_counts.entry((name, w, h)).or_default() += 1;
                        } else {
                            unexpected.push(format!(
                                "{name} ({w}x{h}) tab {step}: text_focus {:?} is Some but no Input inside {pop:?}",
                                focus.label()
                            ));
                        }
                    }
                }
            }
        }
    }
    let mut known_mismatch = Vec::new();
    for &(name, w, h, want) in KNOWN_1_9_1_OFFSCREEN_INFO_FILTER {
        let got = offscreen_counts.get(&(name, w, h)).copied().unwrap_or(0);
        if got != want {
            known_mismatch.push(format!(
                "{name} ({w}x{h}): expected {want} off-screen Filter reports, got {got}"
            ));
        }
    }
    assert!(
        unexpected.is_empty() && known_mismatch.is_empty(),
        "narrow-phone interactive popup check:\nunexpected ({}):\n{}\nknown count mismatch (update KNOWN_1_9_1_OFFSCREEN_INFO_FILTER) ({}):\n{}",
        unexpected.len(),
        unexpected.join("\n"),
        known_mismatch.len(),
        known_mismatch.join("\n")
    );
}

/// Pre-existing 1.9.0 button clipping/drop/overwrite findings (`PollVote` compact status
/// row overwrite, `Verify` non-wrapping buttons, `Login` browser reauth non-wrapping
/// buttons). Each entry must still reproduce; remove entries here as 1.9.1 fixes them.
const KNOWN_1_9_1_BUTTON_ISSUES: &[&str] = &[
    // F1: PollVote compact status row overwrites Vote and Cancel buttons.
    "poll vote (Browser 41x12): PollVote button \"Vote\" overwritten/clipped",
    "poll vote (Browser 41x12): PollVote button \"Cancel\" overwritten/clipped",
    "poll vote (Browser 41x8): PollVote button \"Vote\" overwritten/clipped",
    "poll vote (Browser 41x8): PollVote button \"Cancel\" overwritten/clipped",
    "poll vote (Browser 100x8): PollVote button \"Vote\" overwritten/clipped",
    "poll vote (Browser 100x8): PollVote button \"Cancel\" overwritten/clipped",
    "poll vote (Terminal 41x8): PollVote button \"Vote\" overwritten/clipped",
    "poll vote (Terminal 41x8): PollVote button \"Cancel\" overwritten/clipped",
    "poll vote (Terminal 100x8): PollVote button \"Vote\" overwritten/clipped",
    "poll vote (Terminal 100x8): PollVote button \"Cancel\" overwritten/clipped",
    // F2: Verify fix_buttons do not wrap (RecoveryKey truncated, Close dropped).
    "extra: verify keys missing (Browser 36x23): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Browser 36x23): missing Verify button Close",
    "extra: verify keys missing (Browser 41x23): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Browser 41x23): missing Verify button Close",
    "extra: verify keys missing (Browser 41x12): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Browser 41x12): missing Verify button Close",
    "extra: verify keys missing (Browser 41x8): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Browser 41x8): missing Verify button Close",
    "extra: verify keys missing (Terminal 36x23): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Terminal 36x23): missing Verify button Close",
    "extra: verify keys missing (Terminal 41x23): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Terminal 41x23): missing Verify button Close",
    "extra: verify keys missing (Terminal 41x12): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Terminal 41x12): missing Verify button Close",
    "extra: verify keys missing (Terminal 41x8): truncated Verify button RecoveryKey",
    "extra: verify keys missing (Terminal 41x8): missing Verify button Close",
    // F3: Verify compare flow does not wrap ("They don't match" truncated at 36 cols).
    "verify compare flow (Terminal 36x23): truncated Verify button Mismatch",
    // F4: Login browser reauth does not wrap ("Log out" truncated at 36 cols).
    "extra: login reauth browser (Browser 36x23): truncated Login button",
    "extra: login reauth browser (Terminal 36x23): truncated Login button",
];

#[test]
fn popup_buttons_fit_without_truncation_or_drop_at_phone_sizes() {
    let mut all_fixtures = fixtures();
    all_fixtures.extend(extra_sweep_fixtures());
    let mut issues = Vec::new();
    for platform in [Platform::Browser, Platform::Terminal] {
        for (w, h) in SWEEP_SIZES {
            for name in [
                "login idle",
                "extra: login reauth password",
                "extra: login reauth browser",
                "verify status",
                "extra: verify setup password",
                "extra: verify keys missing",
                "verify compare flow",
                "extra: verify compare flow emoji",
                "crash note",
                "details facts",
                "poll form",
                "poll vote",
                "reason confirm",
                "report form",
            ] {
                let fixture = all_fixtures
                    .iter()
                    .find(|f| f.name == name)
                    .unwrap_or_else(|| panic!("missing fixture {name}"));
                let mut app = App::demo();
                app.set_platform(platform);
                app.set_key_bar(platform.is_browser() && (w < 60 || h <= 12));
                let _ = render(&mut app, w, h);
                (fixture.setup)(&mut app);
                let term = render(&mut app, w, h);
                let label = format!("{name} ({platform:?} {w}x{h})");

                // Check Verify buttons: every button in popup.buttons() must appear with full label width.
                if let Some(Modal::Verify(popup)) = &app.modal {
                    let expected = popup.buttons(&app.verify);
                    for &btn in expected {
                        let want = crate::text::width(btn.label()) as u16;
                        match app.hits.last_rect_of(HitId::Do(Action::Verify(btn))) {
                            None => issues.push(format!(
                                "{label}: missing Verify button {btn:?} ({:?})",
                                btn.label()
                            )),
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if r.width < want || drawn != btn.label() {
                                    issues.push(format!(
                                        "{label}: truncated Verify button {btn:?}: expected {:?} ({want} cols), got {:?} ({} cols) at {r:?}",
                                        btn.label(),
                                        drawn,
                                        r.width
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check Login reauth buttons: login + logout must both appear untruncated.
                if let Some(Modal::Login(form)) = &app.modal
                    && let Some(reauth) = &form.reauth
                {
                    let expected: &[(&str, Action)] = match reauth.kind {
                        crate::matrix::ReauthKind::Password => &[
                            (" Log in ", Action::LoginSubmit),
                            (" Log out ", Action::LoginLogout),
                        ],
                        crate::matrix::ReauthKind::Browser => &[
                            (" Log in with browser ", Action::LoginBrowser),
                            (" Log out ", Action::LoginLogout),
                        ],
                    };
                    for &(text, action) in expected {
                        let want = crate::text::width(text) as u16;
                        match app.hits.last_rect_of(HitId::Do(action)) {
                            None => issues.push(format!("{label}: missing Login button {text:?}")),
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if r.width < want || drawn != text {
                                    issues.push(format!(
                                        "{label}: truncated Login button: expected {text:?} ({want} cols), got {drawn:?} ({} cols) at {r:?}",
                                        r.width
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check PollVote buttons draw their actual labels (catches compact status overwrite).
                if matches!(&app.modal, Some(Modal::PollVote(_))) {
                    for (confirm, expect) in [(true, "Vote"), (false, "Cancel")] {
                        match app.hits.last_rect_of(HitId::PollVoteBtn(confirm)) {
                            None => {
                                issues.push(format!("{label}: missing PollVote button {expect:?}"))
                            }
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if drawn.trim() != expect {
                                    issues.push(format!(
                                        "{label}: PollVote button {expect:?} overwritten/clipped: got {drawn:?} at {r:?}"
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check PollForm Submit/Cancel buttons draw their actual labels.
                if let Some(Modal::PollForm(form)) = &app.modal {
                    let submit_slot = form.slots().len().saturating_sub(2);
                    let cancel_slot = form.slots().len().saturating_sub(1);
                    for (slot, expect) in [(submit_slot, "Create poll"), (cancel_slot, "Cancel")] {
                        match app.hits.last_rect_of(HitId::PollFormSlot(slot)) {
                            None => {
                                issues.push(format!("{label}: missing PollForm button {expect:?}"))
                            }
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if drawn.trim() != expect {
                                    issues.push(format!(
                                        "{label}: PollForm button {expect:?} overwritten/clipped: got {drawn:?} at {r:?}"
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check CrashNote / Details / ReasonConfirm / Report / PasteText buttons start & end with space.
                for &id in &[
                    HitId::CrashNoteCopy,
                    HitId::CrashNoteHide,
                    HitId::CrashNoteClear,
                    HitId::DetailsFlip,
                    HitId::DetailsCopy,
                    HitId::ReasonConfirmBtn(true),
                    HitId::ReasonConfirmBtn(false),
                    HitId::ReportSubmit,
                    HitId::PasteText,
                ] {
                    if let Some(r) = app.hits.last_rect_of(id) {
                        let drawn = cells_text(&term, r);
                        if !drawn.starts_with(' ') || !drawn.ends_with(' ') {
                            issues.push(format!(
                                "{label}: button {id:?} truncated or clipped: {drawn:?} at {r:?}"
                            ));
                        }
                    }
                }
            }
        }
    }
    let mut unexpected = Vec::new();
    let mut seen_known: BTreeSet<&str> = BTreeSet::new();
    for issue in issues {
        if let Some(&key) = KNOWN_1_9_1_BUTTON_ISSUES
            .iter()
            .find(|&&k| issue.starts_with(k))
        {
            seen_known.insert(key);
        } else {
            unexpected.push(issue);
        }
    }
    let missing_known: Vec<&str> = KNOWN_1_9_1_BUTTON_ISSUES
        .iter()
        .copied()
        .filter(|k| !seen_known.contains(k))
        .collect();
    assert!(
        unexpected.is_empty() && missing_known.is_empty(),
        "button truncation/drop check:\nunexpected ({}):\n{}\nfixed known (remove from KNOWN_1_9_1_BUTTON_ISSUES) ({}):\n{}",
        unexpected.len(),
        unexpected.join("\n"),
        missing_known.len(),
        missing_known.join("\n")
    );
}
