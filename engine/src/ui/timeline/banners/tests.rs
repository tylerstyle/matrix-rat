use ratatui::layout::Rect;

use super::{draw_banners, format_call_banner, replaced};
use crate::action::Action;
use crate::matrix::RingingCall;
use crate::model::RoomKind;
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::hit::{Button, HitId};
use crate::ui::timeline::draw;
use crate::ui::timeline::tests::row_text;

/// The banner of a replaced room keeps its button at any width, the text where
/// there is room for it; with no room named, the text alone and nothing to click.
#[test]
fn the_banner_of_a_replaced_room_keeps_its_button_at_any_width() {
    use crate::ui::hit::HitMap;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let text = " This room continues in a new room";
    for (cols, text_shown) in [(80, true), (30, true), (20, false), (10, false)] {
        let mut terminal = Terminal::new(TestBackend::new(cols, 1)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| {
                let rect = Rect::new(0, 0, cols, 1);
                replaced((text.to_owned(), true)).draw(frame, &mut hits, &theme, rect);
            })
            .unwrap();
        let shown = format!("{}", terminal.backend());
        let button = hits
            .rect_of(HitId::Do(Action::GoToNewRoom))
            .unwrap_or_else(|| panic!("width {cols}: {shown}"));
        assert!(button.right() <= cols, "width {cols}");
        assert!(shown.contains(" Go to"), "width {cols}: {shown}");
        assert_eq!(
            shown.contains("This room"),
            text_shown,
            "width {cols}: {shown}"
        );
    }
    let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
    let mut hits = HitMap::default();
    terminal
        .draw(|frame| {
            let rect = Rect::new(0, 0, 40, 1);
            let closed = " This room was closed".to_owned();
            replaced((closed, false)).draw(frame, &mut hits, &theme, rect);
        })
        .unwrap();
    assert!(format!("{}", terminal.backend()).contains("This room was closed"));
    assert!(hits.rect_of(HitId::Do(Action::GoToNewRoom)).is_none());
}

#[test]
fn format_call_banner_uses_singular_and_plural() {
    assert_eq!(format_call_banner(1), "call in progress · 1 person");
    assert_eq!(format_call_banner(2), "call in progress · 2 people");
    assert_eq!(format_call_banner(5), "call in progress · 5 people");
}

/// The demo's open room, replaced by its "design" room (which it is in), where
/// Bob's identity changed too: a banner about the room and one about him.
fn replaced_and_warned() -> crate::app::App {
    let mut app = crate::app::App::demo();
    let open = app.open_index().expect("a room is open");
    assert_ne!(app.rooms[open].id, "design");
    app.rooms[open].lineage = crate::replaced::Lineage {
        tombstoned: true,
        successor: Some("design".into()),
        reason: Some("This room has been replaced".into()),
        ..crate::replaced::Lineage::default()
    };
    let watch = app.identities.watch(app.rooms[open].id.clone());
    app.identities.listed(
        watch,
        vec![crate::identity::ChangedPerson::new(
            "@bob:example.org".into(),
            Some("Bob"),
            false,
            crate::identity::Warning::Changed,
        )],
        1,
    );
    app
}

/// The button of the banner about them.
fn accepts(app: &crate::app::App) -> HitId {
    let number = app.identities.people[0].number;
    HitId::Do(Action::Identity(crate::identity::Click::Resolve(number)))
}

/// Both banners at the top of the chat, the room's first, each on its own row and
/// each with its own button; the messages go on below them.
#[test]
fn an_old_room_where_an_identity_changed_shows_both_banners_80x24() {
    let mut app = replaced_and_warned();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let go = app
        .hits
        .rect_of(HitId::Do(Action::GoToNewRoom))
        .expect("the replaced room's button");
    let accept = app
        .hits
        .rect_of(accepts(&app))
        .expect("the identity banner's button");
    assert_eq!(accept.y, go.y + 1, "{go:?} {accept:?}");
    // Each button is on top where it is drawn: a click there is its own.
    assert_eq!(
        app.hits.at(go.x, go.y),
        Some(HitId::Do(Action::GoToNewRoom))
    );
    assert_eq!(app.hits.at(accept.x, accept.y), Some(accepts(&app)));
    let buffer = terminal.backend().buffer().clone();
    let room_row = row_text(&buffer, go.y, 0, 80);
    let person_row = row_text(&buffer, accept.y, 0, 80);
    assert!(
        room_row.contains("This room continues in design"),
        "{room_row}"
    );
    assert!(
        person_row.contains("⚠ Bob's identity changed"),
        "{person_row}"
    );
    // The identity banner's words list the people, below the room's banner.
    let words = app
        .hits
        .rect_of(HitId::Do(Action::IdentityChanges))
        .expect("the identity banner's words");
    assert_eq!(words.y, accept.y);
    // The newest message is still there, below both.
    let newest = (accept.y + 1..24)
        .find(|&y| row_text(&buffer, y, 0, 80).contains("Shipping a TUI client"))
        .expect("the messages are drawn below the banners");
    assert!(newest > accept.y);
    insta::assert_snapshot!(format!("{}", terminal.backend()));
}

