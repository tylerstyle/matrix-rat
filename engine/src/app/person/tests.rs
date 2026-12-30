//! What Room info and user info know of a person in a room, and what they do with it: the
//! same in both, whichever way the person was found.

use std::collections::HashMap;
use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::App;
use crate::action::Action;
use crate::config::Config;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::manage::{Click, InfoRow, PERMISSIONS_NOT_YET, RoleChooser};
use crate::matrix::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole, Membership,
    RoomCategory, RoomDetails, RoomKnockRequest, RoomMember, RoomSummary, SpaceChild, SpaceDetails,
    UserProfile,
};
use crate::modal::Modal;
use crate::model::{ItemRef, Message, MsgKind, RoomKind, RoomPower};
use crate::people::{UserAction, UserInfoCtx, UserInfoPopup, UserInfoRow};
use crate::person::{Own, PersonStep};
use crate::ui;
use crate::ui::hit::HitId;

mod on_top;
mod roles;

const ROOM: &str = "!rats:example.org";
const ME: &str = "@alice:example.org";
const BOB: &str = "@bob:example.org";

/// Where something is done to a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    RoomInfo,
    UserInfo,
}

const PLACES: [Place; 2] = [Place::RoomInfo, Place::UserInfo];

struct Seat {
    app: App,
    terminal: Terminal<TestBackend>,
    commands: UnboundedReceiver<MatrixCmd>,
}

/// Bob, whom an admin may do anything to.
fn bob(power_level: i64) -> RoomMember {
    RoomMember {
        user_id: BOB.into(),
        name: "Bob".into(),
        role: match power_level {
            100.. => MemberRole::Admin,
            50.. => MemberRole::Moderator,
            _ => MemberRole::User,
        },
        power_level,
        removable: true,
        bannable: true,
        role_editable: true,
        ..RoomMember::default()
    }
}

fn me() -> RoomMember {
    RoomMember {
        user_id: ME.into(),
        name: "alice".into(),
        role: MemberRole::Admin,
        power_level: 100,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    }
}

/// The room with us, an admin, and `member` in it.
fn details(member: RoomMember) -> RoomDetails {
    let mut members = vec![member];
    if !members[0].own {
        members.insert(0, me());
    }
    RoomDetails {
        name: "Rats".into(),
        joined: members.len() as u64,
        own_power_level: 100,
        admin_count: 1,
        members,
        ..RoomDetails::default()
    }
}

/// The worker has signed in, and tells of one room.
fn sign_in(app: &mut App) {
    app.on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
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
}

impl Seat {
    /// The app with an account and one room, at a window of this size.
    fn new((width, height): (u16, u16)) -> Self {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
        sign_in(&mut app);
        let terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut seat = Self {
            app,
            terminal,
            commands,
        };
        seat.draw();
        seat
    }

    /// `member` highlighted in Room info, or in a window of their own that a message led to.
    fn at(place: Place, size: (u16, u16), member: &RoomMember) -> Self {
        let mut seat = Self::new(size);
        seat.open(place, member);
        seat
    }

    fn open(&mut self, place: Place, member: &RoomMember) {
        match place {
            Place::RoomInfo => self.open_room_info(member),
            Place::UserInfo => {
                self.open_user_info(&member.user_id);
                self.profile(member);
            }
        }
        self.sent();
    }

    fn open_room_info(&mut self, member: &RoomMember) {
        self.app.open_info(Some(0), None);
        self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details(member.clone()))),
        }));
        let Some(Modal::RoomInfo(info)) = &mut self.app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Member(usize::from(!member.own)));
        self.draw();
    }

    fn open_user_info(&mut self, user_id: &str) {
        let name = Some("Bob".into());
        self.app
            .open_user_info(user_id.into(), Some(ROOM.into()), name);
        self.draw();
    }

    /// The worker's answer about the person of the open window, who is in the room.
    fn profile(&mut self, member: &RoomMember) {
        self.looked_up(member, Membership::Member(member.clone()));
    }

    /// The worker's answer about them: what they are in the room, if it knows.
    fn looked_up(&mut self, member: &RoomMember, room_member: Membership) {
        self.looked_up_with(member, room_member, false);
    }

    fn looked_up_with(
        &mut self,
        member: &RoomMember,
        room_member: Membership,
        permissions_pending: bool,
    ) {
        let request = match self.sent().pop() {
            Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
            other => panic!("nothing was asked about them: {other:?}"),
        };
        self.app.on_matrix(MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id: member.user_id.clone(),
                display_name: Some(member.name.clone()),
                room_member,
                permissions_pending,
                room_name: Some("Rats".into()),
                own_power_level: 100,
                admin_count: 1,
                own: member.own,
                ..UserProfile::default()
            })),
        });
        self.draw();
    }

    /// `member` highlighted, where we are what `own` says.
    fn as_we_are(place: Place, size: (u16, u16), member: &RoomMember, own: Own) -> Self {
        let mut seat = Self::at(place, size, member);
        seat.we_are(member, own);
        seat
    }

    /// The worker says the same of `member`, and of us what `own` says.
    fn we_are(&mut self, member: &RoomMember, own: Own) {
        let event = match &self.app.modal {
            Some(Modal::RoomInfo(_)) => MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(RoomDetails {
                    own_is_creator: own.creator,
                    own_power_level: own.level,
                    admin_count: own.admins,
                    ..details(member.clone())
                })),
            }),
            Some(Modal::UserInfo(_)) => {
                let user_id = member.user_id.clone();
                self.app.ask_user_info_again(user_id, Some(ROOM.into()));
                let request = match self.sent().pop() {
                    Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
                    other => panic!("nothing was asked about them: {other:?}"),
                };
                MatrixEvent::UserProfile {
                    request,
                    result: Ok(Box::new(UserProfile {
                        user_id: member.user_id.clone(),
                        display_name: Some(member.name.clone()),
                        room_member: Membership::Member(member.clone()),
                        room_name: Some("Rats".into()),
                        own_is_creator: own.creator,
                        own_power_level: own.level,
                        admin_count: own.admins,
                        own: member.own,
                        ..UserProfile::default()
                    })),
                }
            }
            other => panic!("no window about a person: {other:?}"),
        };
        self.app.on_matrix(event);
        self.draw();
        self.sent();
    }

    fn open_roles(&mut self) {
        match &self.app.modal {
            Some(Modal::RoomInfo(_)) => self.press(KeyCode::Char('r'), KeyModifiers::ALT),
            Some(Modal::UserInfo(_)) => {
                let row = UserInfoRow::Action(UserAction::Role);
                // (As an event of the user's does it.)
                self.app.rows_before_input();
                self.app.activate_user_info_row(row);
                self.app.rows_after_input();
                self.draw();
            }
            other => panic!("no window about a person: {other:?}"),
        }
        assert!(self.roles().is_some(), "{}", self.text());
    }

    fn roles(&self) -> Option<&RoleChooser> {
        match &self.app.modal {
            Some(Modal::RoomInfo(info)) => info.on_top.roles(),
            Some(Modal::UserInfo(popup)) => popup.on_top.roles(),
            _ => None,
        }
    }

    fn error(&self) -> Option<&str> {
        match &self.app.modal {
            Some(Modal::RoomInfo(info)) => info.error.as_deref(),
            Some(Modal::UserInfo(popup)) => popup.error.as_deref(),
            _ => None,
        }
    }

    fn press(&mut self, code: KeyCode, mods: KeyModifiers) {
        self.app.after_a_pause();
        self.app
            .on_event(InputEvent::Key(KeyEvent::new(code, mods)));
        self.draw();
    }

    fn key(&mut self, code: KeyCode) {
        self.press(code, KeyModifiers::NONE);
    }

    fn tap(&mut self, words: &str) {
        let text = self.text();
        let found = text.lines().enumerate().find_map(|(row, line)| {
            let byte = line.find(words)?;
            // (The screen's lines stand in quotes.)
            Some((crate::text::width(&line[..byte]) as u16, row as u16))
        });
        let (column, row) = found.unwrap_or_else(|| panic!("{words:?} is not on screen:\n{text}"));
        self.click(column, row);
    }

    fn click(&mut self, column: u16, row: u16) {
        self.app.clicks_apart();
        self.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        self.draw();
    }

    fn draw(&mut self) {
        let app = &mut self.app;
        self.terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    }

    fn text(&self) -> String {
        format!("{}", self.terminal.backend())
    }

    /// What was sent since the last look.
    fn sent(&mut self) -> Vec<MatrixCmd> {
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }
}

/// Terminals and phones, two of them too low for the whole list.
const SIZES: [(u16, u16); 5] = [(100, 30), (80, 24), (41, 23), (41, 12), (100, 10)];

/// Whoever opens the list of roles for somebody whose level is none of the usual ones finds
/// that level highlighted, and gives them none by pressing Enter or tapping it.
#[test]
fn the_list_of_roles_opens_at_the_level_they_have() {
    for (place, size) in PLACES.iter().flat_map(|p| SIZES.map(|size| (*p, size))) {
        for level in [75, 10, -5] {
            let custom = format!("Custom ({level}) (current)");
            for tapped in [false, true] {
                let mut seat = Seat::at(place, size, &bob(level));
                seat.open_roles();
                let text = seat.text();
                assert!(text.contains(&format!("▸ {custom}")), "{size:?}\n{text}");
                match tapped {
                    true => seat.tap(&custom),
                    false => seat.key(KeyCode::Enter),
                }
                let sent = seat.sent();
                assert!(sent.is_empty(), "{place:?} {size:?} {level}: {sent:?}");
                assert!(seat.roles().is_none(), "{place:?} {size:?} {level}");
                assert_eq!(seat.error(), None, "{place:?} {size:?} {level}");
            }
        }
    }
}

