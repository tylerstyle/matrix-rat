//! What the tests of the pages and of the rows share: a page of the settings on a screen
//! ([`setting_page`], [`shown`]) and a room with all its settings ([`full_settings_details`]). The
//! test here is about the place of the window: it covers no row of a message at the bottom of the
//! screen that takes two.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use super::*;
use crate::manage::{InfoPopup, OnTop, SettingSubview};
use crate::matrix::{RoomDetails, RoomHistory, RoomJoinRule};
use crate::modal::Modal;

/// The app with a page of the room's settings, on a phone with its key bar or in a terminal.
/// `busy` is what is being done.
pub(super) fn setting_page(page: SettingSubview, phone: bool, busy: Option<&'static str>) -> App {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(full_settings_details());
    info.busy = busy;
    info.on_top = OnTop::Page(page);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    app
}

pub(super) fn info_of(app: &mut App) -> &mut InfoPopup {
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info,
        other => panic!("room info is not open: {other:?}"),
    }
}

/// A page of the room's settings on a screen.
pub(super) struct Shown {
    /// What it says, as one line.
    pub(super) words: String,
    /// The place inside its frame.
    pub(super) inside: Rect,
    pub(super) screen: Buffer,
}

/// The page on a screen of this size. `None` where the screen has no room for a window.
pub(super) fn shown(app: &mut App, (width, height): (u16, u16)) -> Option<Shown> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    // The page lies on the window of the room's info. (The key bar of a phone has ground of its
    // own, but never the five rows of the lowest window.)
    let window = |pair: &[(Rect, HitId)]| match pair {
        [(_, HitId::Backdrop), (window, HitId::Overlay)] => (window.height >= 5).then_some(*window),
        _ => None,
    };
    let window = app.hits.entries().windows(2).rev().find_map(window)?;
    let inside = Rect::new(
        window.x + 2,
        window.y + 1,
        window.width - 4,
        window.height - 2,
    );
    let screen = terminal.backend().buffer().clone();
    let text: String = inside
        .rows()
        .map(|row| {
            let row: String = row.positions().map(|at| screen[at].symbol()).collect();
            row + " "
        })
        .collect();
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(Shown {
        words,
        inside,
        screen,
    })
}

pub(super) fn full_settings_details() -> RoomDetails {
    use crate::matrix::{KnownRules, RoomPermissions, RoomSettingsPower};
    RoomDetails {
        name: "rust".into(),
        joined: 3,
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
        own_power_level: 100,
        ..RoomDetails::default()
    }
}

#[test]
fn room_info_at_80x24_leaves_two_row_toast_uncovered() {
    let mut app = App::demo();
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(full_settings_details());
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let row0_before = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 before");
    let overlay_before = app.hits.rect_of(HitId::Overlay).expect("overlay before");

    app.show_toast(
        "Warning: a long waiting notice that wraps onto two lines at eighty columns so both \
         rows must stay visible beneath room info.",
    );
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
    let row0_during = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 during");
    assert_eq!(
        overlay.y, overlay_before.y,
        "room info top moved with 2-row toast"
    );
    assert_eq!(
        (row0_during.x, row0_during.y),
        (row0_before.x, row0_before.y),
        "row 0 shifted with 2-row toast"
    );
    assert!(
        overlay.bottom() <= 22,
        "room info covered row 22: {overlay:?}"
    );
    let buf = terminal.backend().buffer();
    let row_text = |y: u16| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let row22 = row_text(22);
    let row23 = row_text(23);
    assert!(
        row22.contains("Warning: a long waiting notice"),
        "row 22: {row22:?}"
    );
    assert!(row23.contains("beneath room info."), "row 23: {row23:?}");

    app.toast = None;
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let overlay_after = app.hits.rect_of(HitId::Overlay).expect("overlay after");
    let row0_after = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 after");
    assert_eq!(
        overlay_after.y, overlay_before.y,
        "room info top moved after toast cleared"
    );
    assert_eq!(
        (row0_after.x, row0_after.y),
        (row0_before.x, row0_before.y),
        "row 0 shifted after toast cleared"
    );
}