/// A chat too low for everything: what fits is drawn, the room's banner first, the
/// identity banner on the next row (the last, where there is no more), a message
/// row after them where there is one; nothing panics.
#[test]
fn a_low_chat_with_both_banners_draws_what_fits() {
    // Chats of no rows up to five: one, two and three rows among them.
    for height in 1..=7u16 {
        let mut app = replaced_and_warned();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, height)).unwrap();
        terminal
            .draw(|f| draw(f, &mut app, f.area(), None))
            .unwrap();
        // The pane's border takes a row above and one below.
        let inner = height.saturating_sub(2);
        let go = app.hits.rect_of(HitId::Do(Action::GoToNewRoom));
        let accept = app.hits.rect_of(accepts(&app));
        assert_eq!(go.map(|rect| rect.y), (inner >= 1).then_some(1), "{height}");
        assert_eq!(
            accept.map(|rect| rect.y),
            (inner >= 2).then_some(2),
            "{height}"
        );
        if inner >= 3 {
            // The newest message's last line, on the last row (the scrollbar's
            // column aside).
            let buffer = terminal.backend().buffer();
            let below = row_text(buffer, height - 2, 1, 58);
            assert!(!below.trim().is_empty(), "{height}: {below:?}");
        }
    }
}

/// A call, a replaced room, someone's new identity and older messages, all at once: each has its row, one
/// under the other, and the messages get the rest. Where there is no row left, nothing more is drawn, and
/// nothing outside of the pane.
#[test]
fn every_line_over_the_messages_takes_one_row_and_leaves_the_rest() {
    let mut app = replaced_and_warned();
    let open = app.open_index().expect("a room is open");
    app.rooms[open].call_participants = 2;
    app.timeline.detached = true;
    let lines = [
        HitId::Do(Action::OpenCall),
        HitId::Do(Action::GoToNewRoom),
        accepts(&app),
        HitId::Button(Button::JumpToNewest),
    ];
    for height in 0..=6u16 {
        app.hits.clear();
        let area = Rect::new(3, 2, 70, height);
        let mut left = Rect::default();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| left = draw_banners(frame, &mut app, open, area))
            .unwrap();
        let taken = height.min(4);
        assert_eq!(left, Rect::new(3, 2 + taken, 70, height - taken));
        for (row, hit) in (0..).zip(lines) {
            let at = app.hits.rect_of(hit).map(|rect| rect.y);
            assert_eq!(at, (row < taken).then_some(2 + row), "{height}: {hit:?}");
        }
        let buffer = terminal.backend().buffer();
        assert_eq!(row_text(buffer, 2 + taken, 0, 80).trim(), "", "{height}");
    }
    // An invitation has none of them. A call that rings is shown over it all the same.
    app.rooms[open].kind = RoomKind::Invite;
    let area = Rect::new(3, 2, 70, 6);
    for ringing_call in [None, Some(ring())] {
        app.hits.clear();
        let taken = u16::from(ringing_call.is_some());
        app.ringing_call = ringing_call;
        let mut left = Rect::default();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| left = draw_banners(frame, &mut app, open, area))
            .unwrap();
        assert_eq!(left, Rect::new(3, 2 + taken, 70, 6 - taken));
        for action in [Action::OpenCall, Action::DeclineCall] {
            let at = app.hits.rect_of(HitId::Do(action)).map(|rect| rect.y);
            assert_eq!(at, (taken > 0).then_some(2), "{action:?}");
        }
    }
}

/// A call that rings in some other room.
fn ring() -> RingingCall {
    RingingCall {
        room_id: "!other:example.org".to_owned(),
        room_name: "Other".to_owned(),
        caller: "Ann".to_owned(),
        event_id: "$ring".to_owned(),
    }
}