/// The others stand around it by their level, and are one key or tap away.
#[test]
fn a_level_of_its_own_stands_among_the_roles_by_its_height() {
    for place in PLACES {
        for (code, expected) in [(KeyCode::Up, 100), (KeyCode::Down, 50)] {
            let mut seat = Seat::at(place, (80, 24), &bob(75));
            seat.open_roles();
            seat.key(code);
            seat.key(KeyCode::Enter);
            // (An admin is made with a second press.)
            if expected == 100 {
                assert!(seat.sent().is_empty(), "{place:?}");
                seat.key(KeyCode::Enter);
            }
            let sent = seat.sent();
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::SetRole { level, .. })] if *level == expected
                ),
                "{place:?} {code:?}: {sent:?}"
            );
        }
        // The usual ones are listed once.
        let mut seat = Seat::at(place, (80, 24), &bob(50));
        seat.open_roles();
        let text = seat.text();
        assert!(text.contains("▸ Moderator (50) (current)"), "{text}");
        assert!(!text.contains("Custom"), "{text}");
    }
}

/// Where the open window is.
fn window(seat: &Seat) -> Rect {
    let last_row = seat.app.hits.last_rect_of(HitId::PopupEscape).unwrap();
    // (The key bar has such a target, too.)
    let is_window = |(at, target): &&(Rect, HitId)| {
        *target == HitId::Overlay && at.bottom() == last_row.bottom()
    };
    seat.app.hits.entries().iter().find(is_window).unwrap().0
}

/// What the row `y` of the screen says between the edges of the open window.
fn window_row(seat: &Seat, y: u16) -> String {
    let (screen, at) = (seat.terminal.backend().buffer(), window(seat));
    let columns = at.x + 1..at.right() - 1;
    columns.map(|x| screen[(x, y)].symbol()).collect()
}

/// The words inside the open window, whatever rows they stand in.
fn words_in_window(seat: &Seat) -> String {
    let at = window(seat);
    let rows: Vec<String> = (at.y + 1..at.bottom() - 1)
        .map(|y| window_row(seat, y))
        .collect();
    let rows = rows.join(" ");
    let words: Vec<&str> = rows.split_whitespace().collect();
    words.join(" ")
}

/// The title of the open window.
fn title(seat: &Seat) -> String {
    let row = window_row(seat, window(seat).y);
    row.trim_end_matches('─').trim().to_owned()
}

/// Before somebody becomes an admin, or gets a role that we could not take back, it is asked
/// once more: with the key and with a tap, in both windows, on phones as in terminals, and
/// with words that are true. Nothing moves away from under the second tap.
#[test]
fn it_is_asked_before_somebody_becomes_an_admin_or_as_high_as_we_are() {
    const ADMIN: &str = "again to make them an admin.";
    const MODERATOR: &str = "again to make them a moderator.";
    const DEFAULT: &str = "again to give them this role.";
    const FOR_GOOD: &str = "You cannot take this back.";
    let creator = |level| Own {
        creator: true,
        level,
        admins: 1,
    };
    let of_level = |level| Own {
        creator: false,
        level,
        admins: 1,
    };
    for (own, now, role, asks) in [
        // An admin can lower a moderator again, but no other admin.
        (of_level(100), 0, 50, None),
        (of_level(100), 50, 0, None),
        (of_level(100), 0, 100, Some((ADMIN, true))),
        (of_level(150), 0, 100, Some((ADMIN, false))),
        (of_level(150), 125, 100, Some((ADMIN, false))),
        (of_level(150), 125, 50, None),
        (of_level(50), 0, 50, Some((MODERATOR, true))),
        (of_level(75), 0, 50, None),
        (of_level(0), -5, 0, Some((DEFAULT, true))),
        // The creator of a room stands above everybody.
        (creator(i64::MAX), 0, 100, Some((ADMIN, false))),
        (creator(i64::MAX), 0, 50, None),
        (creator(i64::MAX), 100, 50, None),
    ] {
        for (place, tapped) in PLACES.iter().flat_map(|p| [false, true].map(|t| (*p, t))) {
            for size in [(100, 30), (80, 24), (36, 23), (41, 12), (100, 10)] {
                let what = format!("{own:?} {now} -> {role}, {place:?} {size:?} {tapped}");
                let mut seat = Seat::as_we_are(place, size, &bob(now), own);
                seat.app.set_key_bar(tapped);
                seat.draw();
                seat.open_roles();
                let options = &seat.roles().unwrap().options;
                let at = options.iter().position(|it| it.0 == role).unwrap();
                let words = format!("{} ({role})", options[at].1);
                let choose = |seat: &mut Seat| match tapped {
                    true => seat.tap(&words),
                    false => seat.key(KeyCode::Enter),
                };
                // (In a low window only the chosen one is on the screen.)
                if !tapped || !seat.text().contains(&words) {
                    let chosen = seat.roles().unwrap().selected;
                    let code = if at < chosen {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    };
                    for _ in 0..at.abs_diff(chosen) {
                        seat.key(code);
                    }
                }
                let line = |seat: &Seat| {
                    let text = seat.text();
                    text.lines().position(|line| line.contains(&words))
                };
                let before = line(&seat);
                choose(&mut seat);
                if let Some((question, for_good)) = asks {
                    let sent = seat.sent();
                    assert!(sent.is_empty(), "{what}: {sent:?}");
                    let text = words_in_window(&seat);
                    let key = if tapped { "Tap" } else { "Press Enter" };
                    let question = format!("{key} {question}");
                    assert!(text.contains(&question), "{what}\n{}", seat.text());
                    assert_eq!(text.contains(FOR_GOOD), for_good, "{what}\n{}", seat.text());
                    // No row of the list behind is under it: neither its words nor its target.
                    if for_good {
                        assert!(
                            text.contains(&format!("{question} {FOR_GOOD}")),
                            "{what}: {text}"
                        );
                    }
                    for (row, line) in seat.text().lines().enumerate() {
                        if ["again to", "back."].iter().any(|part| line.contains(part)) {
                            let at = |column| seat.app.hits.at_rect(column, row as u16);
                            let behind = (0..size.0).filter_map(at).find(|it| it.0.height == 1);
                            assert_eq!(behind, None, "{what}\n{}", seat.text());
                        }
                    }
                    // Whom it is about can be read wherever it is asked.
                    let title = title(&seat);
                    assert!(title.contains("Bob (@bob:"), "{what}\n{}", seat.text());
                    assert_eq!(line(&seat), before, "{what}\n{}", seat.text());
                    choose(&mut seat);
                }
                let sent = seat.sent();
                let level = match sent.as_slice() {
                    [MatrixCmd::Manage(ManageCmd::SetRole { level, user_id, .. })]
                        if user_id == BOB =>
                    {
                        *level
                    }
                    _ => panic!("{what}: {sent:?}\n{}", seat.text()),
                };
                assert_eq!(level, role, "{what}");
            }
        }
    }
}

/// Whoever is to get a role, to be removed, banned or not let in is named in the title while that
/// is asked or the reason is typed, with the beginning of their ID: also where two go by one name, where a
/// name is very long, and where the window has room for little else. Then the title is as it was.
#[test]
fn whoever_something_is_about_to_be_done_to_is_named_in_the_title() {
    let sizes = SIZES.into_iter().chain([(36, 23), (24, 12), (22, 9)]);
    let names = [
        ("Bob", "Bob"),
        ("Alice", "Alice"),
        ("Bartholomew of the seven long rivers and more", "Bartholom"),
        ("Bob\u{202e}\nof the rats", "Bob of the"),
        ("", "@bob:"),
    ];
    for (place, size) in PLACES
        .into_iter()
        .flat_map(|place| sizes.clone().map(move |size| (place, size)))
    {
        let steps = [
            (PersonStep::Role, Some(UserAction::Role)),
            (PersonStep::Remove, Some(UserAction::Kick)),
            (PersonStep::Ban, Some(UserAction::Ban)),
            (PersonStep::Decline, None),
            (PersonStep::BanKnock, None),
        ];
        for ((name, start), (step, action)) in names
            .into_iter()
            .flat_map(|name| steps.map(|step| (name, step)))
        {
            let what = format!("{name:?} {step:?} {place:?} {size:?}");
            let mut member = bob(0);
            member.name = name.into();
            let mut seat = Seat::at(place, size, &member);
            if action.is_none() {
                if place == Place::UserInfo {
                    continue;
                }
                seat.asks_to_join(&member);
            }
            let quiet = title(&seat);
            assert!(
                ["Room info", "User info"].contains(&&*quiet),
                "{what}: {quiet}"
            );
            match (place, action) {
                (Place::UserInfo, Some(action)) => seat.choose(action),
                _ => {
                    seat.app.person_pressed(step);
                    seat.draw();
                }
            }
            if step == PersonStep::Role {
                assert_eq!(title(&seat), quiet, "{what}");
                seat.key(KeyCode::Up);
                seat.key(KeyCode::Up);
                seat.key(KeyCode::Enter);
            }
            let asks = ui::question_words(&seat.app).is_some();
            // (The lowest window has no room for the question about a role.)
            if !matches!(step, PersonStep::Ban | PersonStep::BanKnock) && !asks {
                assert!(size.0 < 36, "{what}\n{}", seat.text());
                assert!(seat.sent().is_empty(), "{what}");
                continue;
            }
            let named = title(&seat);
            // (User info was opened with a name.)
            let start = match (name, place) {
                ("", Place::UserInfo) => "Bob",
                _ => start,
            };
            assert!(named.contains(start), "{what}: {named}\n{}", seat.text());
            if size.0 >= 36 {
                assert!(named.contains("@bob:"), "{what}: {named}\n{}", seat.text());
            }
            seat.key(KeyCode::Esc);
            assert_eq!(title(&seat), quiet, "{what}");
        }
    }
}

