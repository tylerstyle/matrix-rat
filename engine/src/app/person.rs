//! What Room info and user info know of a person in a room, and what they do with it: the
//! same in both, whichever way the person was found.

use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
use crate::config::Config;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::manage::{InfoRow, RoleChooser};
use crate::matrix::{
    ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole, RoomCategory,
    RoomDetails, RoomMember, RoomSummary, UserProfile,
};
use crate::modal::Modal;
use crate::people::{UserAction, UserInfoRow};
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

impl Seat {
    /// The app with an account and one room, at a window of this size.
    fn new((width, height): (u16, u16)) -> Self {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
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
        match place {
            Place::RoomInfo => seat.open_room_info(member),
            Place::UserInfo => {
                seat.open_user_info(&member.user_id);
                seat.profile(member);
            }
        }
        seat.sent();
        seat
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

    /// The worker's answer about the person of the open window.
    fn profile(&mut self, member: &RoomMember) {
        let request = match self.sent().pop() {
            Some(MatrixCmd::FetchUserProfile { request, .. }) => request,
            other => panic!("nothing was asked about them: {other:?}"),
        };
        self.app.on_matrix(MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id: member.user_id.clone(),
                display_name: Some(member.name.clone()),
                room_member: Some(member.clone()),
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
