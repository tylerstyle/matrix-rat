//! The app's side of [`crate::rowguard`]: in the lists whose keys and buttons act at once, a
//! key or a click never acts on another entry than the one the user saw highlighted, or
//! clicked on.

use super::*;
use crate::action::Action;
use crate::manage::{Click, SettingSubview};
use crate::rowguard::{JUST_CHANGED, RowGuard};
use crate::saved::Stage;
use crate::ui::hit::HitId;

/// The row of the open list that a click on `hit` acts on at once, or highlights for the next key. `at`
/// is the highlighted one, which some buttons are for. (What only leads to a message is not among them.)
fn clicked_row(hit: HitId, at: usize) -> Option<usize> {
    if let HitId::IgnoredRow(row)
    | HitId::IgnoredUnignore(row)
    | HitId::PinnedUnpin(row)
    | HitId::SavedRemind(row)
    | HitId::SavedRemove(row) = hit
    {
        return Some(row);
    }
    let HitId::Do(Action::Manage(click)) = hit else {
        return None;
    };
    if let Click::Row(row)
    | Click::Step(row, _)
    | Click::Select(row)
    | Click::AddressRow(row)
    | Click::AddressMakeMain(row)
    | Click::AddressPublishAlt(row)
    | Click::AddressUnpublish(row)
    | Click::AddressDeleteLocal(row) = click
    {
        Some(row)
    } else if matches!(click, Click::KnockAccept | Click::ChildSuggest) {
        Some(at)
    } else {
        // (The button that takes the main address away: that is the first one.)
        (click == Click::SettingSlot(3)).then_some(0)
    }
}