/// The question takes rows from the list behind, which then may go on where it ended before, and
/// say so in the hint. The roles stay where they are.
#[test]
fn the_roles_stay_where_they_are_wherever_the_list_behind_them_ends() {
    let mut moved = Vec::new();
    let mut asked = 0;
    for others in 0..3 {
        for (width, height) in (40..=50).flat_map(|w| (26..=34).map(move |h| (w, h))) {
            let mut seat = Seat::at(Place::RoomInfo, (width, height), &bob(0));
            let mut details = details(bob(0));
            for n in 0..others {
                details.members.push(RoomMember {
                    user_id: format!("@carol{n}:example.org"),
                    name: format!("Carol {n}"),
                    ..bob(0)
                });
            }
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            }));
            seat.draw();
            seat.open_roles();
            seat.key(KeyCode::Up);
            seat.key(KeyCode::Up);
            let line = |seat: &Seat| {
                let text = seat.text();
                text.lines().position(|line| line.contains("▸ Admin (100)"))
            };
            let before = line(&seat);
            seat.key(KeyCode::Enter);
            if ui::question_words(&seat.app).is_some() {
                asked += 1;
                if line(&seat) != before {
                    moved.push((others, width, height));
                }
            }
        }
    }
    assert_eq!(moved, [], "of {asked}");
    assert!(asked > 0);
}

/// It is asked about one role: whoever looks at another one is asked anew. What the question
/// says of taking it back holds as long as it stands there.
#[test]
fn the_question_before_a_role_is_about_that_role_and_true() {
    let own = |level| Own {
        creator: false,
        level,
        admins: 1,
    };
    for place in PLACES {
        let mut seat = Seat::as_we_are(place, (80, 24), &bob(50), own(100));
        seat.open_roles();
        seat.key(KeyCode::Up);
        seat.key(KeyCode::Enter);
        assert!(ui::question_words(&seat.app).is_some(), "{place:?}");
        for code in [KeyCode::Down, KeyCode::Up] {
            seat.key(code);
            assert_eq!(ui::question_words(&seat.app), None, "{place:?} {code:?}");
        }
        seat.key(KeyCode::Enter);
        assert!(seat.sent().is_empty(), "{place:?}");
        let asked = ui::question_words(&seat.app);
        assert!(asked.is_some(), "{place:?}");
        // The same news again: it stays. We have come to stand higher: that is another question.
        for (level, stays) in [(100, true), (150, false)] {
            seat.we_are(&bob(50), own(level));
            let asks = ui::question_words(&seat.app);
            assert_eq!(asks, asked.clone().filter(|_| stays), "{place:?} {level}");
        }
        seat.key(KeyCode::Enter);
        assert!(seat.sent().is_empty(), "{place:?}");
        let again = ui::question_words(&seat.app);
        assert!(again.is_some() && again != asked, "{place:?} {again:?}");
        // Esc takes it back with the list, and nothing was sent.
        seat.key(KeyCode::Esc);
        assert!(seat.roles().is_none(), "{place:?}");
        assert_eq!(ui::question_words(&seat.app), None, "{place:?}");
        assert!(seat.sent().is_empty(), "{place:?}");
        // The role they have is no change.
        seat.open_roles();
        seat.key(KeyCode::Enter);
        assert!(seat.roles().is_none(), "{place:?}");
        assert!(seat.sent().is_empty(), "{place:?}");
    }
}

/// The list behind the reason for a ban or the list of roles can have one row left: it shows
/// the one that is highlighted.
#[test]
fn whoever_is_highlighted_stays_in_sight_where_the_list_has_one_row() {
    for (place, row) in [
        (Place::RoomInfo, "› Bob"),
        (Place::UserInfo, "› Change role…"),
    ] {
        for size in [(100, 10), (100, 9), (41, 9)] {
            let mut seat = Seat::at(place, size, &bob(0));
            if place == Place::UserInfo {
                seat.choose(UserAction::Role);
            } else {
                seat.open_roles();
            }
            for code in [None, Some(KeyCode::Up), Some(KeyCode::Down)] {
                if let Some(code) = code {
                    seat.key(code);
                }
                let text = seat.text();
                assert!(seat.roles().is_some(), "{place:?} {size:?}\n{text}");
                assert!(text.contains(row), "{place:?} {size:?} {code:?}\n{text}");
            }
        }
    }
}

/// Whether the room is left without an admin goes by the level that is chosen: from 150 to
/// 100 it is not, and from there to a moderator's it is.
#[test]
fn the_last_admin_is_asked_only_before_there_is_none() {
    for (place, level) in PLACES
        .iter()
        .flat_map(|p| [150, 100].map(|level| (*p, level)))
    {
        let own = RoomMember {
            power_level: level,
            ..me()
        };
        for downs in 1..=2 {
            let mut seat = Seat::at(place, (80, 24), &own);
            seat.open_roles();
            for _ in 0..downs {
                seat.key(KeyCode::Down);
            }
            let chosen = seat.roles().and_then(RoleChooser::chosen).unwrap().0;
            seat.key(KeyCode::Enter);
            let asks = chosen < 100;
            assert_eq!(
                seat.sent().is_empty(),
                asks,
                "{place:?} {level} -> {chosen}"
            );
            assert_eq!(seat.text().contains("Last admin!"), asks, "{}", seat.text());
            if asks {
                seat.key(KeyCode::Enter);
                assert_eq!(seat.sent().len(), 1, "{place:?} {level} -> {chosen}");
            }
        }
    }
}

impl Place {
    /// The steps on a person that are offered here.
    fn steps(self) -> &'static [Change] {
        match self {
            Self::RoomInfo => &[
                Change::Kick,
                Change::Ban,
                Change::Unban,
                Change::SetRole,
                Change::DeclineKnock,
                Change::BanKnock,
            ],
            Self::UserInfo => &[Change::Kick, Change::Ban, Change::Unban, Change::SetRole],
        }
    }
}

impl Seat {
    /// The window waits for the answer to `change`, done to Bob with its keys. With the number
    /// of the request.
    fn waiting(place: Place, change: Change) -> (Self, u64) {
        let mut member = bob(0);
        if change == Change::Unban {
            member.banned = true;
            member.unbannable = true;
            (member.removable, member.bannable) = (false, false);
        }
        let mut seat = Self::at(place, (80, 24), &member);
        if matches!(change, Change::DeclineKnock | Change::BanKnock) {
            seat.asks_to_join(&member);
        }
        match (place, change) {
            (_, Change::SetRole) => {
                seat.open_roles();
                seat.key(KeyCode::Up);
                seat.key(KeyCode::Enter);
            }
            (Place::RoomInfo, Change::Ban | Change::BanKnock) => {
                seat.press(KeyCode::Char('b'), KeyModifiers::ALT);
                seat.key(KeyCode::Enter);
            }
            (Place::RoomInfo, _) | (Place::UserInfo, Change::Kick) => seat.remove(place),
            (Place::UserInfo, Change::Ban) => {
                seat.choose(UserAction::Ban);
                seat.key(KeyCode::Enter);
            }
            (Place::UserInfo, Change::Unban) => {
                seat.choose(UserAction::Unban);
                seat.key(KeyCode::Enter);
            }
            (Place::UserInfo, _) => unreachable!("not offered there"),
        }
        assert!(seat.busy(), "{place:?} {change:?}\n{}", seat.text());
        let request = seat.request();
        (seat, request)
    }

    /// `member` is not in the room but asks to join, which is highlighted in Room info.
    fn asks_to_join(&mut self, member: &RoomMember) {
        let mut details = details(member.clone());
        details.members.pop();
        details.knock_requests = vec![RoomKnockRequest {
            user_id: member.user_id.clone(),
            name: member.name.clone(),
            acceptable: true,
            declinable: true,
            bannable: true,
            ..RoomKnockRequest::default()
        }];
        self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        }));
        if let Some(Modal::RoomInfo(info)) = &mut self.app.modal {
            info.select(InfoRow::KnockRequest(0));
        }
        self.draw();
    }

    /// The number of the step on Bob that was just sent.
    fn request(&mut self) -> u64 {
        match self.sent().as_slice() {
            [
                MatrixCmd::Manage(
                    ManageCmd::Kick {
                        request, user_id, ..
                    }
                    | ManageCmd::Ban {
                        request, user_id, ..
                    }
                    | ManageCmd::Unban {
                        request, user_id, ..
                    }
                    | ManageCmd::SetRole {
                        request, user_id, ..
                    }
                    | ManageCmd::DeclineKnock {
                        request, user_id, ..
                    }
                    | ManageCmd::BanKnock {
                        request, user_id, ..
                    },
                ),
            ] if user_id == BOB => *request,
            other => panic!("not one step on Bob: {other:?}"),
        }
    }

    /// Chooses a row of user info with Enter.
    fn choose(&mut self, action: UserAction) {
        let ctx = self.app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &mut self.app.modal else {
            panic!("user info");
        };
        let row = popup
            .rows(&ctx)
            .iter()
            .position(|row| *row == UserInfoRow::Action(action))
            .expect("the step is offered");
        popup.select(row, &ctx);
        self.draw();
        self.key(KeyCode::Enter);
    }

    /// Removes Bob, or declines his request to join: asked, and answered yes.
    fn remove(&mut self, place: Place) {
        match place {
            Place::RoomInfo => {
                self.key(KeyCode::Delete);
                self.key(KeyCode::Delete);
            }
            Place::UserInfo => {
                self.choose(UserAction::Kick);
                self.key(KeyCode::Enter);
            }
        }
    }

    fn busy(&self) -> bool {
        match &self.app.modal {
            Some(Modal::RoomInfo(info)) => info.busy.is_some(),
            Some(Modal::UserInfo(popup)) => popup.busy.is_some(),
            other => panic!("no window about a person: {other:?}"),
        }
    }

    fn done(&mut self, request: u64, change: Change, result: Result<(), String>) {
        self.app
            .on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
                request,
                room_id: ROOM.into(),
                change,
                result,
            }));
        self.draw();
    }
}

