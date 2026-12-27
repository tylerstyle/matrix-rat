//! What Room info and user info know of a person in a room, and what they do with it: the
//! same in both, whichever way the person was found.

use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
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
use crate::model::{RoomKind, RoomPower};
use crate::people::{UserAction, UserInfoPopup, UserInfoRow};
use crate::ui;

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

    fn open_roles(&mut self) {
        match &self.app.modal {
            Some(Modal::RoomInfo(_)) => self.press(KeyCode::Char('r'), KeyModifiers::ALT),
            Some(Modal::UserInfo(_)) => {
                let row = UserInfoRow::Action(UserAction::Role);
                self.app.activate_user_info_row(row);
                self.draw();
            }
            other => panic!("no window about a person: {other:?}"),
        }
        assert!(self.roles().is_some(), "{}", self.text());
    }

    fn roles(&self) -> Option<&RoleChooser> {
        match &self.app.modal {
            Some(Modal::RoomInfo(info)) => info.role_chooser.as_ref(),
            Some(Modal::UserInfo(popup)) => popup.role_chooser.as_ref(),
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
            let mut details = details(member);
            details.members.pop();
            details.knock_requests = vec![RoomKnockRequest {
                user_id: BOB.into(),
                name: "Bob".into(),
                acceptable: true,
                declinable: true,
                bannable: true,
                ..RoomKnockRequest::default()
            }];
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            }));
            if let Some(Modal::RoomInfo(info)) = &mut seat.app.modal {
                info.select(InfoRow::KnockRequest(0));
            }
            seat.draw();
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
        (UserAction::Ban, |_, popup| popup.ban_prompt.is_some()),
        (UserAction::Role, |_, popup| popup.role_chooser.is_some()),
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
