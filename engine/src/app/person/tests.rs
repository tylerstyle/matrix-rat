//! What Room info and user info know of a person in a room, and what they do with it: the same in
//! both, whichever way the person was found.
//!
//! What the tests share is a [`Seat`]: the app with an account in one room, in a window of a given
//! size, with the keys and taps of the user, the answers of the worker (made up here), and what was
//! sent to it. [`Place`] is one of the two windows; what holds for both is tried in both. In the
//! room are we, an admin, and [`bob`].
//!
//! | File | About |
//! |---|---|
//! | `asked` | what is asked or typed before something is done to somebody, and whom it is about |
//! | `roles` | the list of roles |
//! | `answers` | what the worker answers to a step, and about a person |
//! | `permissions` | what is said and done while the permissions of the room are not known yet |
//! | `on_top` | at most one thing is open on top of the rows |
//! | `every_step` | every step on a person in every case, in both windows |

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

mod answers;
mod asked;
mod every_step;
mod on_top;
mod permissions;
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

/// Somebody nothing may be done to.
fn untouchable() -> RoomMember {
    RoomMember {
        removable: false,
        bannable: false,
        role_editable: false,
        ..bob(0)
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

    fn told(&mut self, details: RoomDetails) {
        self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(details)),
        }));
        self.draw();
    }
}

/// Terminals and phones, two of them too low for the whole list.
const SIZES: [(u16, u16); 5] = [(100, 30), (80, 24), (41, 23), (41, 12), (100, 10)];