/// `/kick` in the chat and Remove in a window can both be under way in one room: the window
/// takes the answer to its own step, and the other one is told in passing.
#[test]
fn a_window_waits_for_the_answer_to_its_own_step() {
    for place in PLACES {
        for &change in place.steps() {
            for result in [Ok(()), Err("Could not do it: not allowed".to_owned())] {
                let what = format!("{place:?} {change:?} {result:?}");
                let (mut seat, request) = Seat::waiting(place, change);
                seat.app.toast = None;
                seat.done(request + 1, change, result.clone());
                assert!(seat.busy(), "{what}");
                assert_eq!(seat.error(), None, "{what}");
                assert!(seat.app.toast.is_some(), "{what}");
                assert!(seat.sent().is_empty(), "{what}");
                seat.done(request, change, result.clone());
                assert!(!seat.busy(), "{what}");
                let error = result.err();
                assert_eq!(seat.error(), error.as_deref(), "{what}");
            }
        }
    }
}

/// The window was closed and opened again while the first step was still under way: its answer
/// says nothing about the second one, also where both are the same step on the same person.
#[test]
fn the_answer_to_a_step_before_does_not_end_the_wait_for_the_same_step() {
    for place in PLACES {
        let (mut seat, first) = Seat::waiting(place, Change::Kick);
        seat.key(KeyCode::Esc);
        assert!(seat.app.modal.is_none(), "{place:?}");
        seat.open(place, &bob(0));
        seat.remove(place);
        let second = seat.request();
        assert_ne!(first, second, "{place:?}");
        seat.done(first, Change::Kick, Err("Too late.".to_owned()));
        assert!(seat.busy(), "{place:?}");
        assert_eq!(seat.error(), None, "{place:?}");
        seat.done(second, Change::Kick, Ok(()));
        assert!(!seat.busy(), "{place:?}");
    }
}

/// The server's no is news, too: something is other than the window has it, which looks again.
/// What it said stays to be read.
#[test]
fn a_no_from_the_server_has_the_window_look_again() {
    for place in PLACES {
        let (mut seat, request) = Seat::waiting(place, Change::Kick);
        seat.done(request, Change::Kick, Err("Could not remove.".to_owned()));
        let sent = seat.sent();
        let looks = match place {
            Place::RoomInfo => matches!(sent[..], [MatrixCmd::Manage(ManageCmd::Info { .. })]),
            Place::UserInfo => matches!(sent[..], [MatrixCmd::FetchUserProfile { .. }]),
        };
        assert!(looks, "{place:?}: {sent:?}");
        assert_eq!(seat.error(), Some("Could not remove."), "{place:?}");
        let Some(MatrixCmd::FetchUserProfile { request, .. }) = sent.first() else {
            continue;
        };
        seat.app.on_matrix(MatrixEvent::UserProfile {
            request: *request,
            result: Ok(Box::new(UserProfile {
                user_id: BOB.into(),
                room_member: Membership::Member(untouchable()),
                own_power_level: 100,
                ..UserProfile::default()
            })),
        });
        seat.draw();
        assert_eq!(seat.error(), Some("Could not remove."), "{place:?}");
        assert!(!seat.text().contains("Remove from room"), "{}", seat.text());
    }
}

/// What we are in the room comes with the answer about them, also where that is nothing: only
/// where they could not be looked up does it stay as Room info had it.
#[test]
fn what_we_are_in_the_room_is_as_last_looked_up() {
    let handed_over = Own {
        level: 100,
        admins: 1,
        ..Own::default()
    };
    for (member, expected) in [
        (Membership::Member(untouchable()), Own::default()),
        (Membership::Unknown, handed_over),
    ] {
        let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(0));
        seat.key(KeyCode::Enter);
        let own = |seat: &Seat| match &seat.app.modal {
            Some(Modal::UserInfo(popup)) => popup.own_rank(),
            other => panic!("user info: {other:?}"),
        };
        assert_eq!(own(&seat), handed_over);
        let request = match seat.sent().pop() {
            Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
            other => panic!("nothing was asked about them: {other:?}"),
        };
        seat.app.on_matrix(MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id: BOB.into(),
                room_member: member,
                ..UserProfile::default()
            })),
        });
        assert_eq!(own(&seat), expected);
    }
}

/// A window waits until it is known whether somebody is ignored, and says so. The answer to
/// what was asked for elsewhere, about the same person, too, is not the one it waits for.
#[test]
fn a_window_waits_for_the_answer_about_whom_it_ignores() {
    let answer = |request, user_id: &str, ignored, result| MatrixEvent::IgnoreResult {
        request,
        user_id: user_id.into(),
        ignored,
        result,
    };
    let asked = |seat: &mut Seat| match seat.sent()[..] {
        [MatrixCmd::IgnoreUser { request, .. }] => request,
        ref other => panic!("nobody is ignored: {other:?}"),
    };
    for place in PLACES {
        for result in [Ok(()), Err("Could not reach the server.".to_owned())] {
            let mut seat = Seat::at(place, (80, 24), &bob(0));
            // (As from the menu of a message.)
            seat.app.send_ignore_user(BOB.into(), true);
            let earlier = asked(&mut seat);
            match place {
                Place::RoomInfo => {
                    seat.press(KeyCode::Char('i'), KeyModifiers::ALT);
                    seat.press(KeyCode::Char('i'), KeyModifiers::ALT);
                }
                Place::UserInfo => {
                    seat.choose(UserAction::IgnoreToggle);
                    seat.key(KeyCode::Enter);
                }
            }
            assert!(seat.text().contains("Ignoring…"), "{}", seat.text());
            let request = asked(&mut seat);
            for other in [
                answer(earlier, BOB, true, Err("Too late.".to_owned())),
                answer(earlier, "@carol:example.org", true, Ok(())),
                answer(earlier, BOB, false, Ok(())),
            ] {
                seat.app.on_matrix(other);
                assert!(seat.busy(), "{place:?}");
            }
            seat.app
                .on_matrix(answer(request, BOB, true, result.clone()));
            seat.draw();
            assert!(!seat.busy(), "{place:?}");
            assert_eq!(seat.error(), result.clone().err().as_deref(), "{place:?}");
            let says = |words| seat.text().contains(words);
            match &result {
                Ok(()) => assert!(says("User ignored"), "{}", seat.text()),
                Err(why) => assert!(says(why), "{}", seat.text()),
            }
        }
    }
}

/// What the window said of the last thing makes way for what the keys do now.
#[test]
fn a_step_takes_away_what_was_said_of_the_last_one() {
    for place in PLACES {
        for (action, code, hint) in [
            (UserAction::Ban, 'b', "Enter to ban, Esc to cancel"),
            (UserAction::Role, 'r', "Enter apply · Esc cancel"),
        ] {
            let mut seat = Seat::at(place, (80, 24), &bob(0));
            let old = Some("Guest access updated".to_owned());
            match &mut seat.app.modal {
                Some(Modal::RoomInfo(info)) => info.notice = old,
                Some(Modal::UserInfo(popup)) => popup.notice = old,
                other => panic!("no window about a person: {other:?}"),
            }
            match place {
                Place::RoomInfo => seat.press(KeyCode::Char(code), KeyModifiers::ALT),
                Place::UserInfo => seat.choose(action),
            }
            let text = seat.text();
            assert!(!text.contains("Guest access"), "{place:?}\n{text}");
            assert!(text.contains(hint), "{place:?}\n{text}");
        }
    }
}

/// Where somebody else in the room goes by the same name, a question, a reason and a list of
/// roles in Room info say with the ID whom they are about.
#[test]
fn whom_it_is_about_is_told_by_the_id_where_two_have_one_name() {
    let namesake = |id: &str, name: &str| RoomMember {
        user_id: id.into(),
        name: name.into(),
        ..bob(0)
    };
    let request = |name: &str| RoomKnockRequest {
        user_id: "@bob:elsewhere.org".into(),
        name: name.into(),
        declinable: true,
        bannable: true,
        ..RoomKnockRequest::default()
    };
    let (plain, alt) = (KeyModifiers::NONE, KeyModifiers::ALT);
    for (code, mods) in [
        (KeyCode::Delete, plain),
        (KeyCode::Char('b'), alt),
        (KeyCode::Char('r'), alt),
        (KeyCode::Char('i'), alt),
    ] {
        for (other_member, other_request, twice) in [
            ("Bob", "Carol", true),
            ("Carol", "Bob", true),
            ("Carol", "Dave", false),
        ] {
            let mut details = details(bob(0));
            details
                .members
                .push(namesake("@bobby:example.org", other_member));
            details.knock_requests = vec![request(other_request)];
            let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
            seat.told(details);
            // (Not the title, which names whom it is about in any case.)
            let named = |seat: &Seat| {
                words_in_window(seat)
                    .matches("Bob (@bob:example.org)")
                    .count()
            };
            assert_eq!(named(&seat), 0, "{}", seat.text());
            seat.press(code, mods);
            assert_eq!(named(&seat) == 1, twice, "{code:?}\n{}", seat.text());
        }
    }
    // Whoever asks to join, too.
    let mut details = details(bob(0));
    details.knock_requests = vec![request("Bob")];
    let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
    seat.told(details);
    if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
        info.select(InfoRow::KnockRequest(0));
    }
    seat.key(KeyCode::Delete);
    assert!(
        seat.text().contains("Bob (@bob:elsewhere.org) will not"),
        "{}",
        seat.text()
    );
}

