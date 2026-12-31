//! Every action of the app has a way on a phone: a key that a phone's keyboard or the key bar has,
//! the command palette, or something to tap ([`TOUCH_WAYS`]). Those that the browser does not offer
//! ([`BROWSER_HIDDEN_ACTIONS`]) need none.
//!
//! A new action that is not in the palette and has only keys that phones lack (with `Esc`, `Ctrl`
//! or `Alt`, an F key and the like) fails here until its tap target is named.

use super::{changed_people, render};
use crate::action::{Action, Dir, Pane};
use crate::app::App;
use crate::input::KeyCode;
use crate::keymap::{ACTIONS, DEFAULT, Keymap};
use crate::matrix::{MatrixHandle, SpaceSummary, SyncStatus};
use crate::menu::{self, Run};
use crate::modal::Modal;
use crate::model::{Room, RoomKind};
use crate::palette::{Palette, Target};
use crate::platform::{BROWSER_HIDDEN_ACTIONS, Platform};
use crate::ui::hit::{Button, HitId};

/// Actions whose default keys all require Esc, Ctrl, Alt, or a non-phone key (F-keys,
/// PgUp/PgDn, Del, Home/End, Shift-Tab, Shift-Enter) and that the command palette leaves
/// out, with the tap/gesture way that reaches each (`docs/developers/WEB-PHASE-2.md` §3). Where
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
