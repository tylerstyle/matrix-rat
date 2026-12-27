//! At most one thing is open on top of the rows of Room info and user info, and the keys are
//! for that one.

use super::*;
use crate::manage::{Confirm, InfoPopup, OnTop, RoomSetting};
use crate::matrix::{RoomHistory, RoomJoinRule, RoomSettingsPower};
use crate::ui::hit::InputTarget;

/// What can be opened from the rows of the two windows, and is answered there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Thing {
    /// The name, the topic or our own name while it is typed.
    Field(InfoRow),
    Page(RoomSetting),
    Reason,
    Roles,
    /// The list of roles while it asks whether they are to be an admin.
    Asks,
}

impl Thing {
    fn all(place: Place) -> Vec<Self> {
        let mut all = vec![Self::Reason, Self::Roles, Self::Asks];
        if place == Place::RoomInfo {
            all.extend([InfoRow::Name, InfoRow::Topic, InfoRow::OwnName].map(Self::Field));
            // (Whether the room is a chat is changed at once: nothing opens.)
            let pages = RoomSetting::ALL.into_iter();
            all.extend(
                pages
                    .filter(|it| *it != RoomSetting::Direct)
                    .map(Self::Page),
            );
        }
        all
    }

    /// What Enter sends once something is typed there, or another role is highlighted.
    fn sends(self) -> &'static str {
        match self {
            Self::Field(InfoRow::Name) => "the name",
            Self::Field(InfoRow::Topic) => "the topic",
            Self::Field(_) => "our name",
            Self::Reason => "a ban",
            Self::Roles => "a moderator",
            Self::Asks => "an admin",
            Self::Page(_) => "",
        }
    }
}

/// Of what was sent, that which each of the things sends that are open in a window.
fn came_of(sent: &[MatrixCmd]) -> String {
    let known = |sent: &MatrixCmd| {
        let MatrixCmd::Manage(sent) = sent else {
            return None;
        };
        #[expect(clippy::wildcard_enum_match_arm, reason = "the rest are the settings'")]
        match sent {
            ManageCmd::SetName { .. } => Some("the name"),
            ManageCmd::SetTopic { .. } => Some("the topic"),
            ManageCmd::SetOwnName { .. } => Some("our name"),
            ManageCmd::Ban { .. } => Some("a ban"),
            ManageCmd::SetRole { level: 100, .. } => Some("an admin"),
            ManageCmd::SetRole { level: 50, .. } => Some("a moderator"),
            ManageCmd::SetRole { .. } => Some("another role"),
            _ => None,
        }
    };
    let known: Vec<&str> = sent.iter().filter_map(known).collect();
    known.join(", ")
}