/// What the menu of a message leaves out until the room's permissions are here, it says: once,
/// also where the message is our own, whole on a phone, and only until then. Of our own message
/// that cannot be decrypted it leaves out nothing, but to unpin it.
#[test]
fn the_menu_of_a_message_says_that_the_permissions_are_missing() {
    const WORDS: &str = "Permissions not here yet";
    let messages = [(MsgKind::Text, false), (MsgKind::Undecryptable, false)];
    let messages = messages.into_iter().chain([(MsgKind::Undecryptable, true)]);
    for (kind, pinned) in messages {
        for (size, own) in [(80, 24), (36, 23)]
            .iter()
            .flat_map(|s| [(*s, false), (*s, true)])
        {
            for levels_known in [false, true] {
                let mut seat = Seat::new(size);
                seat.app.on_matrix(MatrixEvent::RoomPower {
                    room_id: ROOM.into(),
                    power: RoomPower {
                        levels_known,
                        ..RoomPower::default()
                    },
                });
                let message = Message {
                    id: "e1".into(),
                    item: Some(ItemRef::Event("$e1:example.org".into())),
                    sender: "Bob".into(),
                    sender_id: Some(if own { ME } else { BOB }.into()),
                    body: "hello".into(),
                    own,
                    kind,
                    ..Message::default()
                };
                seat.app.on_matrix(MatrixEvent::Timeline {
                    room_id: ROOM.into(),
                    generation: seat.app.generation,
                    messages: vec![message],
                    reached_start: true,
                    detached: None,
                });
                if pinned {
                    seat.app.on_matrix(MatrixEvent::PinnedEvents {
                        room_id: ROOM.into(),
                        ids: vec!["$e1:example.org".into()],
                    });
                }
                seat.sent();
                seat.app.perform(Action::SelectOlder);
                seat.app.perform(Action::ContextMenu);
                seat.draw();
                let text = seat.text();
                let said = text.matches(WORDS).count();
                let leaves_out = !own || pinned || kind != MsgKind::Undecryptable;
                let says = !levels_known && leaves_out;
                let what = format!("{size:?} {kind:?} {own} {pinned}\n{text}");
                assert_eq!(said, usize::from(says), "{what}");
                if says {
                    // It only says so.
                    seat.tap(WORDS);
                    let sent = seat.sent();
                    assert!(sent.is_empty(), "{sent:?}");
                }
            }
        }
    }
}

/// Room info hands over what it knows of a member. It stands until they are looked up, and
/// where that did not work; somebody who has left meanwhile is offered nothing any more.
#[test]
fn user_info_from_room_info_shows_who_has_left_as_gone() {
    let steps = [UserAction::Role, UserAction::Kick, UserAction::Ban].map(UserInfoRow::Action);
    let offered = |seat: &Seat| {
        let ctx = seat.app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &seat.app.modal else {
            panic!("user info");
        };
        let rows = popup.rows(&ctx);
        steps.map(|step| rows.contains(&step))
    };
    for (answer, still) in [(Membership::Gone, false), (Membership::Unknown, true)] {
        let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(50));
        seat.key(KeyCode::Enter);
        assert_eq!(offered(&seat), [true; 3]);
        assert!(seat.text().contains("In room"), "{}", seat.text());
        seat.looked_up(&bob(50), answer);
        assert_eq!(offered(&seat), [still; 3]);
        assert_eq!(seat.text().contains("In room"), still, "{}", seat.text());
    }
    // As after they were removed from here.
    let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(50));
    seat.key(KeyCode::Enter);
    seat.profile(&bob(50));
    seat.remove(Place::UserInfo);
    let request = seat.request();
    seat.done(request, Change::Kick, Ok(()));
    seat.looked_up(&bob(50), Membership::Gone);
    assert_eq!(offered(&seat), [false; 3]);
}

/// Somebody nothing may be done to.
fn untouchable() -> RoomMember {
    RoomMember {
        removable: false,
        bannable: false,
        role_editable: false,
        ..bob(0)
    }
}

/// Just joined, the room's permissions may not have arrived, and what the list says of them
/// goes by the defaults: Room info neither takes a step then nor says that it is not allowed.
#[test]
fn until_the_permissions_arrive_room_info_does_nothing_to_anybody() {
    let (plain, alt) = (KeyModifiers::NONE, KeyModifiers::ALT);
    let steps = [
        (InfoRow::Member(1), KeyCode::Delete, plain),
        (InfoRow::Member(1), KeyCode::Char('b'), alt),
        (InfoRow::Member(1), KeyCode::Char('r'), alt),
        (InfoRow::Member(2), KeyCode::Delete, plain),
        (InfoRow::KnockRequest(0), KeyCode::Enter, plain),
        (InfoRow::KnockRequest(0), KeyCode::Delete, plain),
        (InfoRow::KnockRequest(0), KeyCode::Char('b'), alt),
    ];
    // As the defaults have it: everything may be done, or nothing.
    for (may, pending) in [(false, true), (true, true), (false, false)] {
        let mut details = details(if may { bob(0) } else { untouchable() });
        details.members.push(RoomMember {
            user_id: "@dave:example.org".into(),
            banned: true,
            unbannable: may,
            ..untouchable()
        });
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@carol:example.org".into(),
            name: "Carol".into(),
            acceptable: may,
            declinable: may,
            bannable: may,
            ..RoomKnockRequest::default()
        }];
        details.permissions_pending = pending;
        for (row, code, mods) in steps {
            let what = format!("{row:?} {code:?}, may: {may}, pending: {pending}");
            let mut seat = Seat::new((100, 30));
            seat.app.open_info(Some(0), None);
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details.clone())),
            }));
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(row);
            }
            seat.sent();
            seat.press(code, mods);
            seat.press(code, mods);
            assert_eq!(seat.error() == Some(PERMISSIONS_NOT_YET), pending, "{what}");
            assert!(seat.error().is_some(), "{what}");
            assert!(seat.sent().is_empty(), "{what}");
        }
    }
    // What is known of ourselves does not wait for them.
    let mut details = details(bob(0));
    details.permissions_pending = true;
    let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
    seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(details)),
    }));
    if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
        info.select(InfoRow::Member(0));
    }
    seat.key(KeyCode::Delete);
    assert_eq!(seat.error(), Some("To go yourself, use “Leave”."));
}