impl App {
    /// What guards the rows of the open list, and which of them the highlight is on.
    fn guarded_list(&mut self) -> Option<(&mut RowGuard, usize)> {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => match info.on_top.page() {
                Some(SettingSubview::Addresses { selected, .. }) => {
                    Some((&mut info.address_guard, *selected))
                }
                // It stands over the list, and its own rows stay what they are.
                Some(_) => None,
                None => Some((&mut info.guard, info.selected)),
            },
            Some(Modal::IgnoredUsers(popup)) => Some((&mut popup.guard, popup.place.selected)),
            Some(Modal::Pinned(popup)) => Some((&mut popup.guard, popup.place.selected)),
            Some(Modal::Saved(popup)) if matches!(popup.stage, Stage::List) => {
                Some((&mut popup.guard, popup.place.selected))
            }
            _ => None,
        }
    }

    /// Whether a key may act at once on the highlighted entry of the open list. Where nobody
    /// is highlighted it does nothing, and the popup says how to go on; where the list has
    /// just changed under it, the user is told.
    pub(super) fn row_key_counts(&mut self) -> bool {
        let Some((guard, _)) = self.guarded_list() else {
            return true;
        };
        let (counts, nobody) = (guard.key_counts(), guard.nobody());
        if !counts && !nobody {
            self.show_toast(JUST_CHANGED);
        }
        counts
    }

    /// Whether a click may act at once on the entry at `row`, or on the highlighted one. Where
    /// not, the user is told, and no key acts for a moment either.
    pub(super) fn row_click_counts(&mut self, row: Option<usize>) -> bool {
        let Some((guard, at)) = self.guarded_list() else {
            return true;
        };
        let counts = guard.click_counts(row.unwrap_or(at));
        if !counts {
            guard.refused();
            self.show_toast(JUST_CHANGED);
        }
        counts
    }

    /// As [`Self::guarded_list`], to be asked only.
    fn list_guard(&self) -> Option<(&RowGuard, usize)> {
        match &self.modal {
            Some(Modal::RoomInfo(info)) => match info.on_top.page() {
                Some(SettingSubview::Addresses { selected, .. }) => {
                    Some((&info.address_guard, *selected))
                }
                Some(_) => None,
                None => Some((&info.guard, info.selected)),
            },
            Some(Modal::IgnoredUsers(popup)) => Some((&popup.guard, popup.place.selected)),
            Some(Modal::Pinned(popup)) => Some((&popup.guard, popup.place.selected)),
            Some(Modal::Saved(popup)) if matches!(popup.stage, Stage::List) => {
                Some((&popup.guard, popup.place.selected))
            }
            _ => None,
        }
    }

    /// Whether a click on `hit` is not taken, as the open list has just changed. Nothing is done here
    /// yet: [`App::what_is_meant`] asks. (What the click does asks once more, with
    /// [`Self::row_click_counts`].)
    pub(super) fn list_refuses(&self, hit: Option<HitId>) -> bool {
        let counts = |hit| {
            self.list_guard().is_none_or(|(guard, at)| {
                clicked_row(hit, at).is_none_or(|row| guard.click_counts(row))
            })
        };
        self.is_in_unseen_list(hit) || !hit.is_none_or(counts)
    }

    /// Whether `hit` is something in a list that has changed since it was drawn, so that the
    /// click is on what is not there any more. Closing the popup is not, nor is a key of the
    /// key bar, which is held to what holds for the key.
    fn is_in_unseen_list(&self, hit: Option<HitId>) -> bool {
        let in_list = !matches!(
            hit,
            None | Some(HitId::Backdrop | HitId::Overlay | HitId::PopupEscape | HitId::KeyBar(_))
        );
        in_list && self.list_guard().is_some_and(|(guard, _)| guard.unseen())
    }

    /// A click was not taken, as something has just changed: in the open list no key acts for a moment
    /// either.
    pub(super) fn list_clicked_in_vain(&mut self) {
        if let Some((guard, _)) = self.guarded_list() {
            guard.refused();
        }
    }

    /// For the tests, where no time passes: the user has seen what has changed in the open
    /// list.
    #[cfg(test)]
    pub(super) fn settle_rows(&mut self) {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => {
                info.guard.settle();
                info.address_guard.settle();
            }
            Some(Modal::IgnoredUsers(popup)) => popup.guard.settle(),
            Some(Modal::Pinned(popup)) => popup.guard.settle(),
            Some(Modal::Saved(popup)) => popup.guard.settle(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::super::*;
    use crate::action::Action;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::manage::{InfoPopup, InfoRow, OnTop, RoomSetting, SettingSubview};
    use crate::matrix::{
        ManageCmd, ManageEvent, MatrixEvent, MatrixHandle, RoomCategory, RoomDetails,
        RoomImagePackInfo, RoomKnockRequest, RoomSettingsPower, RoomSummary, SpaceChild,
        SpaceDetails,
    };
    use crate::model::PinnedMessage;
    use crate::rowguard::JUST_CHANGED;
    use crate::saved::SavedItem;
    use crate::time::given::GivenClock;
    use crate::ui;
    use crate::ui::hit::HitId;
    use crate::verify::GUARD;

    const ROOM: &str = "!rats:example.org";
    const CAROL: &str = "@carol:example.org";
    const DAVE: &str = "@dave:example.org";
    const ERIN: &str = "@erin:example.org";
    const MS: Duration = Duration::from_millis(1);
    /// A screen of the usual size, and a phone's.
    const SIZES: [(u16, u16); 2] = [(80, 24), (41, 30)];

    struct Seat {
        app: App,
        terminal: Terminal<TestBackend>,
        commands: UnboundedReceiver<MatrixCmd>,
        clock: GivenClock,
    }

    impl Seat {
        /// An app with an account and one room in which everything may be done, open.
        fn take((width, height): (u16, u16)) -> Self {
            let clock = GivenClock::start();
            let (handle, commands) = MatrixHandle::for_test();
            let config = crate::config::Config::default();
            let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@me:example.org".into(),
            });
            app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
                encrypted: false,
                id: ROOM.into(),
                name: "Rats".into(),
                category: RoomCategory::Room,
                notifications: 0,
                server_notifications: 0,
                mention: false,
                mentions: 0,
                unread: false,
                marked_unread: false,
                preview: None,
                avatar: None,
                alias: None,
                direct: false,
                muted: false,
                call_participants: 0,
                lineage: Default::default(),
            }]));
            app.rooms[0].power.can_pin = true;
            let mut seat = Self {
                app,
                terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
                commands,
                clock,
            };
            seat.look();
            seat
        }

        /// Draws, and gives back what is on the screen.
        fn look(&mut self) -> String {
            let app = &mut self.app;
            self.terminal.draw(|f| ui::draw(f, app)).unwrap();
            format!("{}", self.terminal.backend())
        }

        /// Draws only if `drawn`: the change comes between the last draw and the key.
        fn glance(&mut self, drawn: bool) {
            if drawn {
                self.look();
            }
        }

        fn press(&mut self, code: KeyCode) {
            self.press_with(code, KeyModifiers::NONE);
        }

        fn press_with(&mut self, code: KeyCode, mods: KeyModifiers) {
            self.app
                .on_event(InputEvent::Key(KeyEvent::new(code, mods)));
        }

        fn click(&mut self, (column, row): (u16, u16)) {
            self.app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        }

        /// Where `needle` stands on the screen, one cell into it, as of a new draw.
        fn spot(&mut self, needle: &str) -> (u16, u16) {
            self.spots(needle)[0]
        }

        fn spots(&mut self, needle: &str) -> Vec<(u16, u16)> {
            let text = self.look();
            let mut out = Vec::new();
            for (row, line) in text.lines().enumerate() {
                for (byte, _) in line.match_indices(needle) {
                    // The backend prints a quote before each row; one cell into the button.
                    out.push((crate::text::width(&line[..byte]) as u16, row as u16));
                }
            }
            assert!(!out.is_empty(), "{needle:?} not on screen:\n{text}");
            out
        }

        /// What was sent since the last call.
        fn sent(&mut self) -> Vec<MatrixCmd> {
            std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
        }

        /// Whom an acceptance was sent for since the last call.
        fn let_in(&mut self) -> Vec<String> {
            self.sent()
                .into_iter()
                .filter_map(|command| match command {
                    MatrixCmd::Manage(ManageCmd::AcceptKnock { user_id, .. }) => Some(user_id),
                    _ => None,
                })
                .collect()
        }

        fn info(&mut self) -> &mut InfoPopup {
            match &mut self.app.modal {
                Some(Modal::RoomInfo(info)) => info,
                other => panic!("room info is not open: {other:?}"),
            }
        }

        /// The room info is open, with these details, and the user has looked at it.
        fn open_info(&mut self, details: RoomDetails, row: InfoRow) {
            self.press(KeyCode::F(4));
            self.details(details);
            self.info().select(row);
            self.look();
            self.clock.pass(GUARD);
            self.sent();
        }

        /// Other details arrive.
        fn details(&mut self, details: RoomDetails) {
            self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            }));
        }

        fn toast(&self) -> &str {
            self.app.toast.as_ref().map_or("", |toast| toast.0.as_str())
        }
    }

    fn details() -> RoomDetails {
        RoomDetails {
            name: "Rats".into(),
            ..RoomDetails::default()
        }
    }

    /// Requests to join of these people, in this order.
    fn asking(people: &[&str]) -> RoomDetails {
        RoomDetails {
            knock_requests: people
                .iter()
                .map(|user_id| RoomKnockRequest {
                    user_id: (*user_id).into(),
                    name: String::new(),
                    reason: None,
                    acceptable: true,
                    declinable: true,
                    bannable: true,
                })
                .collect(),
            ..details()
        }
    }

    /// Whether some entry of the open list is highlighted (all but the pinned and the saved
    /// messages mark it).
    fn marked(text: &str) -> bool {
        text.contains('›')
    }

    // ----- requests to join --------------------------------------------------------------

    #[test]
    fn enter_lets_nobody_in_when_the_highlighted_request_is_gone() {
        for size in SIZES {
            for drawn in [false, true] {
                for (people, at) in [
                    (vec![DAVE, ERIN], 0),
                    (vec![CAROL, ERIN], 1),
                    (vec![CAROL, DAVE], 2),
                    (vec![DAVE], 0),
                    (vec![], 0),
                ] {
                    let mut seat = Seat::take(size);
                    seat.open_info(asking(&[CAROL, DAVE, ERIN]), InfoRow::KnockRequest(at));
                    seat.details(asking(&people));
                    seat.glance(drawn);
                    seat.press(KeyCode::Enter);
                    seat.press(KeyCode::Char(' '));
                    seat.press(KeyCode::Delete);
                    seat.press(KeyCode::Delete);
                    seat.press_with(KeyCode::Char('b'), KeyModifiers::ALT);
                    seat.press(KeyCode::Enter);
                    let told = format!("{size:?}, drawn: {drawn}, {people:?}");
                    let sent = seat.sent();
                    assert!(sent.is_empty(), "{told}: {sent:?}");
                    assert_eq!(seat.app.window_asks(), None, "{told}");
                    let info = seat.info();
                    assert!(info.busy.is_none(), "{told}");
                    assert!(info.on_top.reason().is_none(), "{told}");
                    assert_eq!(info.filter.as_str(), "", "{told}");
                    // Also later: nobody is highlighted until the user chooses.
                    seat.look();
                    seat.clock.pass(GUARD * 2);
                    seat.press(KeyCode::Enter);
                    assert!(seat.sent().is_empty(), "{told}");
                }
            }
        }
    }

    #[test]
    fn the_room_info_says_that_the_highlighted_request_is_gone_and_how_to_go_on() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
            assert!(marked(&seat.look()));
            seat.details(asking(&[DAVE]));
            let text = seat.look();
            assert!(!marked(&text), "{text}");
            assert!(!text.contains(" accept "), "{text}");
            assert!(text.contains("That entry is gone."), "{text}");
            assert!(text.contains("↑↓ choose another"), "{text}");
            insta::assert_snapshot!(format!("request_gone_{}", size.0), text);
            seat.press(KeyCode::Down);
            let text = seat.look();
            assert!(marked(&text), "{text}");
            assert!(!text.contains("That entry is gone."), "{text}");
        }
    }

    /// Down goes to who has come to the place, up to the one above it, so that one request
    /// after the other can be answered.
    #[test]
    fn a_step_goes_on_from_the_place_of_the_request_that_is_gone() {
        for (gone, left, down, up) in [
            (0, [DAVE, ERIN], Some(DAVE), None),
            (1, [CAROL, ERIN], Some(ERIN), Some(CAROL)),
            // Below the requests the list goes on with other things.
            (2, [CAROL, DAVE], None, Some(DAVE)),
        ] {
            for (step, whom) in [(KeyCode::Down, down), (KeyCode::Up, up)] {
                for drawn in [false, true] {
                    let mut seat = Seat::take(SIZES[0]);
                    seat.open_info(asking(&[CAROL, DAVE, ERIN]), InfoRow::KnockRequest(gone));
                    seat.details(asking(&left));
                    seat.glance(drawn);
                    seat.press(step);
                    let there = seat.info().selected_knock_request();
                    assert_eq!(
                        there.map(|req| req.user_id.as_str()),
                        whom,
                        "{gone}, {step:?}"
                    );
                    if let Some(whom) = whom {
                        // Only the highlighted one went: the step went where it was meant to.
                        seat.press(KeyCode::Enter);
                        assert_eq!(seat.let_in(), [whom], "{gone}, {step:?}, {drawn}");
                    }
                }
            }
        }
    }

    #[test]
    fn enter_lets_in_who_was_highlighted_wherever_their_request_has_moved() {
        for drawn in [false, true] {
            for people in [vec![DAVE, ERIN], vec![ERIN, CAROL, DAVE], vec![DAVE]] {
                let mut seat = Seat::take(SIZES[0]);
                seat.open_info(asking(&[CAROL, DAVE, ERIN]), InfoRow::KnockRequest(1));
                seat.details(asking(&people));
                seat.glance(drawn);
                seat.press(KeyCode::Enter);
                assert_eq!(seat.let_in(), [DAVE], "{people:?}, drawn: {drawn}");
            }
        }
    }

    /// The step was meant for the list as it was: it can have gone to a request that has just
    /// come, and that nobody has read.
    #[test]
    fn enter_after_a_step_into_requests_that_have_just_changed_waits() {
        for drawn in [false, true] {
            let mut seat = Seat::take(SIZES[0]);
            seat.open_info(asking(&[CAROL, ERIN]), InfoRow::KnockRequest(0));
            seat.details(asking(&[CAROL, DAVE, ERIN]));
            seat.glance(drawn);
            seat.press(KeyCode::Down);
            seat.press(KeyCode::Enter);
            assert!(seat.let_in().is_empty(), "drawn: {drawn}");
            assert_eq!(seat.toast(), "The list just changed: please try again");
            seat.look();
            seat.clock.pass(GUARD);
            seat.press(KeyCode::Enter);
            assert_eq!(seat.let_in(), [DAVE]);
        }
    }

    #[test]
    fn a_click_on_accept_lets_nobody_else_in_when_the_requests_have_just_changed() {
        for size in SIZES {
            // The one whose button it was is gone, and the screen does not show it yet.
            let mut seat = Seat::take(size);
            seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
            let accept = seat.spot(" accept ");
            seat.details(asking(&[DAVE]));
            seat.click(accept);
            assert!(seat.let_in().is_empty(), "{size:?}");
            // It shows it now, and the click was still meant for the list as it was.
            seat.look();
            seat.click(accept);
            seat.click(accept);
            assert!(seat.let_in().is_empty(), "{size:?}");

            // The button has moved to where another row was.
            let mut seat = Seat::take(size);
            seat.open_info(asking(&[DAVE, ERIN]), InfoRow::KnockRequest(0));
            seat.details(asking(&[CAROL, DAVE, ERIN]));
            let accept = seat.spot(" accept ");
            seat.click(accept);
            assert!(seat.let_in().is_empty(), "{size:?}");
            assert_eq!(seat.toast(), "The list just changed: please try again");
            seat.clock.pass(GUARD);
            let accept = seat.spot(" accept ");
            seat.click(accept);
            assert_eq!(seat.let_in(), [DAVE], "{size:?}");
        }
    }

    /// The topic has a line more now, and what stands below it has moved without any request
    /// having come or gone.
    #[test]
    fn a_double_click_on_accept_lets_nobody_else_in_when_the_window_has_just_moved() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(1));
            let accept = seat.spot(" accept ");
            seat.details(RoomDetails {
                topic: "All about rats".into(),
                ..asking(&[CAROL, DAVE])
            });
            seat.look();
            assert_ne!(seat.spot(" accept "), accept, "{size:?}");
            seat.click(accept);
            seat.look();
            seat.click(accept);
            assert!(seat.let_in().is_empty(), "{size:?}");
            // What has not moved can be used at once.
            seat.look();
            seat.clock.pass(GUARD);
            seat.details(RoomDetails {
                topic: "All about cats".into(),
                ..asking(&[CAROL, DAVE])
            });
            let accept = seat.spot(" accept ");
            let whose = seat
                .info()
                .selected_knock_request()
                .unwrap()
                .user_id
                .clone();
            seat.click(accept);
            assert_eq!(seat.let_in(), [whose], "{size:?}");
        }
    }

    /// People join all the time while a request is to be answered.
    #[test]
    fn a_wave_of_joins_does_not_hold_back_the_requests() {
        let with_members = |people: &[&str], count: usize| RoomDetails {
            members: (0..count)
                .map(|n| crate::matrix::RoomMember {
                    user_id: format!("@m{n:02}:example.org"),
                    name: format!("m{n:02}"),
                    ..Default::default()
                })
                .collect(),
            ..asking(people)
        };
        for (at, by_key) in [(0, true), (1, false)] {
            let mut seat = Seat::take(SIZES[0]);
            let all = with_members(&[CAROL, DAVE, ERIN], 1);
            seat.open_info(all, InfoRow::KnockRequest(at));
            for count in 2..6 {
                seat.details(with_members(&[DAVE, ERIN], count));
                seat.look();
                seat.clock.pass(GUARD / 2);
            }
            seat.details(with_members(&[DAVE, ERIN], 6));
            if by_key {
                seat.look();
                seat.press(KeyCode::Down);
                seat.press(KeyCode::Enter);
            } else {
                let accept = seat.spot(" accept ");
                seat.click(accept);
            }
            assert_eq!(seat.let_in(), [DAVE], "by a key: {by_key}");
        }
    }

    // ----- what the page asks before it hands over a tap ---------------------------------

    /// The phone's keyboard stays as it is with a tap that is not taken: so it has to be said of every
    /// place, before the click comes, whether that is refused.
    #[test]
    fn a_tap_is_said_to_be_taken_where_its_click_is() {
        type Step = fn(&mut Seat);
        let lists: [(&str, Step, Step); 7] = [
            (
                "requests to join",
                |seat| seat.open_info(asking(&[CAROL, DAVE, ERIN]), InfoRow::KnockRequest(1)),
                |seat| seat.details(asking(&[DAVE, ERIN])),
            ),
            (
                "the rooms of a space",
                |seat| seat.open_info(rooms_inside(&["ants", "bees", "cats"]), InfoRow::Child(1)),
                |seat| seat.details(rooms_inside(&["bees", "cats"])),
            ),
            (
                "the addresses",
                |seat| seat.open_addresses(addresses("main", &["ants", "bees"], &["bees"]), 1),
                |seat| seat.details(addresses("ants", &["bees"], &["bees"])),
            ),
            (
                "the addresses, the first one",
                |seat| seat.open_addresses(addresses("main", &["ants", "bees"], &["bees"]), 0),
                |seat| seat.details(addresses("cats", &["main", "ants"], &["ants", "bees"])),
            ),
            (
                "ignored users",
                |seat| seat.open_ignored(&[CAROL, DAVE, ERIN], 1),
                |seat| seat.ignored(&[DAVE, ERIN]),
            ),
            (
                "pinned messages",
                |seat| seat.open_pinned(&["$a", "$b", "$c"], 1),
                |seat| seat.pinned(&["$b", "$c"]),
            ),
            (
                "saved messages",
                |seat| seat.open_saved(&["$a", "$b", "$c"], 0),
                |seat| {
                    seat.press(KeyCode::Delete);
                    seat.press(KeyCode::Delete);
                },
            ),
        ];
        let mut wrong = Vec::new();
        for size in SIZES {
            for (name, open, change) in lists {
                for (drawn, later) in [(false, false), (true, false), (true, true)] {
                    let changed = || {
                        let mut seat = Seat::take(size);
                        open(&mut seat);
                        change(&mut seat);
                        seat.glance(drawn);
                        if later {
                            seat.clock.pass(GUARD);
                        }
                        seat.app.toast = None;
                        seat.app.clicks_apart();
                        seat
                    };
                    let mut spots: Vec<((u16, u16), HitId)> = Vec::new();
                    {
                        let seat = changed();
                        let hits = &seat.app.hits;
                        for &(rect, hit) in hits.entries() {
                            let on_top = rect.positions().map(|cell| (cell.x, cell.y));
                            let mut on_top = on_top.filter(|&(x, y)| hits.at(x, y) == Some(hit));
                            spots.extend(on_top.next().map(|cell| (cell, hit)));
                        }
                    }
                    let mut refused = 0;
                    for &(cell, hit) in &spots {
                        let mut seat = changed();
                        let is_meant = seat.app.is_tap_meant(cell, None);
                        seat.click(cell);
                        let is_refused = seat.toast() == JUST_CHANGED;
                        refused += usize::from(is_refused);
                        if is_meant == is_refused {
                            let when = format!("{size:?}, drawn: {drawn}, later: {later}");
                            wrong.push(format!("{name}, {when}: {hit:?}"));
                        }
                    }
                    let some = refused > 0 && refused < spots.len();
                    assert!(if later { refused == 0 } else { some }, "{name}: {refused}");
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    // ----- the room info's other rows that act at once -----------------------------------

    fn rooms_inside(rooms: &[&str]) -> RoomDetails {
        RoomDetails {
            space: Some(SpaceDetails {
                children: rooms
                    .iter()
                    .map(|name| SpaceChild {
                        room_id: format!("!{name}:example.org"),
                        name: (*name).into(),
                        ..SpaceChild::default()
                    })
                    .collect(),
                more: false,
                can_edit: true,
                names_error: None,
            }),
            ..details()
        }
    }

    fn packs(names: &[&str]) -> RoomDetails {
        RoomDetails {
            image_packs: names
                .iter()
                .map(|name| RoomImagePackInfo {
                    state_key: (*name).into(),
                    name: (*name).into(),
                    ..RoomImagePackInfo::default()
                })
                .collect(),
            ..details()
        }
    }

    #[test]
    fn no_other_room_of_a_space_is_suggested_when_the_highlighted_one_is_gone() {
        for drawn in [false, true] {
            let mut seat = Seat::take(SIZES[0]);
            seat.open_info(rooms_inside(&["ants", "bees", "cats"]), InfoRow::Child(1));
            seat.details(rooms_inside(&["ants", "cats"]));
            seat.glance(drawn);
            for code in [KeyCode::Char(' '), KeyCode::Delete, KeyCode::Enter] {
                seat.press(code);
            }
            let sent = seat.sent();
            assert!(sent.is_empty(), "drawn: {drawn}: {sent:?}");
            assert_eq!(seat.info().filter.as_str(), "");
            assert_eq!(seat.app.window_asks(), None);
            seat.press(KeyCode::Down);
            seat.press(KeyCode::Char(' '));
            assert!(matches!(
                seat.sent().as_slice(),
                [MatrixCmd::Manage(ManageCmd::EditSpace { child_id, .. })]
                    if child_id == "!cats:example.org"
            ));
        }
    }

    #[test]
    fn no_other_image_pack_is_switched_when_the_highlighted_one_is_gone() {
        for drawn in [false, true] {
            let mut seat = Seat::take(SIZES[0]);
            seat.open_info(packs(&["ants", "bees"]), InfoRow::ImagePack(0));
            seat.details(packs(&["bees"]));
            seat.glance(drawn);
            for code in [
                KeyCode::Enter,
                KeyCode::Char(' '),
                KeyCode::Left,
                KeyCode::Right,
            ] {
                seat.press(code);
            }
            let sent = seat.sent();
            assert!(sent.is_empty(), "drawn: {drawn}: {sent:?}");
            assert_eq!(seat.info().filter.as_str(), "");
        }
        // A click on a pack switches it, so it is held to the same.
        let mut seat = Seat::take(SIZES[0]);
        seat.open_info(packs(&["ants", "bees"]), InfoRow::Leave);
        let ants = seat.spot("ants");
        seat.details(packs(&["bees"]));
        seat.click(ants);
        seat.look();
        seat.click(ants);
        let sent = seat.sent();
        assert!(sent.is_empty(), "{sent:?}");
        seat.clock.pass(GUARD);
        seat.click(ants);
        assert!(matches!(
            seat.sent().as_slice(),
            [MatrixCmd::SetImagePackEnabledGlobally { state_key, enabled: true, .. }]
                if state_key == "bees"
        ));
    }

    /// An update of the room that has changed nothing is no reason to hold a click back once
    /// the user has scrolled.
    #[test]
    fn a_click_after_scrolling_counts_where_the_rows_are_the_same_ones() {
        let names: Vec<String> = (10..40).map(|n| format!("pack{n}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut seat = Seat::take(SIZES[0]);
        seat.open_info(packs(&names), InfoRow::ImagePack(0));
        let first = seat.spot("pack10");
        seat.details(packs(&names));
        seat.look();
        seat.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: first.0,
            row: first.1,
            modifiers: KeyModifiers::NONE,
        }));
        let text = seat.look();
        let line = text.lines().nth(first.1 as usize).unwrap();
        let there = names.iter().find(|name| line.contains(**name)).unwrap();
        assert_ne!(*there, "pack10");
        seat.click(first);
        let sent = seat.sent();
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::SetImagePackEnabledGlobally { state_key, .. }] if state_key == there
            ),
            "{there}: {sent:?}, {}",
            seat.toast()
        );
    }

    /// The settings are opened, and before that is drawn an update of the room comes in.
    #[test]
    fn opening_the_settings_holds_back_no_click_on_what_stands_above_them() {
        let mut seat = Seat::take((80, 50));
        seat.open_info(packs(&["ants", "bees"]), InfoRow::SettingsToggle);
        let ants = seat.spot("ants");
        seat.press(KeyCode::Right);
        seat.details(packs(&["ants", "bees"]));
        assert_eq!(seat.spot("ants"), ants);
        seat.click(ants);
        let sent = seat.sent();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                MatrixCmd::SetImagePackEnabledGlobally { state_key, .. } if state_key == "ants"
            )),
            "{sent:?}, {}",
            seat.toast()
        );
    }

    /// The same, and with the update the list has moved as well: "Direct chat", which is
    /// switched at once, stands where a member stood when the user last looked.
    #[test]
    fn a_click_where_a_member_stood_switches_no_setting_that_has_just_come_there() {
        let with_packs = |count: usize| {
            let names: Vec<String> = (0..count).map(|n| format!("pack{n}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            RoomDetails {
                members: (0..14)
                    .map(|n| crate::matrix::RoomMember {
                        user_id: format!("@m{n:02}:example.org"),
                        name: format!("m{n:02}"),
                        ..Default::default()
                    })
                    .collect(),
                ..packs(&names)
            }
        };
        let mut met = 0;
        for more in 0..8 {
            let mut seat = Seat::take((80, 60));
            seat.open_info(with_packs(1), InfoRow::SettingsToggle);
            let members: Vec<u16> = (0..14).map(|n| seat.spot(&format!("m{n:02}")).1).collect();
            seat.press(KeyCode::Right);
            seat.details(with_packs(1 + more));
            let direct = seat.spot("Direct chat");
            if !members.contains(&direct.1) {
                continue;
            }
            met += 1;
            let switched = |seat: &mut Seat| {
                (seat.sent().iter())
                    .any(|sent| matches!(sent, MatrixCmd::Manage(ManageCmd::SetDirect { .. })))
            };
            seat.click(direct);
            assert!(!switched(&mut seat), "{more} more");
            seat.clock.pass(GUARD);
            let direct = seat.spot("Direct chat");
            seat.click(direct);
            assert!(switched(&mut seat), "{more} more: {}", seat.toast());
        }
        assert!(met > 1, "{met}");
    }

    /// The first row of a space goes, to which the user was about to go.
    #[test]
    fn up_to_a_first_row_that_has_just_gone_means_no_other_row() {
        let space = |can_invite: bool| RoomDetails {
            can_invite,
            space: Some(SpaceDetails::default()),
            ..details()
        };
        let mut seat = Seat::take(SIZES[0]);
        seat.open_info(space(true), InfoRow::Leave);
        seat.info().space = true;
        seat.details(space(true));
        seat.info().select(InfoRow::Leave);
        seat.look();
        seat.clock.pass(GUARD);
        assert_eq!(seat.info().rows()[..2], [InfoRow::Invite, InfoRow::Leave]);
        seat.details(space(false));
        assert_eq!(seat.info().rows()[0], InfoRow::Leave);
        seat.press(KeyCode::Up);
        seat.press(KeyCode::Enter);
        assert_eq!(seat.app.window_asks(), None, "{}", seat.toast());
        assert_eq!(seat.toast(), "The list just changed: please try again");
        seat.look();
        seat.clock.pass(GUARD);
        seat.press(KeyCode::Enter);
        assert!(seat.app.window_asks().is_some());
    }

    #[test]
    fn a_click_that_is_not_taken_moves_no_highlight() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_info(packs(&["ants", "bees", "cats"]), InfoRow::Leave);
        let ants = seat.spot("ants");
        seat.details(packs(&["bees", "cats"]));
        seat.look();
        seat.click(ants);
        assert_eq!(seat.info().current(), Some(InfoRow::Leave));
        // Nor does it end that nobody is highlighted.
        seat.clock.pass(GUARD);
        seat.click(ants);
        seat.sent();
        assert_eq!(seat.info().current(), Some(InfoRow::ImagePack(0)));
        seat.details(packs(&["cats"]));
        seat.look();
        seat.click(ants);
        assert_eq!(seat.info().current(), None);
        for code in [KeyCode::Enter, KeyCode::Char(' ')] {
            seat.press(code);
        }
        let sent = seat.sent();
        assert!(sent.is_empty(), "{sent:?}");
    }

    /// Carol is highlighted, and the user has clicked on Dave, who has gone.
    #[test]
    fn a_key_right_after_a_click_where_another_one_stood_lets_nobody_in() {
        for size in SIZES {
            for steps in [0, 1] {
                let mut seat = Seat::take(size);
                seat.open_info(asking(&[CAROL, DAVE, ERIN]), InfoRow::KnockRequest(0));
                let dave = seat.spot(DAVE);
                seat.details(asking(&[CAROL, ERIN]));
                seat.look();
                seat.clock.pass(GUARD / 2);
                seat.click(dave);
                assert_eq!(seat.info().current(), Some(InfoRow::KnockRequest(0)));
                for _ in 0..steps {
                    seat.press(KeyCode::Down);
                }
                seat.press(KeyCode::Enter);
                // A moment after the click, not after the change.
                seat.clock.pass(GUARD - MS);
                seat.press(KeyCode::Enter);
                assert!(seat.let_in().is_empty(), "{size:?}, {steps}");
                seat.clock.pass(MS);
                seat.press(KeyCode::Enter);
                assert_eq!(seat.let_in(), [[CAROL, ERIN][steps]], "{size:?}, {steps}");
            }
        }
    }

    /// The same before the screen shows that he has.
    #[test]
    fn a_key_right_after_a_click_on_a_list_that_is_not_drawn_yet_lets_nobody_in() {
        for size in SIZES {
            for drawn in [false, true] {
                let mut seat = Seat::take(size);
                seat.open_info(asking(&[CAROL, DAVE, ERIN]), InfoRow::KnockRequest(0));
                let dave = seat.spot(DAVE);
                seat.details(asking(&[CAROL, ERIN]));
                seat.click(dave);
                seat.glance(drawn);
                seat.press(KeyCode::Enter);
                seat.look();
                seat.clock.pass(GUARD - MS);
                seat.press(KeyCode::Enter);
                assert!(seat.let_in().is_empty(), "{size:?}, {drawn}");
                seat.clock.pass(MS);
                seat.press(KeyCode::Enter);
                assert_eq!(seat.let_in(), [CAROL], "{size:?}, {drawn}");
            }
        }
    }

    /// The wheel says nothing about who is in the list.
    #[test]
    fn a_turn_of_the_wheel_does_not_let_in_who_has_just_come() {
        for size in SIZES {
            for drawn in [false, true] {
                let mut seat = Seat::take(size);
                seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
                let dave = seat.spot(DAVE);
                let turn = |seat: &mut Seat, kind| {
                    seat.app.on_event(InputEvent::Mouse(MouseEvent {
                        kind,
                        column: dave.0,
                        row: dave.1,
                        modifiers: KeyModifiers::NONE,
                    }));
                };
                turn(&mut seat, MouseEventKind::ScrollDown);
                turn(&mut seat, MouseEventKind::ScrollUp);
                seat.details(asking(&[CAROL, ERIN, DAVE]));
                seat.glance(drawn);
                seat.press(KeyCode::Down);
                seat.press(KeyCode::Enter);
                assert!(seat.let_in().is_empty(), "{size:?}, {drawn}");
                // Nor is a click taken on the line where Dave was.
                seat.press(KeyCode::Up);
                assert_eq!(seat.spot(ERIN).1, dave.1, "{size:?}, {drawn}");
                seat.click(dave);
                let carol = Some(InfoRow::KnockRequest(0));
                assert_eq!(seat.info().current(), carol, "{size:?}, {drawn}");
            }
        }
    }

    /// Whom the user points at then is the one they mean.
    #[test]
    fn a_click_that_is_taken_ends_the_wait_after_one_that_was_not() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_ignored(&[CAROL, DAVE, ERIN], 1);
        let erin = seat.spot(ERIN);
        seat.ignored(&[CAROL, DAVE]);
        seat.click(erin);
        let carol = seat.spot(CAROL);
        seat.press(KeyCode::Delete);
        assert!(seat.unignored().is_empty());
        seat.click(carol);
        seat.press(KeyCode::Delete);
        assert_eq!(seat.unignored(), [CAROL]);
    }

    /// One of the settings stands over the room info, and that changes below it.
    #[test]
    fn a_setting_that_covers_the_room_info_is_not_held_back_by_its_rows() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
        seat.info().on_top = OnTop::Page(SettingSubview::ListConfirm {
            focus: 2,
            scroll: 0,
        });
        seat.look();
        seat.details(asking(&[DAVE]));
        seat.look();
        seat.details(asking(&[CAROL, ERIN, DAVE]));
        let button = HitId::Do(Action::Manage(crate::manage::Click::SettingChoice(0)));
        assert!(!seat.app.is_in_unseen_list(Some(button)));
        assert!(seat.app.row_key_counts());
        assert_eq!(seat.toast(), "");
    }

    impl Seat {
        /// Something stands over the open list, until `after` has happened under it.
        fn cover(&mut self, after: impl FnOnce(&mut Self)) {
            self.info().on_top = OnTop::Page(SettingSubview::ListConfirm {
                focus: 2,
                scroll: 0,
            });
            self.look();
            after(self);
            self.look();
            self.info().on_top = OnTop::Nothing;
        }

        /// The phone is on its side for a moment, and the list scrolls to what is highlighted.
        fn turn_and_back(&mut self) {
            let size = self.terminal.size().unwrap();
            for height in [10, size.height] {
                self.terminal.backend_mut().resize(size.width, height);
                self.look();
            }
        }

        fn chooses_who_can_join(&mut self) -> bool {
            matches!(
                self.info().on_top.page(),
                Some(SettingSubview::JoinRule { .. })
            )
        }
    }

    /// The room info with its settings open, in a window that is too low for all of them, and
    /// one of them highlighted that is further down.
    fn settings_in_a_low_window(high: u16) -> (Seat, RoomDetails) {
        let mut seat = Seat::take((60, high));
        let mut room = addresses("main", &["ants"], &[]);
        room.settings_power.can_join_rule = true;
        seat.open_info(room.clone(), InfoRow::SettingsToggle);
        seat.press(KeyCode::Right);
        for _ in 0..3 {
            seat.press(KeyCode::Down);
        }
        (seat, room)
    }

    /// The phone is turned while one of the settings stands over the list, and an update that
    /// changes nothing comes meanwhile. The rows are on other lines after that.
    #[test]
    fn rows_that_the_user_has_moved_under_a_setting_can_be_clicked_at_once() {
        for high in [22, 24, 26, 28, 30] {
            let (mut seat, room) = settings_in_a_low_window(high);
            let before = seat.spot("  Who can join");
            seat.cover(|seat| {
                seat.details(room);
                seat.turn_and_back();
                seat.clock.pass(GUARD);
            });
            let after = seat.spot("  Who can join");
            assert_ne!(before, after, "{high}");
            seat.click(after);
            assert!(seat.chooses_who_can_join(), "{high}: {}", seat.toast());
        }
    }

    /// The user may still go by where the row stood before.
    #[test]
    fn rows_that_were_covered_for_less_than_a_moment_wait_for_the_rest_of_it() {
        let (mut seat, room) = settings_in_a_low_window(24);
        seat.look();
        seat.cover(|seat| {
            seat.details(room);
            seat.turn_and_back();
            seat.clock.pass(GUARD - MS);
        });
        let row = seat.spot("  Who can join");
        seat.click(row);
        assert!(!seat.chooses_who_can_join());
        assert_eq!(seat.toast(), JUST_CHANGED);
        seat.clock.pass(MS);
        seat.click(row);
        assert!(seat.chooses_who_can_join(), "{}", seat.toast());
    }

    #[test]
    fn a_click_where_another_one_stood_before_a_setting_covered_them_lets_nobody_in() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
            let carol = seat.spot(CAROL);
            seat.cover(|seat| {
                seat.details(asking(&[ERIN, CAROL, DAVE]));
                seat.look();
                seat.clock.pass(GUARD * 2);
            });
            seat.look();
            for wait in [Duration::ZERO, GUARD - MS] {
                seat.clock.pass(wait);
                seat.click(carol);
                seat.press(KeyCode::Enter);
                assert!(seat.let_in().is_empty(), "{size:?}, {wait:?}");
            }
            seat.clock.pass(GUARD);
            seat.click(carol);
            seat.press(KeyCode::Enter);
            assert_eq!(seat.let_in(), [ERIN], "{size:?}: {}", seat.look());
        }
    }

    #[test]
    fn requests_that_have_changed_under_a_setting_wait_until_they_are_seen() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
        seat.info().on_top = OnTop::Page(SettingSubview::ListConfirm {
            focus: 2,
            scroll: 0,
        });
        seat.look();
        seat.details(asking(&[CAROL, ERIN, DAVE]));
        seat.look();
        seat.clock.pass(GUARD * 2);
        seat.info().on_top = OnTop::Nothing;
        seat.look();
        seat.press(KeyCode::Down);
        seat.press(KeyCode::Enter);
        assert!(seat.let_in().is_empty());
        seat.clock.pass(GUARD);
        seat.press(KeyCode::Enter);
        assert_eq!(seat.let_in(), [ERIN]);
    }

    // ----- the addresses of a room -------------------------------------------------------

    /// A room with this main address and these other ones, which may all be changed.
    fn addresses(main: &str, alts: &[&str], local: &[&str]) -> RoomDetails {
        let full = |names: &[&str]| {
            names
                .iter()
                .map(|name| format!("#{name}:example.org"))
                .collect()
        };
        RoomDetails {
            canonical_alias: Some(format!("#{main}:example.org")),
            alt_aliases: full(alts),
            local_aliases: full(local),
            own_homeserver: Some("example.org".into()),
            settings_power: RoomSettingsPower {
                can_aliases: true,
                ..RoomSettingsPower::default()
            },
            ..details()
        }
    }

    impl Seat {
        /// The addresses are open, the one at `row` is highlighted, and the keys are at the
        /// buttons.
        fn open_addresses(&mut self, details: RoomDetails, row: usize) {
            self.press(KeyCode::F(4));
            self.details(details);
            self.info().settings_open = true;
            self.info().select(InfoRow::Setting(RoomSetting::Addresses));
            self.press(KeyCode::Enter);
            assert!(matches!(
                self.info().on_top.page(),
                Some(SettingSubview::Addresses { .. })
            ));
            self.press(KeyCode::Tab);
            for _ in 0..row {
                self.press(KeyCode::Down);
            }
            self.look();
            self.clock.pass(GUARD);
            self.sent();
        }

        /// The main and the other addresses that were sent since the last call.
        fn published(&mut self) -> Vec<(Option<String>, Vec<String>)> {
            self.sent()
                .into_iter()
                .filter_map(|command| match command {
                    MatrixCmd::Manage(ManageCmd::SetAddresses {
                        canonical,
                        alt_aliases,
                        ..
                    }) => Some((canonical, alt_aliases)),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn no_other_address_is_changed_when_the_highlighted_one_is_gone() {
        for size in SIZES {
            for drawn in [false, true] {
                let mut seat = Seat::take(size);
                seat.open_addresses(addresses("main", &["ants", "bees"], &["bees"]), 1);
                seat.details(addresses("main", &["bees"], &["bees"]));
                seat.glance(drawn);
                for code in [
                    KeyCode::Char('m'),
                    KeyCode::Char('u'),
                    KeyCode::Delete,
                    KeyCode::Delete,
                ] {
                    seat.press(code);
                }
                let sent = seat.sent();
                assert!(sent.is_empty(), "{size:?}, drawn: {drawn}: {sent:?}");
                let text = seat.look();
                assert!(text.contains("↑↓ choose another"), "{text}");
                assert!(!text.contains("[Unpublish]"), "{text}");
                assert!(text.contains("That address is gone."), "{text}");
                insta::assert_snapshot!(format!("address_gone_{}", size.0), text);
                seat.press(KeyCode::Down);
                seat.press(KeyCode::Char('u'));
                let main = Some("#main:example.org".to_owned());
                assert_eq!(seat.published(), [(main, vec![])]);
            }
        }
    }

    #[test]
    fn the_highlight_stays_with_its_address_as_the_addresses_move() {
        for drawn in [false, true] {
            let mut seat = Seat::take(SIZES[0]);
            seat.open_addresses(addresses("main", &["ants", "bees"], &[]), 2);
            // Somebody else has made another one the main address.
            seat.details(addresses("ants", &["bees", "main"], &[]));
            seat.glance(drawn);
            seat.press(KeyCode::Char('u'));
            assert_eq!(
                seat.published(),
                [(
                    Some("#ants:example.org".to_owned()),
                    vec!["#main:example.org".to_owned()]
                )],
                "drawn: {drawn}"
            );
        }
    }

    #[test]
    fn a_click_on_an_address_button_changes_no_other_address() {
        for size in SIZES {
            for button in ["[Make main]", "[Unpublish]"] {
                let mut seat = Seat::take(size);
                seat.open_addresses(addresses("main", &["ants", "bees"], &[]), 1);
                let at = seat.spot(button);
                seat.details(addresses("main", &["bees"], &[]));
                seat.click(at);
                seat.look();
                seat.click(at);
                seat.click(at);
                let sent = seat.sent();
                assert!(sent.is_empty(), "{size:?}, {button}: {sent:?}");
            }
        }
    }

    /// The next key would act on the one that is highlighted.
    #[test]
    fn a_click_highlights_no_other_address_than_the_one_that_stood_there() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_addresses(addresses("main", &["ants", "bees", "cats"], &[]), 3);
            let ants = seat.spot("#ants");
            seat.details(addresses("main", &["bees", "cats"], &[]));
            assert_eq!(seat.spot("#bees"), ants, "{size:?}");
            let on = |seat: &mut Seat| match seat.info().on_top.page() {
                Some(SettingSubview::Addresses { selected, .. }) => *selected,
                _ => panic!("the addresses are not open"),
            };
            seat.click(ants);
            assert_eq!(on(&mut seat), 2, "{size:?}");
            seat.clock.pass(GUARD);
            seat.click(ants);
            assert_eq!(on(&mut seat), 1, "{size:?}");
        }
    }

    #[test]
    fn a_click_on_clear_main_takes_no_other_main_address_away() {
        for (size, button) in [(SIZES[0], "[Clear main]"), (SIZES[1], "[No main]")] {
            let mut seat = Seat::take(size);
            seat.open_addresses(addresses("ants", &["bees"], &[]), 0);
            let at = seat.spot(button);
            seat.details(addresses("bees", &["ants"], &[]));
            seat.click(at);
            seat.look();
            seat.click(at);
            assert!(seat.published().is_empty(), "{size:?}");
            assert_eq!(seat.toast(), "The list just changed: please try again");
            seat.clock.pass(GUARD);
            seat.click(at);
            let alts = vec!["#ants:example.org".to_owned()];
            assert_eq!(seat.published(), [(None, alts)], "{size:?}");
        }
    }

    // ----- ignored users -----------------------------------------------------------------

    impl Seat {
        fn ignored(&mut self, people: &[&str]) {
            let people = people.iter().map(|user_id| (*user_id).into()).collect();
            self.app.on_matrix(MatrixEvent::IgnoredUsers(people));
        }

        /// The ignored users are open, and the one at `row` is highlighted.
        fn open_ignored(&mut self, people: &[&str], row: usize) {
            self.ignored(people);
            self.app.modal = Some(Modal::IgnoredUsers(crate::modal::IgnoredUsersPopup::new(
                &self.app.ignored_users,
            )));
            for _ in 0..row {
                self.press(KeyCode::Down);
            }
            self.look();
            self.clock.pass(GUARD);
            self.sent();
        }

        /// Who was not to be ignored any more since the last call.
        fn unignored(&mut self) -> Vec<String> {
            self.sent()
                .into_iter()
                .filter_map(|command| match command {
                    MatrixCmd::UnignoreUser { user_id, .. } => Some(user_id),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn nobody_else_is_unignored_when_the_highlighted_user_is_gone() {
        for size in SIZES {
            for drawn in [false, true] {
                for code in [KeyCode::Enter, KeyCode::Delete] {
                    let mut seat = Seat::take(size);
                    seat.open_ignored(&[CAROL, DAVE, ERIN], 1);
                    seat.press(code);
                    assert_eq!(seat.unignored(), [DAVE]);
                    seat.ignored(&[CAROL, ERIN]);
                    seat.glance(drawn);
                    seat.press(code);
                    assert!(seat.unignored().is_empty(), "{size:?}, {drawn}, {code:?}");
                    let text = seat.look();
                    assert!(!marked(&text), "{text}");
                    assert!(text.contains("↑↓ choose another"), "{text}");
                    seat.press(KeyCode::Down);
                    seat.press(code);
                    assert_eq!(seat.unignored(), [ERIN], "{size:?}, {drawn}, {code:?}");
                }
            }
        }
    }

    #[test]
    fn a_click_on_unignore_means_nobody_else_when_the_list_has_just_changed() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_ignored(&[CAROL, DAVE, ERIN], 0);
        let button = seat.spot(" unignore ");
        seat.ignored(&[DAVE, ERIN]);
        seat.click(button);
        seat.look();
        seat.click(button);
        seat.look();
        seat.click(button);
        assert!(seat.unignored().is_empty());
        seat.clock.pass(GUARD);
        // Now one highlights who is there, and the next meets their button.
        seat.click(button);
        seat.look();
        assert!(seat.unignored().is_empty());
        seat.click(button);
        assert_eq!(seat.unignored(), [DAVE]);
    }

    /// The next key would act on the one that is highlighted.
    #[test]
    fn a_click_highlights_no_other_ignored_user_than_the_one_that_stood_there() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_ignored(&[CAROL, DAVE, ERIN], 2);
            let carol = seat.spot(CAROL);
            seat.ignored(&[DAVE, ERIN]);
            assert_eq!(seat.spot(DAVE), carol, "{size:?}");
            seat.click(carol);
            seat.press(KeyCode::Delete);
            assert!(seat.unignored().is_empty(), "{size:?}");
            seat.clock.pass(GUARD);
            seat.click(carol);
            seat.press(KeyCode::Delete);
            assert_eq!(seat.unignored(), [DAVE], "{size:?}");
        }
    }

    /// The window is as high as its list is long, so that somebody going from the end of it
    /// moves everybody.
    #[test]
    fn a_double_click_on_unignore_means_nobody_else_when_the_window_has_just_moved() {
        let people = ["@a:x.org", "@b:x.org", "@c:x.org", "@d:x.org", "@e:x.org"];
        let mut moved = false;
        for size in SIZES {
            for count in [4, 5] {
                let mut seat = Seat::take(size);
                seat.open_ignored(&people[..count], 1);
                let button = seat.spot(" unignore ");
                seat.ignored(&people[..count - 1]);
                let has_moved = seat.spot(" unignore ") != button;
                moved |= has_moved;
                seat.click(button);
                seat.look();
                seat.click(button);
                // Only where the button stands as before it is the same one that is meant.
                let taken = if has_moved {
                    vec![]
                } else {
                    vec![people[1]; 2]
                };
                assert_eq!(seat.unignored(), taken, "{size:?}, {count}");
            }
        }
        assert!(moved);
    }

    /// Both come before the next drawing: the buttons on the screen are those of the list as it
    /// was before the filter.
    #[test]
    fn a_click_right_after_typing_in_the_filter_unignores_nobody_else() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_ignored(&["@ants:x.org", "@bees:x.org", "@cats:x.org"], 0);
            let button = seat.spots(" unignore ")[0];
            seat.press(KeyCode::Char('b'));
            seat.click(button);
            assert!(seat.unignored().is_empty(), "{size:?}");
            let button = seat.spots(" unignore ")[0];
            seat.click(button);
            assert_eq!(seat.unignored(), ["@bees:x.org"], "{size:?}");
        }
    }

    /// A page is as long as the list was high when it was drawn, and that has changed too.
    #[test]
    fn a_page_down_in_a_list_that_has_just_changed_unignores_nobody() {
        let all: Vec<String> = (10..60).map(|n| format!("@u{n}:x.org")).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let mut seat = Seat::take(SIZES[0]);
        seat.open_ignored(&all, 0);
        seat.ignored(&all[..49]);
        seat.press(KeyCode::PageDown);
        seat.press(KeyCode::Delete);
        assert!(seat.unignored().is_empty());
        seat.look();
        seat.clock.pass(GUARD);
        seat.press(KeyCode::PageDown);
        seat.press(KeyCode::Delete);
        assert_eq!(seat.unignored().len(), 1);
    }

    #[test]
    fn typing_in_the_filter_highlights_somebody_again() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_ignored(&[CAROL, DAVE, ERIN], 0);
        seat.ignored(&[DAVE, ERIN]);
        seat.look();
        seat.clock.pass(GUARD);
        seat.press(KeyCode::Char('n'));
        assert!(marked(&seat.look()));
        seat.press(KeyCode::Enter);
        assert_eq!(seat.unignored(), [ERIN]);
    }

    // ----- pinned messages ---------------------------------------------------------------

    fn pins(ids: &[&str]) -> Vec<PinnedMessage> {
        ids.iter()
            .map(|id| PinnedMessage {
                event_id: (*id).into(),
                sender: "bob".into(),
                sender_id: Some("@bob:example.org".into()),
                day: "Today".into(),
                date: None,
                time: "12:00".into(),
                snippet: format!("note {id}"),
                redacted: false,
                undecryptable: false,
                ignored: false,
            })
            .collect()
    }

    impl Seat {
        fn pinned(&mut self, ids: &[&str]) {
            self.app.on_matrix(MatrixEvent::PinnedList {
                room_id: ROOM.into(),
                items: pins(ids),
                error: None,
            });
        }

        /// The pinned messages are open, and the one at `row` is highlighted.
        fn open_pinned(&mut self, ids: &[&str], row: usize) {
            self.app.perform(Action::OpenPinned);
            self.pinned(ids);
            for _ in 0..row {
                self.press(KeyCode::Down);
            }
            self.look();
            self.clock.pass(GUARD);
            self.sent();
        }

        /// What was unpinned since the last call.
        fn unpinned(&mut self) -> Vec<String> {
            self.sent()
                .into_iter()
                .filter_map(|command| match command {
                    MatrixCmd::Pin {
                        event_id,
                        pinned: false,
                        ..
                    } => Some(event_id),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn no_other_message_is_unpinned_or_opened_when_the_highlighted_one_is_gone() {
        for size in SIZES {
            for drawn in [false, true] {
                for code in [KeyCode::Delete, KeyCode::Char('u')] {
                    let mut seat = Seat::take(size);
                    seat.open_pinned(&["$a", "$b", "$c"], 1);
                    seat.press(code);
                    assert_eq!(seat.unpinned(), ["$b"]);
                    seat.pinned(&["$a", "$c"]);
                    seat.glance(drawn);
                    seat.press(code);
                    seat.press(KeyCode::Enter);
                    let sent = seat.sent();
                    assert!(sent.is_empty(), "{size:?}, {drawn}, {code:?}: {sent:?}");
                    let text = seat.look();
                    assert!(text.contains("↑↓ choose another"), "{text}");
                    seat.press(KeyCode::Down);
                    seat.press(code);
                    assert_eq!(seat.unpinned(), ["$c"], "{size:?}, {drawn}, {code:?}");
                }
            }
        }
    }

    /// Three messages are unpinned one after the other, a tenth of a second for a key: they go
    /// at once, or later, when the user has gone on already.
    #[test]
    fn del_and_down_take_one_message_after_the_other_however_late_they_go() {
        for late in 0..5 {
            let mut seat = Seat::take(SIZES[0]);
            let mut listed = vec!["$a", "$b", "$c", "$d"];
            seat.open_pinned(&listed, 0);
            let mut going = Vec::new();
            for (n, key) in [
                KeyCode::Delete,
                KeyCode::Down,
                KeyCode::Delete,
                KeyCode::Down,
                KeyCode::Delete,
            ]
            .into_iter()
            .enumerate()
            {
                seat.press(key);
                going.extend(seat.unpinned().into_iter().map(|id| (n + late, id)));
                for (_, id) in going.iter().filter(|(when, _)| *when == n) {
                    listed.retain(|listed| listed != id);
                    seat.pinned(&listed);
                }
                seat.look();
                seat.clock.pass(Duration::from_millis(100));
            }
            let all: Vec<&str> = going.iter().map(|(_, id)| id.as_str()).collect();
            assert_eq!(all, ["$a", "$b", "$c"], "{late}: {}", seat.toast());
        }
    }

    #[test]
    fn a_click_on_unpin_means_no_other_message_when_the_list_has_just_changed() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_pinned(&["$a", "$b", "$c"], 2);
            let button = seat.spots(" unpin ")[0];
            seat.click(button);
            assert_eq!(seat.unpinned(), ["$a"], "{size:?}");
            seat.pinned(&["$b", "$c"]);
            seat.click(button);
            seat.look();
            seat.click(button);
            // The highlight has stayed with its message, which is not the one clicked on.
            seat.press(KeyCode::Delete);
            assert!(seat.unpinned().is_empty(), "{size:?}");
            seat.clock.pass(GUARD);
            seat.press(KeyCode::Delete);
            assert_eq!(seat.unpinned(), ["$c"], "{size:?}");
            seat.click(button);
            assert_eq!(seat.unpinned(), ["$b"], "{size:?}");
        }
    }

    /// The phone's keyboard can leave no line for the list.
    #[test]
    fn a_message_that_comes_while_the_window_is_too_low_for_the_list_is_not_unpinned() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_pinned(&["$a", "$b"], 1);
            let button = seat.spots(" unpin ")[0];
            seat.terminal.backend_mut().resize(size.0, 5);
            assert!(!seat.look().contains(" unpin "), "{size:?}");
            seat.pinned(&["$new", "$a", "$b"]);
            seat.look();
            seat.clock.pass(GUARD * 2);
            seat.terminal.backend_mut().resize(size.0, size.1);
            seat.look();
            seat.click(button);
            assert!(seat.unpinned().is_empty(), "{size:?}");
            seat.clock.pass(GUARD);
            seat.click(button);
            assert_eq!(seat.unpinned(), ["$new"], "{size:?}");
        }
    }

    /// End means the last one of the list the user saw, however long the list is now.
    #[test]
    fn end_and_home_mean_no_message_that_was_not_the_last_or_first() {
        for (highlighted, code) in [(0, KeyCode::End), (4, KeyCode::Home)] {
            let mut seat = Seat::take(SIZES[0]);
            seat.open_pinned(&["$a", "$b", "$c", "$d", "$e"], highlighted);
            // Two steps on from the first one is "$c", and so it is from the last one.
            seat.pinned(if highlighted == 0 {
                &["$a", "$c"]
            } else {
                &["$c", "$e"]
            });
            seat.press(code);
            seat.press(KeyCode::Delete);
            assert!(seat.unpinned().is_empty(), "{code:?}");
            seat.look();
            seat.clock.pass(GUARD);
            seat.press(KeyCode::Delete);
            assert_eq!(seat.unpinned(), ["$c"], "{code:?}");
        }
    }

    // ----- saved messages ----------------------------------------------------------------

    impl Seat {
        /// The saved messages are open, `ids` from the top, and the one at `row` is
        /// highlighted.
        fn open_saved(&mut self, ids: &[&str], row: usize) {
            for id in ids.iter().rev() {
                self.app
                    .bookmarks
                    .store
                    .add(SavedItem {
                        room_id: ROOM.into(),
                        event_id: (*id).into(),
                        thread: None,
                        saved_at: 5,
                        remind_at: None,
                        done: false,
                    })
                    .unwrap();
            }
            assert_eq!(self.saved(), ids);
            self.app.perform(Action::OpenSaved);
            for _ in 0..row {
                self.press(KeyCode::Down);
            }
            self.look();
            self.clock.pass(GUARD);
        }

        fn saved(&self) -> Vec<String> {
            let items = self.app.bookmarks.store.items();
            items.iter().map(|item| item.event_id.clone()).collect()
        }
    }

    /// Also with the key held down.
    #[test]
    fn del_takes_one_saved_message_off_the_list_and_not_the_next_one_too() {
        for size in SIZES {
            for drawn in [false, true] {
                let mut seat = Seat::take(size);
                seat.open_saved(&["$a", "$b", "$c"], 1);
                for _ in 0..3 {
                    seat.press(KeyCode::Delete);
                    seat.glance(drawn);
                }
                assert_eq!(seat.saved(), ["$a", "$c"], "{size:?}, {drawn}");
                seat.press(KeyCode::Enter);
                assert!(matches!(seat.app.modal, Some(Modal::Saved(_))));
                let text = seat.look();
                assert!(text.contains("↑↓ choose another"), "{text}");
                insta::assert_snapshot!(format!("saved_gone_{}", size.0), text);
                seat.press(KeyCode::Down);
                seat.press(KeyCode::Delete);
                assert_eq!(seat.saved(), ["$a"], "{size:?}, {drawn}");
            }
        }
    }

    #[test]
    fn the_popup_closes_and_the_key_bar_works_while_a_change_is_not_drawn_yet() {
        let mut seat = Seat::take(SIZES[1]);
        seat.open_info(asking(&[CAROL, DAVE]), InfoRow::KnockRequest(0));
        seat.details(asking(&[DAVE]));
        for hit in [
            None,
            Some(HitId::Backdrop),
            Some(HitId::PopupEscape),
            Some(HitId::KeyBar(crate::keybar::BarKey::Esc)),
        ] {
            assert!(!seat.app.is_in_unseen_list(hit), "{hit:?}");
        }
        let accept = Some(HitId::Do(Action::Manage(crate::manage::Click::KnockAccept)));
        assert!(seat.app.is_in_unseen_list(accept));
        seat.look();
        assert!(!seat.app.is_in_unseen_list(accept));
    }

    #[test]
    fn the_highlight_stays_with_its_saved_message_as_another_one_goes() {
        let mut seat = Seat::take(SIZES[0]);
        seat.open_saved(&["$a", "$b", "$c", "$d"], 2);
        let first = seat.spots(" remove ")[0];
        seat.click(first);
        assert_eq!(seat.saved(), ["$b", "$c", "$d"]);
        seat.press(KeyCode::Delete);
        assert_eq!(seat.saved(), ["$b", "$d"]);
    }

    /// At its end the list moves down as it gets shorter, and the one above comes under the
    /// mouse.
    #[test]
    fn a_second_click_on_remove_does_not_take_the_saved_message_above_either() {
        for size in SIZES {
            for drawn in [false, true] {
                let mut seat = Seat::take(size);
                let ids: Vec<String> = (0..30).map(|n| format!("${n}")).collect();
                let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                seat.open_saved(&ids, 29);
                // Of the marks, one below the other: the footer says it too.
                let marks = seat.spots(" remove ");
                let last = marks.iter().rfind(|spot| spot.0 == marks[0].0);
                let last = *last.unwrap();
                seat.click(last);
                seat.glance(drawn);
                seat.click(last);
                assert_eq!(seat.saved(), ids[..29], "{size:?}, drawn: {drawn}");
                seat.look();
                seat.clock.pass(GUARD);
                seat.click(last);
                assert_eq!(seat.saved(), ids[..28], "{size:?}, drawn: {drawn}");
            }
        }
    }

    /// The form does not say which message it is for.
    #[test]
    fn a_reminder_is_set_for_no_other_message_than_the_one_that_was_meant() {
        for size in SIZES {
            let mut seat = Seat::take(size);
            seat.open_saved(&["$a", "$b", "$c"], 2);
            let remind = seat.spots(" remind ")[0];
            let remove = seat.spots(" remove ")[0];
            let form = |seat: &Seat| match &seat.app.modal {
                Some(Modal::Saved(popup)) => match &popup.stage {
                    crate::saved::Stage::Remind(form) => Some(form.event_id.clone()),
                    crate::saved::Stage::List => None,
                },
                _ => panic!("the saved messages are not open"),
            };
            seat.click(remove);
            seat.look();
            assert_eq!(seat.saved(), ["$b", "$c"], "{size:?}");
            seat.click(remind);
            assert_eq!(form(&seat), None, "{size:?}");
            // Nor for the one that is highlighted instead.
            seat.press(KeyCode::Char('r'));
            assert_eq!(form(&seat), None, "{size:?}");
            seat.clock.pass(GUARD);
            seat.press(KeyCode::Char('r'));
            assert_eq!(form(&seat).as_deref(), Some("$c"), "{size:?}");
            seat.press(KeyCode::Esc);
            seat.look();
            seat.click(remind);
            assert_eq!(form(&seat).as_deref(), Some("$b"), "{size:?}");
        }
    }

    #[test]
    fn a_second_click_on_remove_does_not_take_the_next_saved_message() {
        for drawn in [false, true] {
            let mut seat = Seat::take(SIZES[0]);
            seat.open_saved(&["$a", "$b", "$c"], 2);
            let first = seat.spots(" remove ")[0];
            seat.click(first);
            seat.glance(drawn);
            seat.click(first);
            assert_eq!(seat.saved(), ["$b", "$c"], "drawn: {drawn}");
            seat.look();
            seat.clock.pass(GUARD);
            seat.click(first);
            assert_eq!(seat.saved(), ["$c"], "drawn: {drawn}");
        }
    }
}
