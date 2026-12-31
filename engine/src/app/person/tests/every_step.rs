//! Every step on a person in every case, taken in Room info and in user info: a table says what
//! comes of each in Room info, and a second one where user info does otherwise.

use super::*;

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