/// What is not for the highlighted row has nothing to wait for: a request to join has no role,
/// and nobody declines a member.
#[test]
fn only_what_is_for_the_row_waits_for_the_permissions() {
    let mut waiting = details(bob(0));
    waiting.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".into(),
        name: "Carol".into(),
        ..RoomKnockRequest::default()
    }];
    waiting.permissions_pending = true;
    let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
    seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(waiting)),
    }));
    let (member, request) = (InfoRow::Member(1), InfoRow::KnockRequest(0));
    let steps = [
        (Click::MemberRole, member),
        (Click::MemberRemove, member),
        (Click::MemberUnban, member),
        (Click::KnockDecline, request),
    ];
    let mut wrong = Vec::new();
    for (step, its) in steps {
        for row in [member, request] {
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(row);
                info.error = None;
            }
            seat.app.clicks_apart();
            seat.app.perform(Action::Manage(step));
            let waits = seat.error() == Some(PERMISSIONS_NOT_YET);
            if waits != (row == its) {
                wrong.push(format!("{step:?} on {row:?}: waits: {waits}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What somebody was about to do in User info when its answer came: that closes if the answer
/// says that they are gone, that it may not be done, or that this is not known yet, and stays
/// if it may be done.
#[test]
fn what_user_info_no_longer_offers_is_no_longer_open_there() {
    let may = || Membership::Member(bob(50));
    let may_not = || Membership::Member(untouchable());
    // What it says, whether the permissions are still to come, and whether it stays open.
    let answers = [
        ("gone", Membership::Gone, false, false),
        ("may not", may_not(), false, false),
        ("may not, not known", may_not(), true, false),
        ("may, not known", may(), true, false),
        ("may", may(), false, true),
        ("no answer", Membership::Unknown, false, true),
    ];
    type Open = fn(&Seat, &UserInfoPopup) -> bool;
    let steps: [(UserAction, Open); 3] = [
        (UserAction::Kick, |seat, _| {
            seat.text().contains("again to remove")
        }),
        (UserAction::Ban, |_, popup| popup.on_top.reason().is_some()),
        (UserAction::Role, |_, popup| popup.on_top.roles().is_some()),
    ];
    for (step, is_open) in steps {
        let open = |seat: &Seat| match &seat.app.modal {
            Some(Modal::UserInfo(popup)) => is_open(seat, popup),
            other => panic!("user info: {other:?}"),
        };
        for (said, answer, pending, stays) in &answers {
            let what = format!("{step:?}: {said}");
            let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(50));
            // The question about them is on its way.
            seat.key(KeyCode::Enter);
            seat.choose(step);
            assert!(open(&seat), "{what}\n{}", seat.text());
            seat.looked_up_with(&bob(50), answer.clone(), *pending);
            assert_eq!(open(&seat), *stays, "{what}\n{}", seat.text());
            seat.sent();
            if !stays {
                seat.key(KeyCode::Enter);
                let sent = seat.sent();
                let steps = |sent: &MatrixCmd| matches!(sent, MatrixCmd::Manage(_));
                assert!(!sent.iter().any(steps), "{what}: {sent:?}");
            }
        }
    }
}

/// While a reason is typed or a role is chosen in Room info, the people around them come and
/// go: it is done to whom it was about, whose row it stays at.
#[test]
fn a_reason_or_a_role_is_for_whom_it_was_opened_for() {
    for (code, change) in [('b', Change::Ban), ('r', Change::SetRole)] {
        let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(0));
        seat.press(KeyCode::Char(code), KeyModifiers::ALT);
        let mut more = details(bob(0));
        more.members.insert(
            1,
            RoomMember {
                user_id: "@aaron:example.org".into(),
                name: "Aaron".into(),
                ..bob(0)
            },
        );
        seat.told(more);
        if change == Change::SetRole {
            seat.key(KeyCode::Up);
        }
        seat.key(KeyCode::Enter);
        // (That says whose step it was.)
        seat.request();
    }
}

/// The connection went while a reason was typed: the window says so and keeps the reason, and
/// the same key sends it when the connection is back. So with a role that was chosen.
#[test]
fn a_reason_or_a_role_waits_where_it_is_for_the_connection() {
    let typed = |seat: &Seat| match &seat.app.modal {
        Some(Modal::RoomInfo(info)) => info.on_top.reason().map(|it| it.reason.clone()),
        Some(Modal::UserInfo(popup)) => popup.on_top.reason().map(|it| it.reason.clone()),
        _ => None,
    };
    for (place, size) in PLACES.iter().flat_map(|p| SIZES.map(|size| (*p, size))) {
        for change in [Change::Ban, Change::SetRole] {
            let what = format!("{place:?} {size:?} {change:?}");
            let mut seat = Seat::at(place, size, &bob(0));
            match (place, change) {
                (_, Change::SetRole) => {
                    seat.open_roles();
                    seat.key(KeyCode::Up);
                }
                (Place::RoomInfo, _) => seat.press(KeyCode::Char('b'), KeyModifiers::ALT),
                (Place::UserInfo, _) => seat.choose(UserAction::Ban),
            }
            if change == Change::Ban {
                seat.app.on_paste("spam");
            }
            seat.app.on_matrix(MatrixEvent::SessionRestarting);
            seat.sent();
            seat.key(KeyCode::Enter);
            let text = seat.text();
            assert!(text.contains("Not connected;"), "{what}\n{text}");
            assert!(seat.sent().is_empty(), "{what}");
            match change {
                Change::Ban => {
                    let typed = typed(&seat);
                    let typed = typed.as_ref().map(|it| it.as_str());
                    assert_eq!(typed, Some("spam"), "{what}");
                    assert!(text.contains("› spam"), "{what}\n{text}");
                }
                _ => assert!(seat.roles().is_some(), "{what}"),
            }
            seat.app
                .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
            seat.sent();
            seat.key(KeyCode::Enter);
            let sent = seat.sent();
            let its = |sent: &MatrixCmd| match sent {
                MatrixCmd::Manage(ManageCmd::Ban { reason, .. }) => {
                    change == Change::Ban && reason.as_deref() == Some("spam")
                }
                MatrixCmd::Manage(ManageCmd::SetRole { level, .. }) => {
                    change == Change::SetRole && *level == 50
                }
                _ => false,
            };
            assert_eq!(
                sent.iter().filter(|sent| its(sent)).count(),
                1,
                "{what}: {sent:?}"
            );
        }
    }
}

/// The last admin is not asked either while nothing can be sent.
#[test]
fn the_last_admin_is_not_asked_for_nothing() {
    for place in PLACES {
        let mut seat = Seat::at(place, (80, 24), &me());
        seat.open_roles();
        seat.key(KeyCode::Down);
        seat.app.on_matrix(MatrixEvent::SessionRestarting);
        seat.key(KeyCode::Enter);
        assert_eq!(ui::question_words(&seat.app), None, "{place:?}");
        let why = "Not connected; try again once reconnected.";
        assert_eq!(seat.error(), Some(why), "{place:?}");
        assert!(seat.roles().is_some(), "{place:?}");
    }
}

/// Whether to ignore somebody has nothing to do with the room: no answer about them there takes
/// that question back.
#[test]
fn user_info_asks_on_whether_to_ignore_somebody_whatever_they_are_in_the_room() {
    for (answer, pending) in [
        (Membership::Gone, false),
        (Membership::Member(untouchable()), false),
        (Membership::Member(bob(50)), true),
        (Membership::Unknown, false),
    ] {
        let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(50));
        // The question about them is on its way.
        seat.key(KeyCode::Enter);
        seat.choose(UserAction::IgnoreToggle);
        let asks = |seat: &Seat| seat.text().contains("again to ignore");
        assert!(asks(&seat), "{}", seat.text());
        seat.looked_up_with(&bob(50), answer, pending);
        assert!(asks(&seat), "{}", seat.text());
        seat.sent();
        seat.key(KeyCode::Enter);
        assert_eq!(seat.sent().len(), 1, "{}", seat.text());
    }
}

/// Room info asks no more whether to take a step on somebody once it is not known whether that
/// may be done. What does not go by the room's permissions is asked on.
#[test]
fn a_question_in_room_info_ends_where_the_permissions_are_not_known() {
    let mut details = details(bob(0));
    details.members.push(RoomMember {
        user_id: "@dave:example.org".into(),
        banned: true,
        unbannable: true,
        ..untouchable()
    });
    details.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".into(),
        name: "Carol".into(),
        acceptable: true,
        declinable: true,
        ..RoomKnockRequest::default()
    }];
    details.space = Some(SpaceDetails {
        children: vec![SpaceChild {
            room_id: "!inside:example.org".into(),
            name: "inside".into(),
            ..SpaceChild::default()
        }],
        more: false,
        can_edit: true,
    });
    for (row, step, stays) in [
        (InfoRow::Child(0), Click::ChildRemove, false),
        (InfoRow::Member(1), Click::MemberRemove, false),
        (InfoRow::Member(2), Click::MemberUnban, false),
        (InfoRow::KnockRequest(0), Click::KnockDecline, false),
        (InfoRow::Member(1), Click::MemberIgnore, true),
    ] {
        for pending in [false, true] {
            let mut seat = Seat::at(Place::RoomInfo, (100, 30), &bob(0));
            let news = |permissions_pending| {
                MatrixEvent::Manage(ManageEvent::Info {
                    room_id: ROOM.into(),
                    result: Ok(Box::new(RoomDetails {
                        permissions_pending,
                        ..details.clone()
                    })),
                })
            };
            seat.app.on_matrix(news(false));
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(row);
            }
            seat.app.perform(Action::Manage(step));
            seat.draw();
            assert!(ui::question_words(&seat.app).is_some(), "{}", seat.text());
            seat.app.on_matrix(news(pending));
            seat.draw();
            let what = format!("{step:?}, {pending}\n{}", seat.text());
            let asks = ui::question_words(&seat.app).is_some();
            assert_eq!(asks, stays || !pending, "{what}");
            // Pressed anew it says why it does not ask.
            if !asks {
                seat.app.perform(Action::Manage(step));
                seat.draw();
                assert_eq!(ui::question_words(&seat.app), None, "{what}");
                assert_eq!(seat.error(), Some(PERMISSIONS_NOT_YET));
            }
        }
    }
}

/// The permissions came while the person was still being looked up without them: they are
/// looked up again, once.
#[test]
fn user_info_looks_again_if_the_permissions_overtook_its_answer() {
    let mut seat = Seat::new((80, 24));
    let power = |levels_known| MatrixEvent::RoomPower {
        room_id: ROOM.into(),
        power: RoomPower {
            levels_known,
            ..RoomPower::default()
        },
    };
    seat.app.on_matrix(power(false));
    seat.open_user_info(BOB);
    seat.app.on_matrix(power(true));
    let member = || Membership::Member(untouchable());
    seat.looked_up_with(&bob(0), member(), true);
    // The answer to the second question, which says so again.
    seat.looked_up_with(&bob(0), member(), true);
    let sent = seat.sent();
    assert!(sent.is_empty(), "{sent:?}");
}

/// The answer to a step of the last session is not taken for the answer to the next one's.
#[test]
fn a_step_of_the_last_session_answers_none_of_the_next() {
    let mut seat = Seat::at(Place::RoomInfo, (80, 24), &bob(0));
    seat.remove(Place::RoomInfo);
    let first = seat.request();
    seat.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    sign_in(&mut seat.app);
    seat.open(Place::RoomInfo, &bob(0));
    seat.remove(Place::RoomInfo);
    assert!(seat.busy(), "{}", seat.text());
    assert_ne!(seat.request(), first);
}