impl Seat {
    /// Bob highlighted, in a room where we may change everything.
    fn where_all_can_be_changed(place: Place) -> Self {
        let mut seat = Self::at(place, (100, 60), &bob(0));
        if place == Place::RoomInfo {
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(RoomDetails {
                    can_rename: true,
                    can_set_topic: true,
                    encrypted: Some(false),
                    join_rule: Some(RoomJoinRule::Invite),
                    history_visibility: Some(RoomHistory::Shared),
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
                    ..details(bob(0))
                })),
            }));
            let info = seat.info();
            info.demo_access();
            info.show_settings(true);
            info.select(InfoRow::Member(1));
            seat.draw();
        }
        seat
    }

    fn info(&mut self) -> &mut InfoPopup {
        match &mut self.app.modal {
            Some(Modal::RoomInfo(info)) => info,
            other => panic!("room info: {other:?}"),
        }
    }

    /// Opens it as a user does who has nothing else open.
    fn open_thing(&mut self, thing: Thing) {
        match (thing, &mut self.app.modal) {
            (Thing::Field(row), Some(Modal::RoomInfo(info))) => {
                info.select(row);
                self.key(KeyCode::Enter);
            }
            (Thing::Page(setting), Some(Modal::RoomInfo(info))) => {
                info.select(InfoRow::Setting(setting));
                self.key(KeyCode::Enter);
            }
            (Thing::Reason, Some(Modal::RoomInfo(_))) => {
                self.press(KeyCode::Char('b'), KeyModifiers::ALT);
            }
            (Thing::Reason, _) => {
                self.app
                    .activate_user_info_row(UserInfoRow::Action(UserAction::Ban));
                self.draw();
            }
            _ => self.open_roles(),
        }
        if thing == Thing::Asks {
            self.key(KeyCode::Up);
            self.key(KeyCode::Up);
            self.key(KeyCode::Enter);
            assert!(self.app.question().is_some(), "{}", self.text());
        }
        assert_eq!(self.on_top(), Some(thing), "{}", self.text());
        self.sent();
    }

    /// The button or the row that opens it is clicked, with the list scrolled as far as need be.
    /// Whether there is one that can be clicked.
    fn click_open(&mut self, thing: Thing) -> bool {
        let row = match thing {
            Thing::Field(row) => Some(row),
            Thing::Page(setting) => Some(InfoRow::Setting(setting)),
            Thing::Reason | Thing::Roles | Thing::Asks => None,
        };
        let target = match &self.app.modal {
            Some(Modal::RoomInfo(info)) => {
                let row = row.and_then(|row| info.rows().iter().position(|it| *it == row));
                HitId::Do(Action::Manage(match (thing, row) {
                    (_, Some(row)) => Click::Row(row),
                    (Thing::Reason, _) => Click::MemberBan,
                    _ => Click::MemberRole,
                }))
            }
            Some(Modal::UserInfo(popup)) => {
                let action = match thing {
                    Thing::Reason => UserAction::Ban,
                    _ => UserAction::Role,
                };
                let rows = popup.rows(&self.app.user_info_ctx(BOB));
                let action = UserInfoRow::Action(action);
                HitId::UserInfoRow(rows.iter().position(|it| *it == action).unwrap())
            }
            other => panic!("no window about a person: {other:?}"),
        };
        self.click_on(target)
    }

    /// Clicks on `target`, with the list scrolled as far as need be. Whether that can be done.
    fn click_on(&mut self, target: HitId) -> bool {
        self.wheel(-60);
        for _ in 0..60 {
            let hits = &self.app.hits;
            let can_be_clicked = |(at, _): &&(Rect, HitId)| hits.at(at.x, at.y) == Some(target);
            if let Some((at, _)) = hits.entries().iter().find(can_be_clicked) {
                let (column, row) = (at.x, at.y);
                self.click(column, row);
                return true;
            }
            self.wheel(1);
        }
        false
    }

    fn wheel(&mut self, lines: isize) {
        match &mut self.app.modal {
            Some(Modal::RoomInfo(info)) => info.scroll_by(lines),
            Some(Modal::UserInfo(_)) => self.app.scroll_user_info(lines),
            other => panic!("no window about a person: {other:?}"),
        }
        self.draw();
    }

    /// Something else is typed or highlighted there, and Enter pressed. What came of it.
    fn answer(&mut self, thing: Thing) -> String {
        self.sent();
        match thing {
            Thing::Field(_) | Thing::Reason => self.key(KeyCode::Char('x')),
            Thing::Roles => self.key(KeyCode::Up),
            Thing::Asks | Thing::Page(_) => {}
        }
        self.key(KeyCode::Enter);
        came_of(&self.sent())
    }
}

impl Seat {
    /// What is open on top of the rows.
    fn on_top(&self) -> Option<Thing> {
        let on_top = match &self.app.modal {
            Some(Modal::RoomInfo(info)) => &info.on_top,
            Some(Modal::UserInfo(popup)) => &popup.on_top,
            _ => return None,
        };
        match on_top {
            OnTop::Nothing => None,
            OnTop::Field(row, _) => Some(Thing::Field(*row)),
            OnTop::Reason(_) => Some(Thing::Reason),
            OnTop::Roles(_) if self.app.question().is_some() => Some(Thing::Asks),
            OnTop::Roles(_) => Some(Thing::Roles),
            OnTop::Page(_) => match &self.app.modal {
                Some(Modal::RoomInfo(info)) => match info.current() {
                    Some(InfoRow::Setting(setting)) => Some(Thing::Page(setting)),
                    other => panic!("the page of a setting at {other:?}"),
                },
                _ => panic!("a page of a setting in user info"),
            },
        }
    }
}