/// User info says why nothing is offered, and looks again when the permissions are here.
#[test]
fn user_info_waits_for_the_permissions_and_looks_again() {
    let may = [UserAction::Role, UserAction::Kick, UserAction::Ban].map(UserInfoRow::Action);
    let ignore = UserInfoRow::Action(UserAction::IgnoreToggle);
    let offered = |seat: &Seat, row: &UserInfoRow| {
        let ctx = seat.app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &seat.app.modal else {
            panic!("user info");
        };
        popup.rows(&ctx).contains(row)
    };
    let power = |room: &str, levels_known| MatrixEvent::RoomPower {
        room_id: room.into(),
        power: RoomPower {
            levels_known,
            ..RoomPower::default()
        },
    };
    for size in [(80, 24), (41, 23)] {
        // From Room info, where the row goes by the defaults.
        let mut details = details(bob(0));
        details.permissions_pending = true;
        let mut seat = Seat::at(Place::RoomInfo, size, &bob(0));
        seat.app.on_matrix(power(ROOM, false));
        seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        }));
        seat.key(KeyCode::Enter);
        assert!(!may.iter().any(|row| offered(&seat, row)));
        let member = Membership::Member(untouchable());
        seat.looked_up_with(&untouchable(), member, true);
        assert!(!may.iter().any(|row| offered(&seat, row)));
        assert!(offered(&seat, &ignore));
        assert!(seat.text().contains("have not"), "{}", seat.text());
        assert!(seat.text().contains("in a moment."), "{}", seat.text());
        // Not for another room, nor for news without them.
        for event in [power("!other:example.org", true), power(ROOM, false)] {
            seat.app.on_matrix(event);
            assert!(seat.sent().is_empty());
        }
        seat.app.on_matrix(power(ROOM, true));
        seat.profile(&bob(0));
        assert!(may.iter().all(|row| offered(&seat, row)));
        assert!(!seat.text().contains("in a moment."), "{}", seat.text());
        // They are known now.
        seat.app.on_matrix(power(ROOM, true));
        assert!(seat.sent().is_empty());
    }
}

/// Only where the permissions are on their way: they never come to a room that we are not in.
#[test]
fn a_room_that_we_are_not_in_has_no_permissions_on_their_way() {
    let mut seat = Seat::new((80, 24));
    let room = &mut seat.app.rooms[0];
    room.power.levels_known = false;
    assert_eq!(room.refusal("Not allowed."), PERMISSIONS_NOT_YET);
    for kind in [RoomKind::Invite, RoomKind::Knock] {
        room.kind = kind;
        assert_eq!(room.refusal("Not allowed."), "Not allowed.");
    }
    room.kind = RoomKind::Room;
    room.power.levels_known = true;
    assert_eq!(room.refusal("Not allowed."), "Not allowed.");
}

/// Where only moderators may invite, that is said before the form opens. Of a room whose
/// permissions are not known it is not, and the form opens.
#[test]
fn who_may_not_invite_is_told_before_the_form_opens() {
    for (levels_known, can_invite, opens) in [
        (true, false, false),
        (true, true, true),
        (false, false, true),
    ] {
        let mut seat = Seat::new((80, 24));
        seat.app.on_matrix(MatrixEvent::RoomPower {
            room_id: ROOM.into(),
            power: RoomPower {
                levels_known,
                can_invite,
                ..RoomPower::default()
            },
        });
        seat.app.toast = None;
        seat.app.perform(Action::InviteUser);
        assert_eq!(matches!(seat.app.modal, Some(Modal::New(_))), opens);
        let told = seat.app.toast.as_ref().map(|toast| toast.0.as_str());
        let why = "You are not allowed to invite people here";
        assert_eq!(told, (!opens).then_some(why));
        seat.app.modal = None;
        assert_eq!(seat.app.palette_context().may_not_invite, !opens);
    }
}

/// A way to the window in which something is done to somebody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    RoomInfo,
    /// User info, opened from a message of theirs, with the worker's answer about them.
    Message,
    /// User info, opened from Room info: it goes by what was handed over until the answer.
    HandedOver,
}

const WAYS: [Way; 3] = [Way::RoomInfo, Way::Message, Way::HandedOver];

/// A step on somebody. The last three are for a request to join, which only Room info has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Remove,
    Ban,
    Unban,
    Role,
    Ignore,
    Unignore,
    Accept,
    Decline,
    BanKnock,
}

const STEPS: [Step; 9] = [
    Step::Remove,
    Step::Ban,
    Step::Unban,
    Step::Role,
    Step::Ignore,
    Step::Unignore,
    Step::Accept,
    Step::Decline,
    Step::BanKnock,
];

/// Who it is and how things are; from `ThenOffline` on they change between the first press and
/// the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Allowed,
    NotAllowed,
    Myself,
    Banned,
    Invited,
    Creator,
    NotKnown,
    Offline,
    Demo,
    ThenOffline,
    ThenNotAllowed,
    ThenGone,
    ThenNotKnown,
}

const CASES: [Case; 13] = [
    Case::Allowed,
    Case::NotAllowed,
    Case::Myself,
    Case::Banned,
    Case::Invited,
    Case::Creator,
    Case::NotKnown,
    Case::Offline,
    Case::Demo,
    Case::ThenOffline,
    Case::ThenNotAllowed,
    Case::ThenGone,
    Case::ThenNotKnown,
];

impl Step {
    fn on_a_request(self) -> bool {
        matches!(self, Self::Accept | Self::Decline | Self::BanKnock)
    }

    fn click(self) -> Click {
        match self {
            Self::Remove => Click::MemberRemove,
            Self::Ban => Click::MemberBan,
            Self::Unban => Click::MemberUnban,
            Self::Role => Click::MemberRole,
            Self::Ignore | Self::Unignore => Click::MemberIgnore,
            Self::Accept => Click::KnockAccept,
            Self::Decline => Click::KnockDecline,
            Self::BanKnock => Click::KnockBan,
        }
    }

    fn row(self) -> Option<UserInfoRow> {
        let action = match self {
            Self::Remove => UserAction::Kick,
            Self::Ban => UserAction::Ban,
            Self::Unban => UserAction::Unban,
            Self::Role => UserAction::Role,
            Self::Ignore | Self::Unignore => UserAction::IgnoreToggle,
            Self::Accept | Self::Decline | Self::BanKnock => return None,
        };
        Some(UserInfoRow::Action(action))
    }
}

/// Whom `step` is about in `case`, as the worker tells of them.
fn whom(step: Step, case: Case) -> RoomMember {
    let mut member = match case {
        Case::Myself => return me(),
        Case::NotAllowed | Case::NotKnown => untouchable(),
        Case::Creator => RoomMember {
            role: MemberRole::Owner,
            power_level: i64::MAX,
            ..untouchable()
        },
        Case::Invited => RoomMember {
            invited: true,
            role_editable: false,
            ..bob(0)
        },
        _ => bob(0),
    };
    if case == Case::Banned || step == Step::Unban && case != Case::Invited {
        member = RoomMember {
            banned: true,
            unbannable: member.removable,
            role: member.role,
            power_level: member.power_level,
            ..untouchable()
        };
    }
    member
}

/// The room with `member` in it, or with their request to join.
fn room_of(step: Step, member: &RoomMember, permissions_pending: bool) -> RoomDetails {
    let mut details = details(member.clone());
    if step.on_a_request() {
        details.members.truncate(1);
        details.knock_requests = vec![RoomKnockRequest {
            user_id: member.user_id.clone(),
            name: member.name.clone(),
            acceptable: member.removable,
            declinable: member.removable,
            bannable: member.bannable,
            ..RoomKnockRequest::default()
        }];
    }
    details.permissions_pending = permissions_pending;
    details
}

impl Seat {
    /// The window about them, with their row highlighted where there is one.
    fn about(way: Way, step: Step, case: Case) -> Self {
        let mut seat = Self::new((100, 30));
        let member = whom(step, case);
        if step == Step::Unignore {
            seat.app
                .on_matrix(MatrixEvent::IgnoredUsers(vec![member.user_id.clone()]));
        }
        let pending = case == Case::NotKnown;
        if way == Way::Message {
            seat.open_user_info(&member.user_id);
            seat.looked_up_with(&member, Membership::Member(member.clone()), pending);
        } else {
            seat.app.open_info(Some(0), None);
            seat.told(room_of(step, &member, pending));
            let Some(Modal::RoomInfo(info)) = &mut seat.app.modal else {
                panic!("room info");
            };
            info.select(match step.on_a_request() {
                true => InfoRow::KnockRequest(0),
                false => InfoRow::Member(usize::from(!member.own)),
            });
            seat.draw();
        }
        if way == Way::HandedOver {
            seat.key(KeyCode::Enter);
        }
        match case {
            Case::Offline => seat.app.on_matrix(MatrixEvent::SessionRestarting),
            Case::Demo => {
                seat.app.matrix = None;
                seat.app.is_demo = true;
            }
            _ => {}
        }
        seat.sent();
        seat
    }

    fn told(&mut self, details: RoomDetails) {
        self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        }));
        self.draw();
    }

    /// What changes in `case` after the first press. (What is not known yet looks as if it were
    /// allowed: the defaults say so to whoever made the room.)
    fn news(&mut self, way: Way, step: Step, case: Case) {
        let member = match case {
            Case::ThenOffline => return self.app.on_matrix(MatrixEvent::SessionRestarting),
            Case::ThenNotAllowed => whom(step, Case::NotAllowed),
            Case::ThenGone | Case::ThenNotKnown => whom(step, Case::Allowed),
            _ => return,
        };
        let pending = case == Case::ThenNotKnown;
        if way == Way::RoomInfo {
            let mut room = room_of(step, &member, pending);
            if case == Case::ThenGone {
                room.members.truncate(1);
                room.knock_requests.clear();
            }
            return self.told(room);
        }
        self.app.ask_user_info_again(BOB.into(), Some(ROOM.into()));
        let there = match case {
            Case::ThenGone => Membership::Gone,
            _ => Membership::Member(member.clone()),
        };
        self.looked_up_with(&member, there, pending);
    }

    /// Presses `step`, or says that there is no such row.
    fn take(&mut self, step: Step) -> bool {
        self.app.after_a_pause();
        self.app.clicks_apart();
        let (ctx, row) = (self.app.user_info_ctx(BOB), step.row());
        match &mut self.app.modal {
            Some(Modal::RoomInfo(_)) => self.app.perform(Action::Manage(step.click())),
            Some(Modal::UserInfo(popup)) => {
                let ctx = UserInfoCtx {
                    is_self: popup.user_id == ME,
                    ..ctx
                };
                let at = popup.rows(&ctx).iter().position(|it| Some(*it) == row);
                let Some(at) = at else {
                    return false;
                };
                popup.select(at, &ctx);
                self.app.click_user_info_row(at);
            }
            other => panic!("no window about a person: {other:?}"),
        }
        self.draw();
        true
    }

    /// The second press: the step again, or Enter in what the first one opened.
    fn go_on(&mut self, step: Step) -> bool {
        let prompt = match &self.app.modal {
            Some(Modal::RoomInfo(info)) => info.on_top.reason().is_some(),
            Some(Modal::UserInfo(popup)) => popup.on_top.reason().is_some(),
            _ => false,
        };
        if prompt {
            self.app.on_paste("spam");
            self.key(KeyCode::Enter);
        } else if self.roles().is_some() {
            let moderator = |it: &&RoleChooser| it.options.iter().position(|it| it.0 == 50);
            let at = self.roles().as_ref().and_then(moderator).unwrap();
            let chooser = match &mut self.app.modal {
                Some(Modal::RoomInfo(info)) => info.on_top.roles_mut(),
                Some(Modal::UserInfo(popup)) => popup.on_top.roles_mut(),
                _ => unreachable!("roles are open"),
            };
            chooser.unwrap().select(at);
            self.key(KeyCode::Enter);
        } else if !matches!(step, Step::Ban | Step::BanKnock | Step::Role) {
            return self.take(step);
        }
        true
    }

    /// What the window does and says now, and what was sent.
    fn outcome(&mut self) -> String {
        let mut said = Vec::new();
        let (busy, prompt) = match &self.app.modal {
            Some(Modal::RoomInfo(info)) => (info.busy, info.on_top.reason().is_some()),
            Some(Modal::UserInfo(popup)) => (popup.busy, popup.on_top.reason().is_some()),
            other => panic!("no window about a person: {other:?}"),
        };
        said.extend(busy.map(str::to_owned));
        said.extend(self.sent().iter().filter_map(|sent| match sent {
            MatrixCmd::Manage(ManageCmd::Info { .. }) | MatrixCmd::FetchUserProfile { .. } => None,
            MatrixCmd::Manage(command) => Some(format!("{command:?}")),
            other => Some(format!("{other:?}")),
        }));
        if ui::question_words(&self.app).is_some() {
            said.push("asks".into());
        }
        if prompt {
            said.push("reason".into());
        }
        if self.roles().is_some() {
            said.push("roles".into());
        }
        said.extend(self.error().map(str::to_owned));
        said.join(" + ")
    }
}

/// What comes of each step, in Room info: of the first press, and of the second one after ` > `
/// (nothing where nobody is highlighted any more).
const STEPS_TAKEN: &str = "
Remove
  Allowed, Invited: asks > Removing… + Kick(reason: false)
  NotAllowed, Banned, Creator: You are not allowed to remove this member.
  Myself: To go yourself, use “Leave”.
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  ThenOffline: asks > Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenNotAllowed: asks > You are not allowed to remove this member.
  ThenGone: asks >
  ThenNotKnown: asks > This room's permissions have not arrived yet. Try again in a moment.
Ban
  Allowed, Invited: reason > Banning… + Ban(reason: true)
  NotAllowed, Creator: You are not allowed to ban this member.
  Myself: You cannot ban yourself.
  Banned: This user is already banned.
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  ThenOffline: reason > reason + Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenNotAllowed, ThenGone: reason > You are no longer allowed to ban this member.
  ThenNotKnown: reason > This room's permissions have not arrived yet. Try again in a moment.
Unban
  Allowed, Banned: asks > Unbanning… + Unban(reason: false)
  NotAllowed, Creator, Invited: You are not allowed to unban this user.
  Myself: That is you.
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  ThenOffline: asks > Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenNotAllowed: asks > You are not allowed to unban this user.
  ThenGone: asks >
  ThenNotKnown: asks > This room's permissions have not arrived yet. Try again in a moment.
Role
  Allowed: roles > Updating role… + SetRole(50)
  NotAllowed, Banned, Invited: You are not allowed to change this member's role.
  Creator: The creator of a room has no role to change.
  Myself: roles > asks + roles
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  ThenOffline: roles > roles + Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenNotAllowed, ThenGone: roles > You are no longer allowed to change this role.
  ThenNotKnown: roles > This room's permissions have not arrived yet. Try again in a moment.
Ignore
  Allowed, NotAllowed, Banned, Invited, Creator, NotKnown: asks > Ignoring… + IgnoreUser
  ThenNotAllowed, ThenNotKnown: asks > Ignoring… + IgnoreUser
  Myself: You cannot ignore your own account.
  Offline: Not connected; try again once reconnected.
  ThenOffline: asks > Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenGone: asks >
Unignore
  Allowed, NotAllowed, Banned, Invited, Creator, NotKnown: asks > Unignoring… + UnignoreUser
  ThenNotAllowed, ThenNotKnown: asks > Unignoring… + UnignoreUser
  Myself: You cannot ignore your own account.
  Offline: Not connected; try again once reconnected.
  ThenOffline: asks > Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenGone: asks >
Accept
  Allowed: Accepting… + AcceptKnock(share: true)
  NotAllowed: You are not allowed to accept this request.
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
Decline
  Allowed: asks > Declining… + DeclineKnock
  NotAllowed: You are not allowed to decline this request.
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  ThenOffline: asks > Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenNotAllowed: asks > You are not allowed to decline this request.
  ThenGone: asks >
  ThenNotKnown: asks > This room's permissions have not arrived yet. Try again in a moment.
BanKnock
  Allowed: reason > Banning… + BanKnock(reason: true)
  NotAllowed: You are not allowed to ban this user.
  NotKnown: This room's permissions have not arrived yet. Try again in a moment.
  Offline: Not connected; try again once reconnected.
  ThenOffline: reason > reason + Not connected; try again once reconnected.
  Demo: The demo has no account to do this with.
  ThenNotAllowed, ThenGone: reason > You are no longer allowed to ban this user.
  ThenNotKnown: reason > This room's permissions have not arrived yet. Try again in a moment.
";

/// What user info does otherwise, whichever way it was opened, and why.
const APART_IN_USER_INFO: &str = "
It is about them, also when they have left the room
  Ignore ThenGone: asks > Ignoring… + IgnoreUser
  Unignore ThenGone: asks > Unignoring… + UnignoreUser
";

/// What [`STEPS_TAKEN`] or [`APART_IN_USER_INFO`] says of each step in each case: `apart` has
/// the step before its cases, the other one above them.
fn outcomes(table: &'static str, apart: bool) -> HashMap<String, &'static str> {
    let mut step = "";
    let mut all = HashMap::new();
    for line in table.lines() {
        let Some(line) = line.strip_prefix("  ") else {
            step = line;
            continue;
        };
        let (mut cases, outcome) = line.split_once(':').unwrap();
        if apart {
            (step, cases) = cases.split_once(' ').unwrap();
        }
        for case in cases.split(", ") {
            let twice = all.insert(format!("{step} {case}"), outcome.trim());
            assert_eq!(twice, None, "{step} {case}");
        }
    }
    all
}

/// Whether that says of a step in Room info that it cannot be done, for whatever has to do with
/// the person: user info has no row for it then.
fn is_refused_there(outcome: &str) -> bool {
    let connection = ["Not connected", "The demo"];
    outcome.is_empty()
        || outcome.ends_with('.') && !connection.iter().any(|it| outcome.starts_with(it))
}

/// Every step on a person, taken in both windows, whichever way user info was opened: they ask
/// the same, say the same and send the same. Only that user info has no row for what cannot be
/// done, where Room info says why.
#[test]
fn both_windows_do_the_same_with_every_step() {
    let mut steps = outcomes(STEPS_TAKEN, false);
    let mut apart = outcomes(APART_IN_USER_INFO, true);
    let mut wrong = Vec::new();
    for step in STEPS {
        for case in CASES {
            let what = format!("{step:?} {case:?}");
            let Some(taken) = steps.remove(&what) else {
                assert!(step.on_a_request(), "{what}");
                continue;
            };
            let in_user_info = apart.remove(&what).unwrap_or(taken);
            for way in WAYS {
                let expected = match way {
                    Way::RoomInfo => taken,
                    _ if step.on_a_request() => continue,
                    Way::Message | Way::HandedOver => in_user_info,
                };
                let said = Seat::taken(way, step, case);
                let presses = |it: &str| -> Vec<String> {
                    it.split('>').map(|it| it.trim().to_owned()).collect()
                };
                let (presses, expected) = (presses(&said), presses(expected));
                let same = presses.len() == expected.len()
                    && presses.iter().zip(&expected).all(|(said, expected)| {
                        let no_row = way != Way::RoomInfo && said == "no row";
                        said == expected || no_row && is_refused_there(expected)
                    });
                if !same {
                    wrong.push(format!("{what}, {way:?}: {said}\n  not: {expected:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(steps.is_empty() && apart.is_empty(), "{steps:?} {apart:?}");
}

impl Seat {
    /// What comes of `step`: of the first press, and where that asked or opened something, of
    /// the second.
    fn taken(way: Way, step: Step, case: Case) -> String {
        let mut seat = Self::about(way, step, case);
        if !seat.take(step) {
            return "no row".into();
        }
        let first = seat.outcome();
        if !["asks", "reason", "roles"].contains(&first.as_str()) {
            return first;
        }
        seat.news(way, step, case);
        let second = match seat.go_on(step) {
            true => seat.outcome(),
            false => "no row".into(),
        };
        format!("{first} > {second}")
    }
}