/// One thing at most is open on top of the rows of Room info and user info: what is opened by a
/// click closes what stood there, no key opens anything below, and Enter answers what is open
/// and nothing else.
#[test]
fn enter_answers_what_is_open_on_top_and_nothing_below_it() {
    let mut wrong = Vec::new();
    let (mut clicked, mut asked) = (0, 0);
    for place in PLACES {
        for first in Thing::all(place) {
            for second in Thing::all(place) {
                let mut seat = Seat::where_all_can_be_changed(place);
                seat.open_thing(first);
                // While something is typed at a row, the other rows wait.
                let waits = matches!(first, Thing::Field(_));
                // (Asked is only after a role was chosen; the click opens the list.)
                let by_click = match second {
                    Thing::Asks => false,
                    _ => seat.click_open(second),
                };
                let on_top = if by_click && !waits { second } else { first };
                clicked += usize::from(by_click && !waits);
                let open = seat.on_top();
                let what = format!("{place:?}: {first:?}, then a click on {second:?}");
                if open != Some(on_top) {
                    wrong.push(format!("{what}: open is {open:?}"));
                }
                let asks = seat.app.question().is_some();
                asked += usize::from(asks);
                if asks != (on_top == Thing::Asks) {
                    wrong.push(format!("{what}: asked in vain or not at all"));
                }
                let came = seat.answer(on_top);
                if came != on_top.sends() {
                    wrong.push(format!("{what}: Enter sends {came:?}"));
                }
            }
            for (key, second) in [('b', Thing::Reason), ('r', Thing::Roles)] {
                let mut seat = Seat::where_all_can_be_changed(place);
                seat.open_thing(first);
                seat.press(KeyCode::Char(key), KeyModifiers::ALT);
                let what = format!("{place:?}: {first:?}, then the key for {second:?}");
                let open = seat.on_top();
                if open != Some(first) {
                    wrong.push(format!("{what}: open is {open:?}"));
                }
                let came = seat.answer(first);
                if came != first.sends() {
                    wrong.push(format!("{what}: Enter sends {came:?}"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // From the reason, the list and the question everything else could be clicked: fourteen
    // things in Room info, two in user info. And the question stayed once in each.
    assert_eq!((clicked, asked), (3 * (14 + 2), 2));
}

/// Esc closes what is open on top (the list of roles with what it asks), and only then the
/// window.
#[test]
fn esc_closes_what_is_open_and_not_the_window_below() {
    for place in PLACES {
        for thing in Thing::all(place) {
            let mut seat = Seat::where_all_can_be_changed(place);
            seat.open_thing(thing);
            seat.key(KeyCode::Esc);
            assert_eq!(seat.on_top(), None, "{place:?}: {thing:?}");
            assert!(seat.app.modal.is_some(), "{place:?}: {thing:?}");
            seat.key(KeyCode::Esc);
            assert!(seat.app.modal.is_none(), "{place:?}: {thing:?}");
        }
    }
}

/// So does a click on a row that opens nothing: Enter is for that row then.
#[test]
fn a_click_on_another_row_closes_what_was_open_about_somebody() {
    for thing in [Thing::Reason, Thing::Roles, Thing::Asks] {
        let mut seat = Seat::where_all_can_be_changed(Place::RoomInfo);
        seat.open_thing(thing);
        let rows = seat.info().rows();
        let row = rows.iter().position(|it| *it == InfoRow::Favourite);
        let row = HitId::Do(Action::Manage(Click::Row(row.unwrap())));
        assert!(seat.click_on(row), "{thing:?}\n{}", seat.text());
        assert_eq!(seat.on_top(), None, "{thing:?}");
        assert!(seat.app.question().is_none(), "{thing:?}");
        seat.key(KeyCode::Enter);
        assert_eq!(came_of(&seat.sent()), "", "{thing:?}");
    }
}

/// Under a field or a page no step begins, whichever way it comes.
#[test]
fn no_step_on_a_person_begins_under_a_field_or_a_page() {
    for thing in Thing::all(Place::RoomInfo) {
        if !matches!(thing, Thing::Field(_) | Thing::Page(_)) {
            continue;
        }
        for step in [PersonStep::Remove, PersonStep::Ban, PersonStep::Role] {
            let mut seat = Seat::where_all_can_be_changed(Place::RoomInfo);
            seat.open_thing(thing);
            seat.info().select(InfoRow::Member(1));
            seat.app.person_pressed(step);
            seat.draw();
            let info = seat.info();
            let left = match matches!(thing, Thing::Field(_)) {
                true => info.on_top.field().is_some(),
                false => info.on_top.page().is_some(),
            };
            assert!(left, "{step:?} under {thing:?}\n{}", seat.text());
            assert!(seat.app.question().is_none(), "{step:?} under {thing:?}");
        }
        let mut seat = Seat::where_all_can_be_changed(Place::RoomInfo);
        seat.open_thing(thing);
        seat.info().select(InfoRow::Member(1));
        seat.app.perform(Action::Manage(Click::MemberChat));
        assert!(!seat.busy(), "a chat under {thing:?}");
        assert!(seat.info().on_top.is_open(), "a chat under {thing:?}");
    }
}

/// Nor is anything asked there about a row that nobody sees.
#[test]
fn a_question_about_a_row_does_not_stand_under_a_page() {
    let asks = |seat: &mut Seat| {
        assert!(!seat.app.row_pressed(Confirm::Remove(BOB.into())));
        seat.draw();
        seat.app.question().is_some()
    };
    let mut seat = Seat::where_all_can_be_changed(Place::RoomInfo);
    assert!(asks(&mut seat), "{}", seat.text());
    let pages = Thing::all(Place::RoomInfo).into_iter();
    let pages: Vec<Thing> = pages.filter(|it| matches!(it, Thing::Page(_))).collect();
    assert!(!pages.is_empty());
    for page in pages {
        let mut seat = Seat::where_all_can_be_changed(Place::RoomInfo);
        seat.open_thing(page);
        seat.info().select(InfoRow::Member(1));
        assert!(!asks(&mut seat), "{page:?}\n{}", seat.text());
    }
}

/// Whatever else begins in the window, or cannot be done now, closes what was open about
/// somebody: every button and every row there is clicked, with the connection and without.
/// (What is open refuses for itself, and stays with what was typed.)
#[test]
fn what_begins_or_is_refused_closes_what_was_open_about_somebody() {
    let of_what_is_open = |target: &HitId| {
        matches!(
            target,
            HitId::UserInfoBanSubmit
                | HitId::UserInfoRoleOption(_)
                | HitId::Do(Action::Manage(Click::Submit | Click::RoleOption(_)))
        )
    };
    let seat_with = |place, thing, live: bool| {
        let mut seat = Seat::where_all_can_be_changed(place);
        seat.open_thing(thing);
        seat.app.session_restarting = !live;
        seat.draw();
        seat
    };
    let mut wrong = Vec::new();
    let (mut begun, mut refused) = (Vec::new(), Vec::new());
    for place in PLACES {
        for thing in [Thing::Reason, Thing::Roles, Thing::Asks] {
            for live in [true, false] {
                let mut targets: Vec<HitId> = Vec::new();
                let mut seat = seat_with(place, thing, live);
                for lines in [-60, 60] {
                    seat.wheel(lines);
                    let hits = &seat.app.hits;
                    let seen = hits
                        .entries()
                        .iter()
                        .filter_map(|(at, _)| hits.at(at.x, at.y));
                    let new = seen.filter(|it| !of_what_is_open(it));
                    targets.extend(new.collect::<Vec<_>>());
                }
                targets.sort_by_key(|it| format!("{it:?}"));
                targets.dedup();
                for target in targets {
                    let mut seat = seat_with(place, thing, live);
                    if !seat.click_on(target) {
                        continue;
                    }
                    // (What leads to another window leaves nothing open here.)
                    if !matches!(
                        seat.app.modal,
                        Some(Modal::RoomInfo(_) | Modal::UserInfo(_))
                    ) {
                        continue;
                    }
                    let what = format!("{place:?}, {thing:?}, live: {live}: {target:?}");
                    let begins = seat.busy() || !seat.sent().is_empty();
                    let refuses = seat.error().is_some();
                    if (begins || refuses) && seat.on_top().is_some() {
                        wrong.push(what);
                    }
                    if begins {
                        begun.push((place, target));
                    }
                    if refuses {
                        refused.push((place, target));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    let chat = (
        Place::RoomInfo,
        HitId::Do(Action::Manage(Click::MemberChat)),
    );
    assert!(begun.contains(&chat), "{begun:?}");
    assert!(refused.contains(&chat), "{refused:?}");
    for place in PLACES {
        assert!(begun.iter().any(|it| it.0 == place), "{begun:?}");
        assert!(refused.iter().any(|it| it.0 == place), "{refused:?}");
    }
}

/// Whoever taps the filter goes on to look for somebody: what stood on top closes, and what is
/// typed then is typed there. Under a field or a page nothing can be tapped.
#[test]
fn a_tap_on_the_filter_closes_what_was_open_about_somebody() {
    for thing in Thing::all(Place::RoomInfo) {
        let mut seat = Seat::where_all_can_be_changed(Place::RoomInfo);
        seat.open_thing(thing);
        let tapped = seat.click_on(HitId::Input(InputTarget::InfoFilter));
        let about_somebody = matches!(thing, Thing::Reason | Thing::Roles | Thing::Asks);
        assert_eq!(tapped, about_somebody, "{thing:?}");
        if !tapped {
            continue;
        }
        assert_eq!(seat.on_top(), None, "{thing:?}");
        assert!(seat.app.question().is_none(), "{thing:?}");
        seat.key(KeyCode::Char('b'));
        assert_eq!(seat.info().filter.as_str(), "b", "{thing:?}");
        assert_eq!(came_of(&seat.sent()), "", "{thing:?}");
    }
}
