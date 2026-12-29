//! Room management on `App`: joining, direct chats, creating, inviting, leaving, and
//! the room info view. The popups' state lives in `crate::manage`.

use std::time::Duration;

use super::begun::CHAT_BEGUN;
use super::question::{About, By, Pressed};
use super::selected::breaks_line_of_begun;
use super::{
    App, bump_search_gen, search_debounce_deadline, take_due_search_debounce,
    validate_avatar_source,
};
use crate::action::{Action, Pane};
use crate::files::Source;
use crate::input::{InputEvent, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use crate::lineedit::{EditKeys, LineEdit};
use crate::manage::{
    BrowseTarget, Click, Confirm, DIR_FALLBACK, FIELD_MAX, InfoPopup, InfoRow, NAME_MAX,
    NO_SPACE_CHOSEN, NewPopup, OnTop, PAST_NOT_YET, Pending, PermAction, PreviewButton,
    RoomSetting, SettingSubview, Stage, address_entries, clean_input, invited_text,
    invited_without_text, normalize_alias_input, parse_alias_local, parse_user, space_choices,
    validate_permissions_draft,
};
use crate::matrix::{
    Change, DirectoryPage, InviteFailed, ManageCmd, ManageEvent, MatrixCmd, MemberRole,
    NotifyLevel, PAST_LOOK, PastMessages, PastShared, PermissionsEdit, PreviewMembership,
    RoomDetails, RoomGuestAccess, RoomHistory, RoomJoinRule, RoomMember,
};
use crate::modal::{Modal, ToastPopup};
use crate::model::{MsgKind, RoomKind};
use crate::person::PersonStep;
use crate::rowguard::RowGuard;
use crate::text::sanitize_line;
use crate::time::Instant;
use crate::way_out::WayOut;

/// A room that was joined or created shows up in the room list a moment later. Longer
/// than this and opening it by itself would come as a surprise.
pub(super) const OPEN_WITHIN: Duration = Duration::from_secs(60);
/// Said of a chat that was made, and that the room list does not have after [`OPEN_WITHIN`].
const CHAT_NOT_LISTED: &str =
    "The chat was made, but the room list does not have it yet. Look for it there in a while.";
/// Said when the window was closed before the chat it had asked for could open.
const CHAT_MADE: &str = "Done: the room is in your room list";
pub(super) const NO_ACCOUNT: &str = "The demo has no account to do this with.";
/// Said where it is known that the user may not invite anybody to the room.
pub(super) const NO_INVITING: &str = "You are not allowed to invite people here";
/// How many windows wait at most to tell what became of an invitation: more than anybody
/// has on its way at once.
pub(super) const TELL_LATER_MAX: usize = 16;
/// How far Page Up and Page Down go in the text of a confirmation.
const UPGRADE_PAGE: usize = 5;

#[derive(Default)]
pub struct ManageState {
    /// The room to open as soon as the room list has it, and since when. The chat that a
    /// "New chat" window waits for is that window's own ([`NewPopup::made`]).
    pending_open: Option<(String, Instant)>,
    /// Numbers the requests whose answers have to find the popup that asked.
    requests: u64,
    /// The space to select as soon as the room list has it, and since when.
    pub(super) pending_space: Option<(String, Instant)>,
    /// The demo's suggested rooms, by space and room id.
    pub(super) demo_suggested: Vec<(String, String)>,
    /// Leaving the app or the page with a message begun in the "New chat" window.
    pub(super) leaving: super::begun::Leaving,
}

/// Hand-written: the rooms and spaces waited for are named by their ids.
impl std::fmt::Debug for ManageState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManageState")
            .field("pending_open", &self.pending_open.is_some())
            .field("requests", &self.requests)
            .field("pending_space", &self.pending_space.is_some())
            .field("demo_suggested", &self.demo_suggested.len())
            .field("leaving", &self.leaving)
            .finish()
    }
}

impl ManageState {
    /// A session ended, and what was waited for in it with it.
    pub(super) fn reset_session(&mut self) {
        let Self {
            pending_open,
            // Counts on: a late answer is not the next session's.
            requests: _,
            pending_space,
            demo_suggested,
            leaving,
        } = self;
        *pending_open = None;
        *pending_space = None;
        demo_suggested.clear();
        *leaving = Default::default();
    }

    pub(super) fn record_pending_open(&mut self, room_id: String) {
        self.pending_open = Some((room_id, Instant::now()));
    }

    /// The number of the request made last.
    #[cfg(test)]
    pub(super) fn requests_for_test(&self) -> u64 {
        self.requests
    }
}

impl App {
    /// The room that room-level commands are about: the one under the cursor while
    /// the room list has the focus, otherwise the open one. The command palette
    /// describes its entries by the same rule.
    pub(super) fn target_room(&self) -> Option<usize> {
        if self.focus == Pane::Sidebar {
            self.cursor_room()
        } else {
            self.open_index()
        }
    }

    /// Name and kind of the room the room-level commands would act on now.
    pub(super) fn manage_target(&self) -> Option<(String, RoomKind)> {
        let room = self.rooms.get(self.target_room()?)?;
        Some((room.name.clone(), room.kind))
    }

    /// Sends a command to the worker; false in the demo or while the worker is down/restarting.
    pub(super) fn manage(&mut self, command: ManageCmd) -> bool {
        if !self.worker_live() {
            return false;
        }
        self.send_matrix(MatrixCmd::Manage(command));
        true
    }

    pub(super) fn next_request(&mut self) -> u64 {
        self.manage.requests += 1;
        self.manage.requests
    }

    pub(super) fn perform_manage(&mut self, action: Action) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from App::perform for room-management actions"
        )]
        match action {
            Action::NewRoom => self.open_new(Stage::Choose),
            Action::InviteUser => self.open_new(Stage::Invite),
            Action::RoomInfo => self.open_info(self.target_room(), None),
            Action::SpaceInfo => self.open_selected_space_info(),
            Action::LeaveRoom => self.open_info(self.target_room(), Some(InfoRow::Leave)),
            Action::Manage(click) => self.manage_click(click),
            _ => {}
        }
    }

    // ----- new chat or room ----------------------------------------------------------

    fn open_new(&mut self, stage: Stage) {
        self.open_new_with(stage, |_| {});
    }

    pub(super) fn open_room_preview(&mut self, target: &str, via: Vec<String>) {
        let request = self.next_request();
        let has_matrix = self.worker_live();
        let owned_target = target.to_owned();
        let via_clone = via.clone();
        self.open_new_with(Stage::Preview, move |popup| {
            Self::prepare_preview_popup(
                popup,
                owned_target,
                via_clone,
                false,
                has_matrix.then_some(request),
            );
        });
        if has_matrix {
            self.manage(ManageCmd::Preview {
                request,
                target: target.to_owned(),
                via,
            });
        }
    }

    fn prepare_preview_popup(
        popup: &mut NewPopup,
        target: String,
        via: Vec<String>,
        from_browse: bool,
        request: Option<u64>,
    ) {
        popup.preview_from_browse = from_browse;
        popup.preview_target = target;
        popup.preview_via = via;
        popup.preview = None;
        popup.preview_reason.set("");
        popup.preview_loading = request.is_some();
        popup.preview_request = request;
        popup.error = None;
        popup.busy = None;
        popup.focus = popup.default_preview_focus();
    }

    pub(super) fn open_new_with(&mut self, stage: Stage, fill: impl FnOnce(&mut NewPopup)) {
        // From the room info view the form takes its place; any other popup stays.
        let from_info = match &self.modal {
            Some(Modal::RoomInfo(info)) => Some(info.room_id.clone()),
            // Nor does the question there about a new chat need the person's window any more
            // (`start_chat_with`).
            Some(Modal::UserInfo(_)) if stage == Stage::Direct => None,
            Some(Modal::New(_)) | None => None,
            Some(_) => return,
        };
        // A space is not in the room list: its info knows what to invite to.
        let space = match &self.modal {
            Some(Modal::RoomInfo(info)) if info.space => {
                Some((info.room_id.clone(), info.name.clone()))
            }
            _ => None,
        };
        if self.images.viewer_open() || self.video_open() {
            return;
        }
        if self.message_written() {
            self.show_toast(CHAT_BEGUN);
            return;
        }
        if matches!(self.modal, Some(Modal::New(ref popup)) if popup.busy.is_none()) {
            self.cancel_user_search();
            self.cancel_dir_search();
        }
        if let Some(Modal::New(popup)) = &mut self.modal {
            if popup.busy.is_none() {
                popup.go(stage);
                fill(popup);
                if stage == Stage::Browse {
                    self.init_dir_browse();
                }
                self.check_person();
            }
            return;
        }
        let mut popup = NewPopup::new(stage);
        fill(&mut popup);
        if stage == Stage::Invite
            && let Some(space) = space
        {
            popup.room = Some(space);
            popup.into_space = true;
        } else if stage == Stage::Invite {
            let room = match &from_info {
                Some(id) => self.rooms.iter().find(|room| room.id == *id),
                None => self.target_room().and_then(|index| self.rooms.get(index)),
            };
            let Some(room) = room else {
                self.show_toast("No room to invite to");
                return;
            };
            if room.is_pending() {
                self.show_toast(room.kind.pending_hint());
                return;
            }
            if room.power.may_not_invite() {
                self.show_toast(NO_INVITING);
                return;
            }
            popup.room = Some((room.id.clone(), room.name.clone()));
        }
        if from_info.is_some() {
            self.close_manage();
        }
        self.open_modal(Modal::New(Box::new(popup)));
        self.ask_past_messages();
        if stage == Stage::Browse {
            self.init_dir_browse();
        }
    }

    /// The user said yes to a new chat with `user_id`, in the person's window or in the list
    /// of members: it is made from the "New chat" window, which takes the first message
    /// meanwhile and has the address for another try.
    pub(super) fn start_chat_with(&mut self, user_id: &str) {
        self.open_new_with(Stage::Direct, |popup| popup.user.set(user_id));
        self.submit_new();
    }

    /// Asks what someone invited to the room of the open invitation could read of its past,
    /// if that is not known yet and no answer is on its way.
    fn ask_past_messages(&mut self) {
        let room_id = match &self.modal {
            Some(Modal::New(popup))
                if popup.stage == Stage::Invite
                    && !popup.into_space
                    && popup.past.is_none()
                    // The worker looks no longer than this: after it, the answer was lost.
                    && popup.past_asked.is_none_or(|asked| asked.elapsed() >= PAST_LOOK) =>
            {
                popup.room.as_ref().map(|(room_id, _)| room_id.clone())
            }
            _ => None,
        };
        let Some(room_id) = room_id.filter(|_| self.worker_live()) else {
            return;
        };
        let request = self.next_request();
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.past_request.get_or_insert(request);
            popup.past_asked = Some(Instant::now());
        }
        self.manage(ManageCmd::PastMessages { request, room_id });
    }

    /// Asks whether there is something to say about the person in the open invitation's
    /// field before they are sent the keys to past messages, if they could be and it was not
    /// asked yet. The invitation does not wait for the answer: the worker looks again.
    pub(super) fn check_person(&mut self) {
        let Some(Modal::New(popup)) = &self.modal else {
            return;
        };
        let (Some((room_id, _)), Some(user_id)) = (&popup.room, popup.person_to_check()) else {
            return;
        };
        let room_id = room_id.clone();
        if self.user_id.as_ref() == Some(&user_id) || !self.worker_live() {
            return;
        }
        let request = self.next_request();
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.check_asked(user_id.clone(), request);
        }
        self.manage(ManageCmd::CheckPerson {
            request,
            room_id,
            user_id,
        });
    }

    pub(super) fn submit_new(&mut self) {
        let own = self.user_id.clone();
        let live = self.worker_live();
        let mut past_unknown = false;
        let request = self.next_request();
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        // A key pressed for the switch as it was a moment ago sends nothing with it as it is.
        if popup.busy.is_some() || popup.just_doubted() {
            return;
        }
        popup.error = None;
        let not_yourself = |user: &str| match &own {
            Some(own) if own == user => Err("That is your own user ID.".to_owned()),
            _ => Ok(()),
        };
        // Typed into the form on purpose: a chat that does not exist yet is made.
        let chat = |user_id: String| ManageCmd::DirectChat {
            request,
            user_id,
            create: true,
        };
        let prepared: Result<(ManageCmd, &'static str), String> = match popup.stage {
            Stage::Choose => return,
            Stage::Browse => {
                if let Some(target) = popup.dir_address() {
                    self.show_browse_target(target);
                } else if self.dir_search_debounce.take().is_some() {
                    self.dispatch_armed_dir_search();
                } else if popup.dir_results.is_empty() && !popup.dir_searching {
                    self.start_dir_search();
                } else {
                    self.preview_dir_entry();
                }
                return;
            }
            Stage::Preview => {
                if let Some(btn) = popup.preview_button_at(popup.focus) {
                    self.submit_preview_button(btn);
                }
                return;
            }
            Stage::Direct => parse_user(&popup.user).and_then(|user_id| {
                not_yourself(&user_id)?;
                Ok((chat(user_id), "Starting the chat…"))
            }),
            Stage::Invite => parse_user(&popup.user).and_then(|user_id| {
                not_yourself(&user_id)?;
                let room_id = popup.room.as_ref().map(|(id, _)| id.clone());
                let room_id = room_id.ok_or_else(|| "No room to invite to.".to_owned())?;
                // Nothing is shared, or held back, that the popup has not shown. (Offline,
                // the command is refused below.)
                if live && popup.past.is_none() && !popup.into_space {
                    past_unknown = true;
                    return Err(PAST_NOT_YET.to_owned());
                }
                let share = popup.share_offered() && popup.share_past;
                let despite = popup.doubt().filter(|_| share).cloned();
                let accepts = popup.accepts();
                let busy = match (share, accepts) {
                    (true, false) => {
                        "Sharing past messages, then inviting. This can take a while. You can \
                         close this: it goes on by itself, and tells you if it has to ask."
                    }
                    (true, true) => {
                        "Sharing past messages, then accepting. This can take a while. You can \
                         close this: it goes on by itself, and tells you if it has to ask."
                    }
                    (false, false) => "Inviting…",
                    (false, true) => "Accepting…",
                };
                let command = if accepts {
                    ManageCmd::AcceptKnock {
                        request,
                        room_id,
                        user_id,
                        share,
                        despite,
                    }
                } else {
                    ManageCmd::Invite {
                        request,
                        room_id,
                        user_id,
                        share,
                        despite,
                    }
                };
                Ok((command, busy))
            }),
            Stage::CreateSpace => (|| {
                let name = clean_input(popup.name.trim());
                if name.is_empty() {
                    return Err("Give the space a name.".to_owned());
                }
                if name.len() > NAME_MAX {
                    return Err("That name is too long.".to_owned());
                }
                let alias = if !popup.public {
                    None
                } else if popup.alias.trim().trim_start_matches('#').is_empty() {
                    return Err("A public space needs an address.".to_owned());
                } else {
                    Some(parse_alias_local(&popup.alias)?)
                };
                let topic = clean_input(popup.topic.trim());
                Ok((
                    ManageCmd::CreateSpace {
                        request,
                        name,
                        topic: (!topic.is_empty()).then_some(topic),
                        alias,
                    },
                    "Creating the space…",
                ))
            })(),
            Stage::Create => (|| {
                // Nothing that is not text goes to the server as a name or topic.
                let name = clean_input(popup.name.trim());
                if name.is_empty() {
                    return Err("Give the room a name.".to_owned());
                }
                if name.len() > NAME_MAX {
                    return Err("That name is too long.".to_owned());
                }
                let alias = if popup.public {
                    Some(parse_alias_local(&popup.alias)?)
                } else {
                    None
                };
                let topic = clean_input(popup.topic.trim());
                Ok((
                    ManageCmd::Create {
                        request,
                        name,
                        topic: (!topic.is_empty()).then_some(topic),
                        encrypted: alias.is_none() && popup.encrypted,
                        alias,
                    },
                    "Creating the room…",
                ))
            })(),
        };
        match prepared {
            Ok((command, busy)) => {
                self.cancel_user_search();
                self.cancel_dir_search();
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.busy = Some(busy);
                    popup.request = Some(request);
                }
                let offline_reason = self.offline_or_demo_reason();
                if !self.manage(command)
                    && let Some(Modal::New(popup)) = &mut self.modal
                {
                    popup.busy = None;
                    popup.request = None;
                    popup.error = Some(offline_reason.to_owned());
                }
            }
            Err(error) => {
                popup.error = Some(error);
                // The answer may have been lost with a session that ended.
                if past_unknown {
                    self.ask_past_messages();
                }
            }
        }
    }

    fn on_new_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if popup.takes_message() {
            if breaks_line_of_begun(&self.keymap, code, mods) {
                popup.message.insert("\n");
            } else {
                popup.message.handle_key(code, mods, EditKeys::FULL);
            }
            return;
        }
        if popup.busy.is_some() {
            return;
        }
        if popup.stage == Stage::Choose {
            let mut entered = false;
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "input events stand in for the terminal's (crate::input)"
            )]
            match code {
                KeyCode::Enter | KeyCode::Right => {
                    popup.go(Stage::CHOICES[popup.choice]);
                    entered = true;
                }
                // A choice's number; one past the last is no choice.
                KeyCode::Char(c @ '1'..='9')
                    if plain && (c as usize - '1' as usize) < Stage::CHOICES.len() =>
                {
                    popup.choice = c as usize - '1' as usize;
                    popup.go(Stage::CHOICES[popup.choice]);
                    entered = true;
                }
                _ => {}
            }
            if entered && matches!(&self.modal, Some(Modal::New(p)) if p.stage == Stage::Browse) {
                self.init_dir_browse();
            }
            return;
        }
        if popup.stage == Stage::Browse {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "input events stand in for the terminal's (crate::input)"
            )]
            match code {
                KeyCode::Tab => {
                    popup.step(1);
                    return;
                }
                KeyCode::BackTab => {
                    popup.step(-1);
                    return;
                }
                KeyCode::Enter => {
                    self.submit_new();
                    return;
                }
                _ => {
                    if let Some(field) = popup.field_mut()
                        && field.handle_key(code, mods, EditKeys::FULL).changed()
                    {
                        popup.error = None;
                        self.on_dir_search_input_changed();
                    }
                    return;
                }
            }
        }
        if popup.stage == Stage::Preview {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "input events stand in for the terminal's (crate::input)"
            )]
            match code {
                KeyCode::Tab | KeyCode::Down => {
                    popup.step(1);
                    return;
                }
                KeyCode::BackTab | KeyCode::Up => {
                    popup.step(-1);
                    return;
                }
                KeyCode::Left if popup.field_mut().is_none() && plain => {
                    popup.step(-1);
                    return;
                }
                KeyCode::Right if popup.field_mut().is_none() && plain => {
                    popup.step(1);
                    return;
                }
                KeyCode::Enter => {
                    if let Some(btn) = popup.preview_button_at(popup.focus) {
                        self.submit_preview_button(btn);
                    } else if popup.focus + 1 < popup.slots() {
                        popup.step(1);
                    }
                    return;
                }
                _ => {
                    if let Some(field) = popup.field_mut()
                        && field.handle_key(code, mods, EditKeys::FULL).changed()
                    {
                        popup.error = None;
                    }
                    return;
                }
            }
        }
        let search_stage = matches!(popup.stage, Stage::Direct | Stage::Invite);
        if search_stage
            && code == KeyCode::Enter
            && popup.field_mut().is_some()
            && let Some(selected) = popup.user_selected
        {
            self.pick_user_search(selected);
            return;
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Tab | KeyCode::Down => popup.step(1),
            KeyCode::BackTab | KeyCode::Up => popup.step(-1),
            // An invitation goes out from its switch as from its field: what the switch
            // says is in view either way.
            KeyCode::Enter if popup.stage != Stage::Invite && popup.focus + 1 < popup.slots() => {
                popup.step(1);
            }
            KeyCode::Enter => self.submit_new(),
            KeyCode::Left | KeyCode::Right if popup.field_mut().is_none() && plain => {
                popup.flip(popup.focus);
            }
            KeyCode::Char(' ') if popup.field_mut().is_none() && plain => {
                popup.flip(popup.focus);
            }
            _ => {
                if let Some(field) = popup.field_mut()
                    && field.handle_key(code, mods, EditKeys::FULL).changed()
                {
                    popup.error = None;
                    if search_stage {
                        self.on_user_search_input_changed();
                    }
                }
            }
        }
    }

    fn own_server(&self) -> Option<String> {
        self.user_id
            .as_deref()
            .and_then(|id| id.split_once(':'))
            .map(|(_, server)| server.to_owned())
    }

    fn init_dir_browse(&mut self) {
        let default_server = self.own_server();
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.dir_default_server = default_server;
            popup.dir_query.set("");
            popup.dir_server.set("");
            popup.clear_dir_search();
            popup.error = None;
        }
        self.start_dir_search();
    }

    pub(super) fn on_dir_search_input_changed(&mut self) {
        let has_matrix = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let (next_gen, was_debouncing) =
            bump_search_gen(&mut self.dir_search_gen, &mut self.dir_search_debounce);
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        let had_worker_task = (popup.dir_searching || popup.dir_loading_more) && !was_debouncing;
        if popup.stage != Stage::Browse {
            popup.clear_dir_search();
            if has_matrix && had_worker_task {
                self.send_matrix(MatrixCmd::CancelDirectorySearch);
            }
            return;
        }
        popup.clear_dir_search();
        popup.dir_search_gen = Some(next_gen);
        if popup.dir_address().is_some() {
            // Browse offers that room itself; no server's list is asked about it.
            if has_matrix && had_worker_task {
                self.send_matrix(MatrixCmd::CancelDirectorySearch);
            }
            return;
        }
        popup.dir_searching = has_matrix;
        if has_matrix {
            if had_worker_task {
                self.send_matrix(MatrixCmd::CancelDirectorySearch);
            }
            self.dir_search_debounce = Some(Instant::now());
        } else {
            popup.dir_error = Some(offline_reason.to_owned());
        }
    }

    pub(super) fn cancel_dir_search(&mut self) {
        let (_, was_debouncing) =
            bump_search_gen(&mut self.dir_search_gen, &mut self.dir_search_debounce);
        let had_worker_task = match &mut self.modal {
            Some(Modal::New(popup)) => {
                let active = (popup.dir_searching || popup.dir_loading_more) && !was_debouncing;
                popup.clear_dir_search();
                active
            }
            _ => false,
        };
        if had_worker_task && self.worker_live() {
            self.send_matrix(MatrixCmd::CancelDirectorySearch);
        }
    }

    pub fn dir_search_debounce_deadline(&self) -> Option<Instant> {
        search_debounce_deadline(self.dir_search_debounce)
    }

    pub fn tick_dir_search(&mut self) {
        if take_due_search_debounce(&mut self.dir_search_debounce) {
            self.dispatch_armed_dir_search();
        }
    }

    fn start_dir_search(&mut self) {
        let (generation, _) =
            bump_search_gen(&mut self.dir_search_gen, &mut self.dir_search_debounce);
        self.dispatch_dir_search(generation);
    }

    fn dispatch_armed_dir_search(&mut self) {
        self.dir_search_debounce = None;
        let generation = match &self.modal {
            Some(Modal::New(popup)) => popup.dir_search_gen,
            _ => None,
        }
        .unwrap_or(self.dir_search_gen);
        self.dispatch_dir_search(generation);
    }

    fn dispatch_dir_search(&mut self, generation: u64) {
        let has_matrix = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let dispatch = match &mut self.modal {
            Some(Modal::New(popup)) if popup.stage == Stage::Browse && popup.busy.is_none() => {
                popup.clear_dir_search();
                popup.dir_search_gen = Some(generation);
                if popup.dir_address().is_some() {
                    None
                } else if has_matrix {
                    popup.dir_searching = true;
                    let filter = sanitize_line(popup.dir_query.as_str()).trim().to_owned();
                    let server = sanitize_line(popup.dir_server.as_str()).trim().to_owned();
                    Some((filter, (!server.is_empty()).then_some(server)))
                } else {
                    popup.dir_error = Some(offline_reason.to_owned());
                    None
                }
            }
            _ => None,
        };
        if let Some((query, server)) = dispatch {
            self.send_matrix(MatrixCmd::SearchDirectory {
                query,
                server,
                generation,
            });
        }
    }

    /// Asks for the next page of the directory once the end of what is there comes near: by the
    /// highlighted room, or with `by_view` by what is on the screen.
    pub(super) fn maybe_load_more_dir(&mut self, by_view: bool) {
        if !self.worker_live() {
            return;
        }
        let generation = match &mut self.modal {
            Some(Modal::New(popup))
                if popup.stage == Stage::Browse
                    && popup.busy.is_none()
                    && popup.near_dir_end(by_view) =>
            {
                let Some(generation) = popup.dir_search_gen else {
                    return;
                };
                popup.dir_loading_more = true;
                generation
            }
            _ => return,
        };
        self.send_matrix(MatrixCmd::DirectoryNextPage { generation });
    }

    pub(super) fn on_directory_results(&mut self, page: DirectoryPage) {
        let has_matrix = self.worker_live();
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if popup.dir_search_gen != Some(page.generation) {
            return;
        }
        // Nothing on the own server's list: the same words go to matrix.org's, once.
        if !page.append
            && page.rooms.is_empty()
            && has_matrix
            && let Some(query) = popup.dir_fallback_query()
        {
            popup.dir_fallback = Some(DIR_FALLBACK.to_owned());
            popup.dir_searching = true;
            popup.dir_loading_more = false;
            popup.dir_error = None;
            self.send_matrix(MatrixCmd::SearchDirectory {
                query,
                server: Some(DIR_FALLBACK.to_owned()),
                generation: page.generation,
            });
            return;
        }
        popup.dir_searching = false;
        popup.dir_loading_more = false;
        popup.dir_error = None;
        popup.dir_has_more = page.has_more;
        if page.append {
            for room in page.rooms {
                if !popup
                    .dir_results
                    .iter()
                    .any(|existing| existing.room_id == room.room_id)
                {
                    popup.dir_results.push(room);
                }
            }
        } else {
            popup.dir_results = page.rooms;
            popup.dir_place.restart();
        }
    }

    pub(super) fn on_directory_error(&mut self, generation: u64, message: String) {
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if popup.dir_search_gen != Some(generation) {
            return;
        }
        popup.dir_searching = false;
        popup.dir_loading_more = false;
        popup.dir_has_more = false;
        if popup.dir_fallback.is_some() && popup.dir_results.is_empty() {
            // matrix.org could not be asked: the own server's empty list is what is shown,
            // as it would be without the second look.
            popup.dir_fallback = None;
            popup.dir_error = None;
            return;
        }
        popup.dir_error = Some(message);
    }

    pub(super) fn open_joined_room_index(&mut self, index: usize) {
        let Some(room) = self.rooms.get(index) else {
            return;
        };
        let room_id = room.id.clone();
        if self.space.is_some() && !self.space_rooms.contains(&room_id) {
            self.select_space(None);
        }
        self.open_room(index);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    fn preview_dir_entry(&mut self) {
        let entry = match &self.modal {
            Some(Modal::New(popup)) if popup.stage == Stage::Browse => {
                popup.dir_results.get(popup.dir_place.selected).cloned()
            }
            _ => None,
        };
        let Some(entry) = entry else {
            return;
        };
        let target = entry
            .alias
            .clone()
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| entry.room_id.clone());
        let mut names = vec![entry.room_id.as_str()];
        names.extend(entry.alias.as_deref());
        self.preview_from_browse(&names, target, Some(entry.room_id.as_str()), Vec::new());
    }

    /// What the address (or link) in Browse's search field names: a room is shown (opened
    /// when we are in it), a person's profile opens, where a chat with them starts.
    fn show_browse_target(&mut self, target: BrowseTarget) {
        if !self.worker_live() {
            let offline_reason = self.offline_or_demo_reason();
            if let Some(Modal::New(popup)) = &mut self.modal {
                popup.dir_error = Some(offline_reason.to_owned());
            }
            return;
        }
        match target {
            BrowseTarget::Room { target, via } => {
                let room_id = target.starts_with('!').then(|| target.clone());
                self.preview_from_browse(
                    &[target.as_str()],
                    target.clone(),
                    room_id.as_deref(),
                    via,
                );
            }
            BrowseTarget::Person(user_id) => {
                let room_id = self.room_id();
                self.open_user_info(user_id, room_id, None);
            }
        }
    }

    /// Shows a room found in Browse: one we are in opens; any other is previewed, and the
    /// preview's Esc comes back to Browse. `names` are what the room is known by here (id,
    /// address); `via` the servers to ask, to which the server whose list is shown (typed
    /// into Browse, or [`DIR_FALLBACK`]) and the server in the room's id (when known) are
    /// added.
    fn preview_from_browse(
        &mut self,
        names: &[&str],
        target: String,
        room_id: Option<&str>,
        mut via: Vec<String>,
    ) {
        let server_hint = match &self.modal {
            Some(Modal::New(popup)) if popup.stage == Stage::Browse => {
                let typed = sanitize_line(popup.dir_server.as_str()).trim().to_owned();
                if typed.is_empty() {
                    popup.dir_fallback.clone().unwrap_or_default()
                } else {
                    typed
                }
            }
            _ => return,
        };
        if let Some(index) = names.iter().find_map(|name| self.find_joined_room(name)) {
            self.close_manage();
            self.open_joined_room_index(index);
            return;
        }
        // Server names are not case-sensitive.
        if !server_hint.is_empty() && !via.iter().any(|s| s.eq_ignore_ascii_case(&server_hint)) {
            via.push(server_hint);
        }
        if let Some((_, hs)) = room_id.and_then(|id| id.split_once(':'))
            && !via.iter().any(|s| s.eq_ignore_ascii_case(hs))
        {
            via.push(hs.to_owned());
        }
        let request = self.next_request();
        let has_matrix = self.worker_live();
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.go(Stage::Preview);
            Self::prepare_preview_popup(
                popup,
                target.clone(),
                via.clone(),
                true,
                has_matrix.then_some(request),
            );
        }
        if has_matrix {
            self.manage(ManageCmd::Preview {
                request,
                target,
                via,
            });
        }
    }

    /// "Open" in a preview of a room or space we are in: a room opens; a space is
    /// what the room list is narrowed to, or, deeper than the list goes, its info.
    fn open_previewed(&mut self) {
        let Some(Modal::New(popup)) = &self.modal else {
            return;
        };
        let preview = popup.preview.as_ref();
        let room_id = preview.map_or_else(|| popup.preview_target.clone(), |p| p.room_id.clone());
        let room = self
            .find_joined_room(&room_id)
            .or_else(|| self.find_joined_room(&popup.preview_target));
        let listed = self.spaces.iter().position(|space| space.id == room_id);
        let space = preview
            .filter(|p| p.space)
            .map(|p| p.name.clone().unwrap_or_default());
        self.close_manage();
        if let Some(index) = room {
            self.open_joined_room_index(index);
        } else if let Some(at) = listed {
            self.select_space(Some(at));
        } else if let Some(name) = space {
            self.open_space_info(&room_id, &name, None);
        }
    }

    fn submit_preview_button(&mut self, button: PreviewButton) {
        let knock = match button {
            PreviewButton::Cancel => {
                let from_browse = matches!(
                    &self.modal,
                    Some(Modal::New(popup)) if popup.stage == Stage::Preview && popup.preview_from_browse
                );
                if from_browse {
                    if let Some(Modal::New(popup)) = &mut self.modal {
                        popup.go(Stage::Browse);
                    }
                } else {
                    self.close_manage();
                }
                return;
            }
            PreviewButton::Open => return self.open_previewed(),
            PreviewButton::Accept => {
                let room_id = match &self.modal {
                    Some(Modal::New(popup)) => popup
                        .preview
                        .as_ref()
                        .map(|p| p.room_id.clone())
                        .unwrap_or_else(|| popup.preview_target.clone()),
                    _ => return,
                };
                if let Some(room_id) = self
                    .rooms
                    .iter()
                    .find(|r| r.id == room_id && r.kind == RoomKind::Invite)
                    .map(|r| r.id.clone())
                {
                    let request = self.next_request();
                    if let Some(Modal::New(popup)) = &mut self.modal {
                        popup.busy = Some("Joining…");
                        popup.request = Some(request);
                        popup.error = None;
                    }
                    let offline_reason = self.offline_or_demo_reason();
                    if !self.manage(ManageCmd::Join {
                        request,
                        target: room_id,
                        via: Vec::new(),
                    }) && let Some(Modal::New(popup)) = &mut self.modal
                    {
                        popup.busy = None;
                        popup.request = None;
                        popup.error = Some(offline_reason.to_owned());
                    }
                    return;
                }
                false
            }
            PreviewButton::Withdraw => {
                let room_id = match &self.modal {
                    Some(Modal::New(popup)) => popup
                        .preview
                        .as_ref()
                        .map(|p| p.room_id.clone())
                        .unwrap_or_else(|| popup.preview_target.clone()),
                    _ => return,
                };
                let knocked = self
                    .rooms
                    .iter()
                    .position(|r| r.id == room_id && r.kind == RoomKind::Knock);
                let not_now = if !self.worker_live() {
                    Some(self.offline_or_demo_reason())
                } else if knocked.is_none() {
                    Some("Your join request is not in the room list yet; try again in a moment")
                } else {
                    None
                };
                if let Some(why) = not_now {
                    if let Some(Modal::New(popup)) = &mut self.modal {
                        popup.error = Some(why.to_owned());
                    }
                    return;
                }
                self.close_manage();
                return self.ask_to_leave(knocked);
            }
            PreviewButton::Join => false,
            PreviewButton::Knock => true,
        };

        let request = self.next_request();
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if popup.busy.is_some() {
            return;
        }
        let target = popup
            .preview
            .as_ref()
            .and_then(|p| {
                p.canonical_alias
                    .clone()
                    .or_else(|| Some(p.room_id.clone()))
            })
            .unwrap_or_else(|| popup.preview_target.clone());
        let via = popup.preview_via.clone();
        let (command, busy) = if knock {
            let clean = sanitize_line(popup.preview_reason.as_str())
                .trim()
                .to_owned();
            let reason = (!clean.is_empty()).then_some(clean);
            (
                ManageCmd::Knock {
                    request,
                    target,
                    via,
                    reason,
                },
                "Asking to join…",
            )
        } else {
            (
                ManageCmd::Join {
                    request,
                    target,
                    via,
                },
                "Joining…",
            )
        };
        popup.error = None;
        popup.busy = Some(busy);
        popup.request = Some(request);
        let offline_reason = self.offline_or_demo_reason();
        if !self.manage(command)
            && let Some(Modal::New(popup)) = &mut self.modal
        {
            popup.busy = None;
            popup.request = None;
            popup.error = Some(offline_reason.to_owned());
        }
    }

    // ----- room info -----------------------------------------------------------------

    /// Shows the room info for the room at `index`, with `select` selected.
    pub(super) fn open_info(&mut self, index: Option<usize>, select: Option<InfoRow>) {
        if self.modal.is_some() || self.images.viewer_open() {
            return;
        }
        let Some(room) = index.and_then(|index| self.rooms.get(index)) else {
            self.show_toast("No room is open");
            return;
        };
        let mut popup = InfoPopup::new(&room.id, &room.name, room.kind);
        popup.bridged = !room.bridges.is_empty();
        if self.is_demo() {
            popup.details = Some(demo_details(room));
            popup.demo_access();
        }
        let (in_space, can_add) = self.space_context(&room.id);
        popup.set_space_context(in_space, can_add);
        if let Some(row) = select {
            popup.select(row);
        }
        let room_id = room.id.clone();
        self.open_modal(Modal::RoomInfo(Box::new(popup)));
        self.manage(ManageCmd::Info { room_id });
    }

    /// "Decline" at the invitation that is open, "Withdraw" at the request to join: asks as
    /// the row for it in the room's Room info does, and there.
    pub(super) fn ask_to_give_up(&mut self, kind: RoomKind) {
        let there = self.room().is_some_and(|room| room.kind == kind);
        if !there || self.modal.is_some() {
            return;
        }
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; try again once reconnected");
            return;
        }
        self.ask_to_leave(self.open_index());
    }

    /// Room info of the room at `index` with the question whether to leave it, for a button
    /// or a command outside of that window.
    pub(super) fn ask_to_leave(&mut self, index: Option<usize>) {
        self.open_info(index, Some(InfoRow::Leave));
        if matches!(self.modal, Some(Modal::RoomInfo(_))) {
            self.row_asks(Confirm::Leave, By::Outside);
        }
    }

    /// Closes either room popup. What is under way on the server carries on.
    pub(super) fn close_manage(&mut self) {
        if matches!(self.modal, Some(Modal::New(_))) {
            self.cancel_user_search();
            self.cancel_dir_search();
        }
        if matches!(self.modal, Some(Modal::RoomInfo(_))) {
            self.manage(ManageCmd::StopInfo);
        }
        if matches!(self.modal, Some(Modal::New(_) | Modal::RoomInfo(_))) {
            self.modal = None;
            self.bump_modal_gen();
            self.fs_queries.clear_avatar_and_drops();
        }
    }

    /// Esc: one step back. A message that was written goes only when asked twice.
    pub(super) fn manage_escape(&mut self) {
        if self.message_holds_window() || self.escapes_question() {
            return;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal
            && info.pending.is_none()
            && info.busy.is_some()
            && self.fs_queries.avatar_prepare.is_some()
        {
            info.busy = None;
            self.fs_queries.clear_avatar_and_drops();
            return;
        }
        if let Some(Modal::New(popup)) = &mut self.modal
            && popup.busy.is_none()
            && popup.stage == Stage::Preview
            && popup.preview_from_browse
        {
            popup.go(Stage::Browse);
            return;
        }
        let back_to_choose = matches!(
            &self.modal,
            Some(Modal::New(popup))
                if popup.busy.is_none() && !popup.single && popup.stage != Stage::Choose
        );
        if back_to_choose {
            self.cancel_user_search();
            self.cancel_dir_search();
            if let Some(Modal::New(popup)) = &mut self.modal {
                popup.go(Stage::Choose);
            }
            return;
        }
        match &mut self.modal {
            Some(Modal::New(popup)) => {
                let made = popup.made.is_some();
                self.close_manage();
                if made {
                    self.show_toast(CHAT_MADE);
                }
            }
            Some(Modal::RoomInfo(info)) => {
                match std::mem::take(&mut info.on_top) {
                    // The spaces were opened from the join rules: back to those.
                    OnTop::Page(SettingSubview::JoinSpaces { rule, .. }) => {
                        info.error = None;
                        info.on_top = OnTop::Page(join_rule_view(Some(rule)));
                    }
                    OnTop::Page(_) => {
                        self.bump_modal_gen();
                        self.fs_queries.clear_avatar_and_drops();
                    }
                    OnTop::Field(..) | OnTop::Reason(_) | OnTop::Roles(_) => {}
                    OnTop::Nothing if !info.filter.is_empty() => {
                        info.set_filter(String::new());
                    }
                    OnTop::Nothing => self.close_manage(),
                }
            }
            _ => {}
        }
    }

    pub(super) fn on_manage_paste(&mut self, full_text: &str, first_line: &str) {
        let browser = self.platform.is_browser();
        match &mut self.modal {
            // All of it, as into the message box.
            Some(Modal::New(popup)) if popup.takes_message() => {
                popup.message.paste(full_text);
            }
            Some(Modal::New(popup)) if popup.busy.is_none() => {
                let search_stage = matches!(popup.stage, Stage::Direct | Stage::Invite);
                let browse_stage = popup.stage == Stage::Browse;
                if let Some(field) = popup.field_mut()
                    && field.paste(first_line).changed()
                {
                    popup.error = None;
                    if search_stage {
                        self.on_user_search_input_changed();
                    } else if browse_stage {
                        self.on_dir_search_input_changed();
                    }
                }
            }
            Some(Modal::RoomInfo(info)) => {
                if let Some(subview) = info.on_top.page_mut() {
                    if info.busy.is_some() {
                        return;
                    }
                    match subview {
                        SettingSubview::EncryptConfirm {
                            confirm,
                            focus,
                            error,
                        } => {
                            if *focus == 0 && confirm.paste(first_line).changed() {
                                *error = None;
                            }
                        }
                        // In the browser no pasted text names a file, and the field
                        // shows the name of the picture picked: files come through
                        // `on_files`.
                        SettingSubview::Picture { .. } if browser => {}
                        SettingSubview::Picture {
                            path,
                            focus,
                            error,
                            notice,
                            ..
                        } => {
                            if crate::upload::looks_like_dropped_paths(full_text) {
                                let snapshot = path.as_str().to_owned();
                                let cur_focus = *focus;
                                *error = None;
                                *notice = Some("Looking…".to_owned());
                                let id = self.fs_queries.alloc_id();
                                self.fs_queries.drop_single_file =
                                    Some(super::fs_query::PendingDropFile {
                                        id,
                                        started_at: Instant::now(),
                                        modal_gen: self.modal_gen,
                                        target: super::fs_query::DropFileTarget::RoomPicture,
                                        focus: cur_focus,
                                        field_snapshot: snapshot,
                                    });
                                self.dispatch_fs_query(super::fs_query::FsQuery {
                                    id,
                                    kind: super::fs_query::FsQueryKind::DropSingleFile {
                                        target: super::fs_query::DropFileTarget::RoomPicture,
                                        full_text: full_text.to_owned(),
                                        first_line: first_line.to_owned(),
                                    },
                                });
                            } else if *focus == 0 && path.paste(first_line).changed() {
                                *error = None;
                                *notice = None;
                            }
                        }
                        SettingSubview::Addresses {
                            input,
                            focus,
                            error,
                            notice,
                            ..
                        } => {
                            if *focus == 0 && input.paste(first_line).changed() {
                                *error = None;
                                *notice = None;
                            }
                        }
                        SettingSubview::JoinRule { .. }
                        | SettingSubview::JoinSpaces { .. }
                        | SettingSubview::GuestAccess { .. }
                        | SettingSubview::ListConfirm { .. }
                        | SettingSubview::History { .. }
                        | SettingSubview::Permissions { .. }
                        | SettingSubview::UpgradeConfirm { .. } => {}
                    }
                } else if let Some(prompt) = info.on_top.reason_mut() {
                    prompt.reason.paste(first_line);
                } else if let Some((_, edit)) = info.on_top.field_mut() {
                    edit.paste(first_line);
                } else {
                    info.apply_filter(|f| f.paste(first_line));
                }
            }
            _ => {}
        }
    }

    /// After a look around with the wheel, or in a window of a new size, the field that is
    /// open in the room info may be out of sight, and still has the keys. What is done next
    /// brings it back.
    pub(super) fn show_open_field(&mut self, event: &InputEvent) {
        let acts = match event {
            InputEvent::Mouse(mouse) => matches!(mouse.kind, MouseEventKind::Down(_)),
            InputEvent::Scroll { .. } | InputEvent::FocusGained | InputEvent::FocusLost => false,
            InputEvent::Key(key) => key.kind != KeyEventKind::Release,
            InputEvent::Paste(_)
            | InputEvent::Edit { .. }
            | InputEvent::Shell(_)
            | InputEvent::Resize(..) => true,
        };
        if acts
            && let Some(Modal::RoomInfo(info)) = &mut self.modal
            && info.on_top.field().is_some()
        {
            info.reveal = true;
        }
    }

    pub(super) fn on_manage_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if matches!(self.modal, Some(Modal::New(_))) {
            return self.on_new_key(code, mods);
        }
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.on_top.page().is_some() {
            return self.on_setting_view_key(code, mods);
        }
        if let Some(prompt) = info.on_top.reason_mut() {
            if code == KeyCode::Enter && plain {
                self.person_reason_given();
            } else {
                prompt.reason.handle_key(code, mods, EditKeys::FULL);
            }
            return;
        }
        if info.on_top.roles().is_some() {
            if code == KeyCode::Enter && plain {
                self.person_role_chosen();
            }
            return;
        }
        if let Some((_, edit)) = info.on_top.field_mut() {
            if code == KeyCode::Enter {
                self.submit_edit();
            } else {
                edit.handle_key(code, mods, EditKeys::FULL);
            }
            return;
        }
        let row = info.current();
        // While the selected row is out of view for a filter that nobody matches,
        // the keys that would act on it edit the filter.
        let blind = info.typing_blind();
        let nobody = info.guard.nobody();
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Left | KeyCode::Right
                if matches!(row, Some(InfoRow::Notify | InfoRow::ImagePack(_)))
                    && plain
                    && !blind =>
            {
                if let Some(row) = row
                    && self.row_key_counts()
                {
                    self.info_activate(row, if code == KeyCode::Left { -1 } else { 1 });
                }
            }
            KeyCode::Left if row == Some(InfoRow::SettingsToggle) && plain && !blind => {
                if info.settings_open {
                    info.show_settings(false);
                    info.error = None;
                    info.notice = None;
                }
            }
            KeyCode::Right if row == Some(InfoRow::SettingsToggle) && plain && !blind => {
                if !info.settings_open {
                    info.show_settings(true);
                    info.error = None;
                    info.notice = None;
                    self.ask_access();
                }
            }
            // While a member filter is typed, a space belongs to it.
            KeyCode::Char(' ')
                if matches!(
                    row,
                    Some(
                        InfoRow::SettingsToggle
                            | InfoRow::Setting(RoomSetting::Direct | RoomSetting::Directory)
                            | InfoRow::ImagePack(_)
                    )
                ) && plain
                    && info.filter.is_empty() =>
            {
                if let Some(row) = row
                    && self.row_key_counts()
                {
                    self.info_activate(row, 0);
                }
            }
            // Not on a row that is out of view behind a filter nobody matches.
            KeyCode::Enter if !blind => {
                if let Some(row) = row
                    && self.row_key_counts()
                {
                    self.info_activate(row, 0);
                }
            }
            // Meant for the row that is gone, and no text for the filter.
            KeyCode::Delete if nobody && plain => {}
            KeyCode::Char(' ') if nobody && plain && info.filter.is_empty() => {}
            KeyCode::Delete if matches!(row, Some(InfoRow::Member(_))) && plain && !blind => {
                self.remove_or_unban_member()
            }
            KeyCode::Delete if matches!(row, Some(InfoRow::Child(_))) && plain && !blind => {
                self.remove_child()
            }
            KeyCode::Char(' ')
                if matches!(row, Some(InfoRow::Child(_))) && plain && info.filter.is_empty() =>
            {
                if self.row_key_counts() {
                    self.toggle_child_suggested();
                }
            }
            KeyCode::Delete if matches!(row, Some(InfoRow::KnockRequest(_))) && plain && !blind => {
                self.person_pressed(PersonStep::Decline)
            }
            // Keep App::binds in step with any Ctrl/Alt/F-key chord handled here.
            KeyCode::Char('i')
                if mods == KeyModifiers::ALT && matches!(row, Some(InfoRow::Member(_))) =>
            {
                self.toggle_ignore_member();
            }
            KeyCode::Char('b')
                if mods == KeyModifiers::ALT
                    && !blind
                    && matches!(row, Some(InfoRow::Member(_) | InfoRow::KnockRequest(_))) =>
            {
                self.ban_or_decline_for_good();
            }
            KeyCode::Char('r')
                if mods == KeyModifiers::ALT && matches!(row, Some(InfoRow::Member(_))) =>
            {
                self.person_pressed(PersonStep::Role);
            }
            _ => {
                let keys = EditKeys {
                    arrows: !info.row_has_arrows(),
                    home_end: false,
                    delete: blind
                        || !matches!(
                            row,
                            Some(InfoRow::Member(_) | InfoRow::KnockRequest(_) | InfoRow::Child(_))
                        ),
                    kill_to_end: true,
                };
                info.apply_filter(|f| f.handle_key(code, mods, keys));
            }
        }
    }

    fn manage_click(&mut self, click: Click) {
        match click {
            Click::Stage(stage) => self.open_new(stage),
            Click::Slot(slot) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && slot < popup.slots()
                {
                    if popup.stage == Stage::Choose {
                        popup.choice = slot;
                    } else {
                        popup.focus = slot;
                    }
                }
            }
            Click::Flip(slot) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.busy.is_none()
                    && slot < popup.slots()
                {
                    popup.focus = slot;
                    popup.flip(slot);
                }
            }
            Click::Submit => match &mut self.modal {
                Some(Modal::RoomInfo(info)) if info.on_top.reason().is_some() => {
                    self.person_reason_given();
                }
                Some(Modal::New(popup)) if popup.busy.is_none() => {
                    // The invitation's button is no slot of its own.
                    if popup.stage != Stage::Invite {
                        popup.focus = popup.slots() - 1;
                    }
                    self.submit_new();
                }
                _ => {}
            },
            Click::BrowseRow(index) => {
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.stage == Stage::Browse
                    && popup.busy.is_none()
                    && index < popup.dir_results.len()
                {
                    popup.dir_place.selected = index;
                    self.preview_dir_entry();
                }
            }
            Click::BrowseAddress => {
                let address = match &self.modal {
                    Some(Modal::New(popup))
                        if popup.stage == Stage::Browse && popup.busy.is_none() =>
                    {
                        popup.dir_address()
                    }
                    _ => None,
                };
                if let Some(target) = address {
                    self.show_browse_target(target);
                }
            }
            Click::PreviewBtn(index) => {
                let btn = match &mut self.modal {
                    Some(Modal::New(popup))
                        if popup.stage == Stage::Preview && popup.busy.is_none() =>
                    {
                        let btn = popup.preview_buttons().get(index).copied();
                        if btn.is_some() {
                            popup.focus = usize::from(popup.preview_has_reason()) + index;
                        }
                        btn
                    }
                    _ => None,
                };
                if let Some(btn) = btn {
                    self.submit_preview_button(btn);
                }
            }
            Click::Row(index) | Click::Step(index, _) | Click::Select(index) => {
                let Some(Modal::RoomInfo(info)) = &self.modal else {
                    return;
                };
                let Some(row) = info.rows().get(index).copied() else {
                    return;
                };
                if !info.on_top.leaves_the_rows() {
                    return;
                }
                // Also where it only highlights the row: the next key acts on that.
                if !self.row_click_counts(Some(index)) {
                    return;
                }
                let Some(Modal::RoomInfo(info)) = &mut self.modal else {
                    return;
                };
                info.clear_subprompts();
                info.point_at(index);
                let step = if let Click::Step(_, step) = click {
                    step
                } else {
                    0
                };
                if !matches!(click, Click::Select(_)) {
                    self.info_activate(row, step);
                }
            }
            Click::MemberChat => {
                if let Some(Modal::RoomInfo(info)) = &self.modal
                    && let Some(row @ InfoRow::Member(_)) = info.current()
                {
                    self.open_member_direct_chat(row);
                }
            }
            Click::MemberRemove => self.person_pressed(PersonStep::Remove),
            Click::MemberBan => self.person_pressed(PersonStep::Ban),
            Click::MemberUnban => self.person_pressed(PersonStep::Unban),
            Click::MemberRole => self.person_pressed(PersonStep::Role),
            Click::RoleOption(index) => self.person_role_picked(index),
            Click::MemberIgnore => self.toggle_ignore_member(),
            Click::KnockAccept => {
                if self.row_click_counts(None) {
                    self.person_pressed(PersonStep::Accept);
                }
            }
            Click::KnockDecline => self.person_pressed(PersonStep::Decline),
            Click::KnockBan => self.person_pressed(PersonStep::BanKnock),
            Click::Favourite => self.toggle_room_tag(false),
            Click::LowPriority => self.toggle_room_tag(true),
            // The name above the messages is the open room's, wherever the focus is.
            Click::OpenInfo => {
                self.open_info(self.open_index(), None);
            }
            Click::SettingChoice(idx) => self.on_setting_choice(idx),
            Click::SettingSlot(slot) => self.on_setting_slot(slot),
            Click::AddressRow(idx) => {
                // The next key acts on the row.
                if !self.row_click_counts(Some(idx)) {
                    return;
                }
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && let Some(SettingSubview::Addresses {
                        selected,
                        error,
                        notice,
                        ..
                    }) = info.on_top.page_mut()
                {
                    *selected = idx;
                    info.address_guard.chosen(idx);
                    *error = None;
                    *notice = None;
                    self.asking.withdraw();
                }
            }
            Click::AddressMakeMain(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.make_main_alias_at(idx);
                }
            }
            Click::AddressPublishAlt(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.publish_alt_alias_at(idx);
                }
            }
            Click::AddressUnpublish(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.unpublish_alias_at(idx);
                }
            }
            Click::AddressDeleteLocal(idx) => {
                if self.row_click_counts(Some(idx)) {
                    self.delete_local_alias_at(idx);
                }
            }
            Click::AddToSpace => self.add_target_room_to_space(),
            // Asked in the room's info, as leaving is.
            Click::RemoveFromSpace => {
                self.open_info(self.target_room(), Some(InfoRow::RemoveFromSpace));
            }
            Click::AddRoomToSpace => self.add_room_to_selected_space(),
            Click::ChildOpen => {
                if let Some(Modal::RoomInfo(info)) = &self.modal
                    && info.busy.is_none()
                    && let Some(row @ InfoRow::Child(_)) = info.current()
                {
                    self.open_child(row);
                }
            }
            Click::ChildSuggest => {
                if self.row_click_counts(None) {
                    self.toggle_child_suggested();
                }
            }
            Click::ChildRemove => self.remove_child(),
            Click::PermSet(row_idx, level) => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.busy.is_none()
                    && info.setting_editable(RoomSetting::Permissions)
                    && let Some(action) = PermAction::ALL.get(row_idx).copied()
                    && let Some(SettingSubview::Permissions {
                        draft,
                        selected,
                        error,
                    }) = info.on_top.page_mut()
                {
                    *selected = row_idx;
                    action.set(&mut draft.next, level);
                    *error = None;
                }
            }
        }
    }

    fn toggle_room_tag(&mut self, low_priority: bool) {
        let Some(room) = self.target_room().and_then(|index| self.rooms.get(index)) else {
            self.show_toast("No room is open");
            return;
        };
        if room.is_pending() {
            self.show_toast(room.kind.pending_hint());
            return;
        }
        let room_id = room.id.clone();
        let command = if low_priority {
            ManageCmd::SetLowPriority {
                room_id,
                on: room.kind != RoomKind::LowPriority,
            }
        } else {
            ManageCmd::SetFavourite {
                room_id,
                on: room.kind != RoomKind::Favourite,
            }
        };
        let offline_reason = self.offline_or_demo_reason();
        if !self.manage(command) {
            self.show_toast(offline_reason);
        }
    }

    /// Does what the row is for. `step` is the direction for rows with a value to
    /// change; 0 for Enter or a click.
    fn info_activate(&mut self, row: InfoRow, step: i8) {
        self.check_question();
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        info.error = None;
        info.notice = None;
        let room_id = info.room_id.clone();
        // Nothing is changed, shown as changed or asked about where there is no
        // account to do it with.
        let sends = !matches!(
            row,
            InfoRow::Name
                | InfoRow::OwnName
                | InfoRow::Topic
                | InfoRow::Invite
                | InfoRow::Pinned
                | InfoRow::Gallery
                | InfoRow::SettingsToggle
                | InfoRow::Member(_)
                // The demo changes its own space.
                | InfoRow::AddToSpace
                | InfoRow::RemoveFromSpace
                | InfoRow::AddChild
                | InfoRow::Child(_)
        ) && !matches!(row, InfoRow::Setting(s) if s != RoomSetting::Direct);
        if sends && !connected {
            return self.refuse(offline_reason);
        }
        let (command, pending, busy) = match row {
            InfoRow::Favourite | InfoRow::LowPriority => {
                let low_priority = row == InfoRow::LowPriority;
                let on = !info.details.as_ref().map_or(
                    if low_priority {
                        info.kind == RoomKind::LowPriority
                    } else {
                        info.kind == RoomKind::Favourite
                    },
                    |details| {
                        if low_priority {
                            details.low_priority
                        } else {
                            details.favourite
                        }
                    },
                );
                // Shown at once; the server's answer corrects it if need be.
                if let Some(details) = &mut info.details {
                    if low_priority {
                        details.low_priority = on;
                        if on {
                            details.favourite = false;
                        }
                    } else {
                        details.favourite = on;
                        if on {
                            details.low_priority = false;
                        }
                    }
                }
                let (cmd, change) = if low_priority {
                    (
                        ManageCmd::SetLowPriority { room_id, on },
                        Change::LowPriority(on),
                    )
                } else {
                    (
                        ManageCmd::SetFavourite { room_id, on },
                        Change::Favourite(on),
                    )
                };
                (cmd, Pending::Change(change), "Saving…")
            }
            InfoRow::Notify => {
                let Some(details) = &mut info.details else {
                    return;
                };
                let levels = NotifyLevel::ALL;
                let at = levels
                    .iter()
                    .position(|level| Some(*level) == details.notify)
                    .unwrap_or(0) as isize;
                let step = if step < 0 { -1 } else { 1 };
                let level = levels[(at + step).rem_euclid(levels.len() as isize) as usize];
                details.notify = Some(level);
                (
                    ManageCmd::SetNotify { room_id, level },
                    Pending::Change(Change::Notify),
                    "Saving…",
                )
            }
            InfoRow::Name | InfoRow::OwnName | InfoRow::Topic => {
                let current = info
                    .details
                    .as_ref()
                    .map_or(String::new(), |details| match row {
                        InfoRow::Name => details.name.clone(),
                        InfoRow::OwnName => details.own_display_name.clone().unwrap_or_default(),
                        InfoRow::Topic
                        | InfoRow::Favourite
                        | InfoRow::LowPriority
                        | InfoRow::Pinned
                        | InfoRow::Gallery
                        | InfoRow::Notify
                        | InfoRow::Invite
                        | InfoRow::AddToSpace
                        | InfoRow::RemoveFromSpace
                        | InfoRow::Leave
                        | InfoRow::KnockRequest(_)
                        | InfoRow::AddChild
                        | InfoRow::Child(_)
                        | InfoRow::ImagePack(_)
                        | InfoRow::SettingsToggle
                        | InfoRow::Setting(_)
                        | InfoRow::Member(_) => crate::text::sanitize_line(&details.topic),
                    });
                // A name stops where sending would refuse it.
                let limit = if row == InfoRow::Topic {
                    FIELD_MAX
                } else {
                    NAME_MAX
                };
                info.on_top = OnTop::Field(row, LineEdit::with_text(current).with_max_bytes(limit));
                // Its row may be out of sight, after a look around with the wheel.
                info.reveal = true;
                return;
            }
            InfoRow::Pinned => return self.open_pinned_of(&room_id),
            InfoRow::Gallery => return self.open_gallery_of(&room_id),
            InfoRow::Invite => return self.open_new(Stage::Invite),
            InfoRow::Leave => {
                let way = WayOut::from(info.kind);
                if !self.row_pressed(Confirm::Leave) {
                    return;
                }
                (ManageCmd::Leave { room_id }, Pending::Leave, way.busy())
            }
            InfoRow::KnockRequest(_) => return self.person_pressed(PersonStep::Accept),
            InfoRow::AddToSpace => return self.add_to_space_from_info(),
            InfoRow::RemoveFromSpace => {
                let Some(space) = &info.in_space else {
                    return;
                };
                if !space.can_edit {
                    let why = format!("You are not allowed to take rooms out of {}.", space.name);
                    return self.refuse(why);
                }
                let question = Confirm::RemoveFromSpace(space.id.clone());
                if self.row_pressed(question) {
                    self.remove_from_selected_space();
                }
                return;
            }
            InfoRow::AddChild => return self.add_child_from_info(),
            InfoRow::Child(_) => return self.open_child(row),
            InfoRow::ImagePack(idx) => {
                let Some(pack) = info
                    .details
                    .as_mut()
                    .and_then(|d| d.image_packs.get_mut(idx))
                else {
                    return;
                };
                let next = !pack.is_enabled_globally;
                pack.is_enabled_globally = next;
                let state_key = pack.state_key.clone();
                self.send_matrix(MatrixCmd::SetImagePackEnabledGlobally {
                    room_id,
                    state_key,
                    enabled: next,
                });
                return;
            }
            InfoRow::SettingsToggle => {
                info.show_settings(!info.settings_open);
                if info.settings_open {
                    self.ask_access();
                }
                return;
            }
            InfoRow::Setting(RoomSetting::Direct) => {
                let Some(details) = &mut info.details else {
                    return;
                };
                let next = !details.direct;
                details.direct = next;
                (
                    ManageCmd::SetDirect {
                        room_id,
                        direct: next,
                    },
                    Pending::Change(Change::Direct(next)),
                    "Saving…",
                )
            }
            InfoRow::Setting(setting) => return self.activate_room_setting(setting),
            InfoRow::Member(_) => {
                return self.open_user_info_from_room_member(row);
            }
        };
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.wait_for(pending, busy);
        }
        self.manage(command);
    }

    /// Fast direct-chat shortcut from Room Info's `" chat "` pill.
    fn open_member_direct_chat(&mut self, row: InfoRow) {
        let own = self.user_id.clone();
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let request = self.next_request();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() || !info.on_top.leaves_the_rows() {
            return;
        }
        info.error = None;
        if !connected {
            return self.refuse(offline_reason);
        }
        let Some(member) = info.member(row) else {
            return;
        };
        if member.own || own.as_deref() == Some(&member.user_id) {
            return self.refuse("That is you.");
        }
        let user_id = member.user_id.clone();
        let question = Confirm::NewChat(user_id.clone());
        if self.row_question() == Some(&question) {
            if self.row_pressed(question) {
                self.start_chat_with(&user_id);
            }
            return;
        }
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        info.wait_for(Pending::Chat(request), "Opening the chat…");
        self.manage(ManageCmd::DirectChat {
            request,
            user_id,
            create: false,
        });
    }

    /// Del on a member: lets a banned one back in, or removes them.
    fn remove_or_unban_member(&mut self) {
        let banned = matches!(
            &self.modal,
            Some(Modal::RoomInfo(info))
                if info.selected_member().is_some_and(|member| member.banned)
        );
        self.person_pressed(match banned {
            true => PersonStep::Unban,
            false => PersonStep::Remove,
        });
    }

    /// Alt-B on a member, or on a request to join.
    fn ban_or_decline_for_good(&mut self) {
        let asks = matches!(
            &self.modal,
            Some(Modal::RoomInfo(info)) if info.selected_knock_request().is_some()
        );
        self.person_pressed(match asks {
            true => PersonStep::BanKnock,
            false => PersonStep::Ban,
        });
    }

    fn toggle_ignore_member(&mut self) {
        let ignored = matches!(
            &self.modal,
            Some(Modal::RoomInfo(info)) if info
                .selected_member()
                .is_some_and(|member| self.ignored_users.contains(&member.user_id))
        );
        self.person_pressed(match ignored {
            true => PersonStep::Unignore,
            false => PersonStep::Ignore,
        });
    }

    /// Enter while the name or topic is being typed.
    fn submit_edit(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some((row, text)) = info.on_top.field() else {
            return;
        };
        let text = clean_input(text.trim());
        let room_id = info.room_id.clone();
        let unchanged = info.details.as_ref().is_some_and(|details| match row {
            InfoRow::Name => details.name == text,
            InfoRow::OwnName => {
                crate::text::sanitize_line(details.own_display_name.as_deref().unwrap_or(""))
                    == text
            }
            InfoRow::Topic
            | InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Notify
            | InfoRow::Invite
            | InfoRow::AddToSpace
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::KnockRequest(_)
            | InfoRow::AddChild
            | InfoRow::Child(_)
            | InfoRow::ImagePack(_)
            | InfoRow::SettingsToggle
            | InfoRow::Setting(_)
            | InfoRow::Member(_) => crate::text::sanitize_line(&details.topic) == text,
        });
        if unchanged {
            info.on_top = OnTop::Nothing;
            return;
        }
        let (command, change) = match room_text_change(row, room_id, text) {
            Ok(change) => change,
            Err(error) => {
                info.error = Some(error.to_owned());
                return;
            }
        };
        info.on_top = OnTop::Nothing;
        if !connected {
            info.error = Some(offline_reason.to_owned());
            return;
        }
        info.error = None;
        info.wait_for(Pending::Change(change), "Saving…");
        self.manage(command);
    }

    // ----- answers from the worker ---------------------------------------------------

    fn finish_open_or_knock(
        &mut self,
        request: u64,
        result: Result<String, String>,
        fallback_toast: &str,
        open_toast: Option<&str>,
    ) {
        // What the preview said: a space is not in the room list once we are in it.
        let space = matches!(
            &self.modal,
            Some(Modal::New(popup)) if popup.request == Some(request)
                && popup.preview.as_ref().is_some_and(|preview| preview.space)
        );
        // The first message goes on being typed until the chat opens (`open_made_chat`).
        let mut waits = false;
        let asked = match &mut self.modal {
            Some(Modal::New(popup)) if popup.request == Some(request) => {
                match &result {
                    Ok(room_id) if popup.takes_message() => {
                        popup.request = None;
                        popup.made = Some((room_id.clone(), Instant::now()));
                        waits = true;
                    }
                    Ok(_) | Err(_) => popup.stop_waiting(),
                }
                true
            }
            Some(Modal::RoomInfo(info)) => info.answered(Pending::Chat(request)),
            _ => false,
        };
        match (result, asked) {
            (Ok(_), true) if waits => self.open_pending_room(),
            (Ok(room_id), true) => {
                self.close_manage();
                if space {
                    // Joined, it is selected once the list of spaces has it; asked
                    // to join, it waits in the room list as a request does.
                    self.manage.pending_space = Some((room_id.clone(), Instant::now()));
                    self.select_pending_space();
                }
                self.manage.record_pending_open(room_id);
                self.open_pending_room();
                if let Some(toast) = open_toast {
                    self.show_toast(toast);
                }
            }
            (Ok(_), false) => self.show_toast(fallback_toast),
            (Err(error), true) => match &mut self.modal {
                Some(Modal::New(popup)) => popup.error = Some(error),
                Some(Modal::RoomInfo(info)) => info.error = Some(error),
                _ => {}
            },
            (Err(error), false) => self.show_toast(error),
        }
    }

    pub(super) fn on_manage(&mut self, event: ManageEvent) {
        match event {
            ManageEvent::Opened { request, result } => {
                if self.on_user_info_manage_opened(request, &result)
                    || self.on_followed(request, &result)
                    || self.on_upgraded(request, &result)
                {
                    return;
                }
                self.finish_open_or_knock(request, result, CHAT_MADE, None);
            }
            ManageEvent::Knocked { request, result } => {
                self.finish_open_or_knock(
                    request,
                    result,
                    "Join request sent",
                    Some("Join request sent"),
                );
            }
            ManageEvent::Preview { request, result } => {
                let mut membership_override = None;
                if let Ok(ref preview) = result
                    && preview.membership == PreviewMembership::None
                {
                    // A space we are in is among the spaces, not the rooms.
                    let space = self.spaces.iter().any(|space| space.id == preview.room_id);
                    membership_override = self
                        .rooms
                        .iter()
                        .find(|r| r.id == preview.room_id)
                        .map(|r| match r.kind {
                            RoomKind::Invite => PreviewMembership::Invited,
                            RoomKind::Knock => PreviewMembership::Knocked,
                            RoomKind::Favourite
                            | RoomKind::Person
                            | RoomKind::Room
                            | RoomKind::LowPriority => PreviewMembership::Joined,
                        })
                        .or(space.then_some(PreviewMembership::Joined));
                }
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.stage == Stage::Preview
                    && popup.preview_request == Some(request)
                {
                    popup.preview_loading = false;
                    popup.preview_request = None;
                    match result {
                        Ok(mut preview) => {
                            if let Some(m) = membership_override {
                                preview.membership = m;
                            }
                            popup.preview = Some(*preview);
                            popup.error = None;
                            popup.focus = popup.default_preview_focus();
                        }
                        Err(error) => {
                            popup.preview = None;
                            popup.error = Some(error);
                            popup.focus = popup.default_preview_focus();
                        }
                    }
                }
            }
            ManageEvent::NoDirectChat { request, user_id } => {
                if self.on_user_info_no_direct_chat(request, &user_id) {
                    return;
                }
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.answered(Pending::Chat(request))
                {
                    // The question belongs to that person's row, wherever the
                    // selection went meanwhile. Gone from the list: nothing to ask.
                    let row = info.rows().into_iter().find(
                        |row| matches!(info.member(*row), Some(member) if member.user_id == user_id),
                    );
                    if let Some(row) = row {
                        info.select(row);
                        self.row_asks(Confirm::NewChat(user_id), By::Itself);
                    }
                }
            }
            ManageEvent::Left {
                room_id,
                way,
                result,
            } => {
                let shown = match &mut self.modal {
                    Some(Modal::RoomInfo(info)) if info.room_id == room_id => {
                        info.answered(Pending::Leave);
                        true
                    }
                    _ => false,
                };
                match result {
                    Ok(()) => {
                        // The room list may have dropped the room already.
                        let name = match &self.modal {
                            Some(Modal::RoomInfo(info)) if shown => Some(info.name.clone()),
                            _ => self
                                .rooms
                                .iter()
                                .find(|room| room.id == room_id)
                                .map(|room| room.name.clone()),
                        };
                        if shown {
                            self.close_manage();
                        }
                        self.show_toast(way.worked(name.as_deref()));
                    }
                    Err(error) => match &mut self.modal {
                        Some(Modal::RoomInfo(info)) if shown => info.error = Some(error),
                        _ => self.show_toast(error),
                    },
                }
            }
            ManageEvent::Done {
                room_id,
                change,
                result,
            } => self.on_change_done(&room_id, change, Pending::Change(change), result),
            ManageEvent::StepDone {
                request,
                room_id,
                change,
                result,
            } => self.on_change_done(&room_id, change, Pending::Step(request), result),
            ManageEvent::SpaceCreated { request, result } => {
                self.on_space_created(request, result);
            }
            ManageEvent::SpaceEdited {
                request,
                space_id,
                child_id,
                edit,
                result,
            } => self.on_space_edited(request, &space_id, &child_id, edit, result),
            ManageEvent::PastMessages { request, past } => {
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.answer_past(request, past);
                }
                // The field may have been filled in from the start.
                self.check_person();
            }
            ManageEvent::PersonChecked { request, doubt } => {
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.answer_check(request, doubt);
                }
            }
            ManageEvent::Invited {
                request,
                room_id,
                user_id,
                change,
                result,
            } => self.on_invited(request, &room_id, &user_id, change, result),
            ManageEvent::Gone { room_id } => self.info_gone(&room_id),
            ManageEvent::Access {
                request,
                room_id,
                listed,
                guests,
            } => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.room_id == room_id
                {
                    info.answer_access(request, listed, guests);
                }
            }
            ManageEvent::Info { room_id, result } => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.room_id == room_id
                {
                    match result {
                        Ok(details) => info.set_details(*details),
                        // What is shown stays, with the reason it may be out of date.
                        Err(error) => info.error = Some(error),
                    }
                }
            }
        }
    }

    /// Someone was invited, or not: from the invitation's popup, or by accepting their
    /// request to join.
    fn on_invited(
        &mut self,
        request: u64,
        room_id: &str,
        user_id: &str,
        change: Change,
        result: Result<PastShared, InviteFailed>,
    ) {
        let result = result.map_err(|failed| InviteFailed {
            text: failed.told(self.keymap.label_for(Action::RoomInfo)),
            look: false,
            ..failed
        });
        let accepted = change == Change::AcceptKnock;
        let done = match &result {
            Ok(past) => invited_text(accepted, *past),
            Err(_) => "",
        };
        /// What the room is called may take no more of a line than this.
        const ROOM_WIDTH: usize = 32;
        // Too much depends on these for a note that is gone after a moment. They are told
        // away from where the person and the room were named, so these come first.
        let to_be_read = match &result {
            Ok(PastShared::Changed) => Some(done),
            Err(failed) if failed.to_be_read => Some(failed.text.as_str()),
            Ok(_) | Err(_) => None,
        }
        .map(|text| match self.name_of(room_id) {
            Some(room) => {
                let room = crate::text::truncate(&crate::text::sanitize_line(&room), ROOM_WIDTH);
                format!("{user_id} · {room}: {text}")
            }
            None => format!("{user_id}: {text}"),
        });
        // The next request to join can be accepted before the answer about this one is in.
        // Put the outcome first so narrow status lines keep it visible beside a long user ID.
        let done = if accepted {
            format!("{done} · {user_id}")
        } else {
            done.to_owned()
        };
        // The popup that waits for this very invitation; one closed and opened again since is
        // about another, be it of the same person.
        if let Some(Modal::New(popup)) = &mut self.modal
            && popup.stage == Stage::Invite
            && popup.busy.is_some()
            && popup.request == Some(request)
        {
            match result {
                Ok(past) => {
                    let without = if past != PastShared::No {
                        None
                    } else if popup.share_offered() && popup.share_past {
                        Some(invited_without_text(accepted, true))
                    } else if popup.holds_past_back() {
                        Some(invited_without_text(accepted, false))
                    } else {
                        None
                    };
                    let shown = match without {
                        Some(text) if accepted => format!("{text} · {user_id}"),
                        Some(text) => text.to_owned(),
                        None => done,
                    };
                    self.modal = None;
                    match to_be_read {
                        Some(text) => self.open_note(&text),
                        None => self.show_toast(shown),
                    }
                }
                // It stays open, to correct a mistake or to invite without past messages.
                Err(failed) => {
                    popup.busy = None;
                    popup.request = None;
                    popup.error = Some(failed.text);
                    if let Some(doubt) = failed.doubt {
                        popup.set_doubt(user_id.to_owned(), doubt);
                    }
                    if failed.sharing && popup.share_offered() {
                        popup.focus = NewPopup::SHARE;
                    }
                }
            }
            return;
        }
        // The room's info, where this person was let in and nothing else since.
        let asked_here = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.answered(Pending::Accept(request)),
            _ => false,
        };
        // A request to join has no switch to turn off. So the invitation's popup takes over,
        // with the person filled in and the switch under the cursor.
        if asked_here
            && let Err(failed) = &result
            && failed.sharing
        {
            self.open_new_with(Stage::Invite, |popup| {
                popup.user.set(user_id);
                popup.join_request = Some(user_id.to_owned());
                popup.past = Some(PastMessages::Shareable);
                popup.focus = NewPopup::SHARE;
                popup.error = Some(failed.text.clone());
                if let Some(doubt) = &failed.doubt {
                    popup.set_doubt(user_id.to_owned(), doubt.clone());
                }
            });
            if matches!(self.modal, Some(Modal::New(_))) {
                return;
            }
        }
        match (to_be_read, result) {
            // In place of the room's info, which has a few lines for it and does not scroll.
            (Some(text), _) if asked_here => {
                self.close_manage();
                self.open_note(&text);
            }
            (Some(text), _) => self.tell_until_read(&text),
            (None, Ok(_)) => self.show_toast(done),
            (None, Err(failed)) if asked_here && matches!(self.modal, Some(Modal::RoomInfo(_))) => {
                self.setting_view_error(failed.text);
                // What was shown ahead of the answer is not true; look again.
                self.manage(ManageCmd::Info {
                    room_id: room_id.to_owned(),
                });
            }
            (None, Err(failed)) => self.show_toast(format!("{user_id}: {}", failed.text)),
        }
    }

    /// No window, viewer or help page is in the way of another one.
    fn nothing_open(&self) -> bool {
        self.modal.is_none() && !self.help_open && !self.images.viewer_open() && !self.video_open()
    }

    /// Opens a window with `text` that stays until it is closed, in place of the one that is
    /// open.
    fn open_note(&mut self, text: &str) {
        self.composer.set_selection(None);
        // It names a person, by what a server calls them.
        let text = crate::text::sanitize_line(text);
        self.bump_modal_gen();
        self.modal = Some(Modal::Toast(ToastPopup::unasked(text)));
        self.dirty = true;
    }

    /// Something that has to be read waits, and could be read now: the status line says so, and
    /// opens it ([`Action::ReadNotice`]).
    pub(crate) fn notice_waits(&self) -> bool {
        !self.tell_later.is_empty() && self.nothing_open()
    }

    /// The user wants to read what waits, whatever is typed: that stays where it is.
    pub(super) fn read_notice(&mut self) {
        if self.nothing_open()
            && let Some(text) = self.tell_later.pop_front()
        {
            self.open_modal(Modal::Toast(ToastPopup::new(text)));
        }
    }

    /// [`Self::open_note`] at the next moment that suits. Over something that is typed the
    /// window would take the next keys, and while another one is open, its place: so this is a
    /// toast then, the status line announces it, and the window comes after it.
    pub(super) fn tell_until_read(&mut self, text: &str) {
        if self.nothing_open() && !self.verify.typing() && !self.something_typed() {
            self.open_note(text);
            return;
        }
        let text = crate::text::sanitize_line(text);
        self.show_toast(text.as_str());
        if !self.tell_later.contains(&text) {
            self.tell_later.push_back(text);
        }
        // Each is the answer to something the user did, or comes once a session: there are no
        // more than a few.
        if self.tell_later.len() > TELL_LATER_MAX {
            self.tell_later.pop_front();
        }
    }

    /// One after the other, each in a window of its own.
    pub(super) fn tell_later_tick(&mut self) {
        if !self.tell_later.is_empty()
            && !self.verify.typing()
            && !self.something_typed()
            && self.nothing_open()
            && let Some(text) = self.tell_later.pop_front()
        {
            self.open_note(&text);
        }
    }

    /// `answer` ends the wait for it, in the window that has one.
    pub(super) fn on_change_done(
        &mut self,
        room_id: &str,
        change: Change,
        answer: Pending,
        result: Result<(), String>,
    ) {
        let done = match change {
            // This and accepting a request to join are told by `on_invited`.
            Change::Invite => invited_text(false, PastShared::No),
            Change::Kick => "Removed from the room",
            Change::Ban => "Banned from the room",
            Change::Unban => "Unbanned",
            Change::SetRole => "Role updated",
            Change::AcceptKnock => invited_text(true, PastShared::No),
            Change::DeclineKnock => "Join request declined",
            Change::BanKnock => "Declined and banned",
            Change::Name => "Room renamed",
            Change::OwnName => "Name in room updated",
            Change::Topic => "Topic changed",
            Change::Favourite(true) => "Added to favourites",
            Change::Favourite(false) => "Removed from favourites",
            Change::LowPriority(true) => "Marked low priority",
            Change::LowPriority(false) => "Removed from low priority",
            Change::Notify => "",
            Change::JoinRule => "Who can join updated",
            Change::GuestAccess(_) => "Guest access updated",
            Change::Listed(true) => "Listed in the public directory",
            Change::Listed(false) => "Taken off the public directory",
            Change::HistoryVisibility => "History visibility updated",
            Change::EnableEncryption => "Encryption turned on",
            Change::RoomAvatar => "Room picture updated",
            Change::RemoveRoomAvatar => "Room picture removed",
            Change::Addresses => "Room addresses updated",
            Change::CreateLocalAlias => "Local address created",
            Change::DeleteLocalAlias => "Local address deleted",
            Change::Direct(true) => "Marked as a direct chat",
            Change::Direct(false) => "Unmarked as a direct chat",
            Change::Permissions => "Permissions updated",
        };
        self.change_done(room_id, change, answer, done, result);
    }

    /// The answer to a change, with `done` to say when it was made.
    fn change_done(
        &mut self,
        room_id: &str,
        change: Change,
        answer: Pending,
        done: &'static str,
        result: Result<(), String>,
    ) {
        if self.on_user_info_step_done(answer, done, &result) {
            return;
        }
        match &mut self.modal {
            // The change this view is waiting for; any other answer is not its own.
            Some(Modal::RoomInfo(info))
                if info.room_id == room_id && info.pending == Some(answer) =>
            {
                info.answered(answer);
                match result {
                    Ok(()) => {
                        // No sync tells of these: the server's yes is the news.
                        if let Change::GuestAccess(access) = change {
                            info.guests.set(Ok(access));
                        } else if let Change::Listed(listed) = change {
                            info.listed.set(Ok(listed));
                        }
                        match change {
                            Change::Addresses
                            | Change::CreateLocalAlias
                            | Change::DeleteLocalAlias => {
                                if let Some(SettingSubview::Addresses {
                                    input,
                                    error,
                                    notice,
                                    ..
                                }) = info.on_top.page_mut()
                                {
                                    if change != Change::DeleteLocalAlias {
                                        input.clear();
                                    }
                                    *error = None;
                                    *notice = (!done.is_empty()).then(|| done.to_owned());
                                }
                            }
                            Change::JoinRule
                            | Change::GuestAccess(_)
                            | Change::Listed(_)
                            | Change::HistoryVisibility
                            | Change::EnableEncryption
                            | Change::RoomAvatar
                            | Change::RemoveRoomAvatar
                            | Change::Permissions => {
                                info.on_top = OnTop::Nothing;
                                if !done.is_empty() {
                                    info.notice = Some(done.to_owned());
                                }
                            }
                            Change::Direct(_) if !done.is_empty() => {
                                info.notice = Some(done.to_owned());
                            }
                            Change::Invite
                            | Change::Kick
                            | Change::Ban
                            | Change::Unban
                            | Change::SetRole
                            | Change::AcceptKnock
                            | Change::DeclineKnock
                            | Change::BanKnock
                            | Change::Name
                            | Change::OwnName
                            | Change::Topic
                            | Change::Favourite(_)
                            | Change::LowPriority(_)
                            | Change::Notify
                            | Change::Direct(_) => {}
                        }
                        if !done.is_empty() {
                            self.show_toast(done);
                        }
                    }
                    Err(error) => {
                        // Asked again, the server would say no again, at more length than
                        // the confirmation has room for: the info shows it.
                        if matches!(change, Change::Listed(_)) {
                            info.on_top = OnTop::Nothing;
                        }
                        self.setting_view_error(error);
                        // What was shown ahead of the answer is not true; look again.
                        let room_id = room_id.to_owned();
                        self.manage(ManageCmd::Info { room_id });
                        // Without an answer the change may have been made all the same.
                        if matches!(change, Change::Listed(_) | Change::GuestAccess(_)) {
                            self.ask_access();
                        }
                    }
                }
            }
            _ => match result {
                Ok(()) if !done.is_empty() => self.show_toast(done),
                Ok(()) => {}
                Err(error) => self.show_toast(error),
            },
        }
    }

    /// Keeps the room popups in step with the room list: an accepted invitation shows
    /// what a room offers, a room that is gone takes its popup with it.
    fn follow_room_list(&mut self) {
        let (room_id, leaving) = match &self.modal {
            // A space is not in the room list; `follow_spaces` keeps its info.
            Some(Modal::RoomInfo(info)) if info.space => return,
            Some(Modal::RoomInfo(info)) => {
                (info.room_id.clone(), info.pending == Some(Pending::Leave))
            }
            // Spaces are not in the room list.
            Some(Modal::New(popup)) if popup.stage == Stage::Invite && popup.into_space => return,
            Some(Modal::New(popup)) if popup.stage == Stage::Invite => match &popup.room {
                Some((id, _)) => (id.clone(), false),
                None => return,
            },
            _ => return,
        };
        let listed = self
            .rooms
            .iter()
            .find(|room| room.id == room_id)
            .map(|room| (room.kind, room.name.clone()));
        match (listed, &mut self.modal) {
            (Some((kind, name)), Some(Modal::RoomInfo(info))) => {
                if info.details.is_none() {
                    info.name = name;
                }
                info.set_kind(kind);
            }
            (Some(_), _) => {}
            // Our own leaving closes the view when its answer is there.
            (None, _) if leaving => {}
            (None, _) => {
                self.close_manage();
                self.show_toast("You are no longer in that room");
            }
        }
    }

    /// The worker says that we are no longer in the room whose info is open: the info
    /// closes, as when the room leaves the room list. Our own leaving closes it when
    /// its answer is there.
    fn info_gone(&mut self, room_id: &str) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.room_id != room_id || info.pending == Some(Pending::Leave) {
            return;
        }
        let what = if info.space { "space" } else { "room" };
        self.close_manage();
        self.show_toast(format!("You are no longer in that {what}"));
    }

    /// Opens the room that was just joined or created, once the room list has it.
    /// Called when the answer arrives and after every update of the list.
    ///
    /// The chat that a "New chat" window waits for is another matter than a room that was
    /// asked for before it (an old room's new one, say): that one opens behind the window.
    /// Listed together, only the chat opens. The other one, opened first and left at once,
    /// would count as read, and as a room that the user was in.
    pub(super) fn open_pending_room(&mut self) {
        self.follow_room_list();
        self.open_made_chat();
        self.open_asked_room();
    }

    /// The room asked for last, but for the chat of a window that waits.
    fn open_asked_room(&mut self) {
        let Some((room_id, since)) = &self.manage.pending_open else {
            return;
        };
        if since.elapsed() > OPEN_WITHIN {
            self.manage.pending_open = None;
            return;
        }
        let Some(index) = self.rooms.iter().position(|room| room.id == *room_id) else {
            return;
        };
        self.manage.pending_open = None;
        self.open_listed_room(index);
    }

    /// The chat that the "New chat" window waits for opens in place of the window, and what
    /// was typed there goes along into this chat and no other.
    fn open_made_chat(&mut self) {
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        let Some((room_id, _)) = &popup.made else {
            return;
        };
        let Some(index) = self.rooms.iter().position(|room| room.id == *room_id) else {
            return;
        };
        let cursor = popup.message.cursor();
        let text = popup.message.take_string();
        let going = self.keys_are_here();
        self.close_manage();
        // Here the user goes on writing: a room asked for before does not take its place.
        self.manage.pending_open = None;
        self.open_listed_room(index);
        // What is typed next is for the message box, wherever the keys were behind the window.
        self.set_focus(Pane::Composer);
        if self.go_on_in_chat(&text, cursor) && going {
            self.keys_go_along();
        }
    }

    fn open_listed_room(&mut self, index: usize) {
        if Some(index) != self.open_index() || self.thread_open() {
            self.open_room(index);
        }
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    /// The chat that was made has not come into the room list for so long that it does not
    /// open by itself any more: its window says so, and keeps what was typed.
    pub(super) fn made_chat_tick(&mut self) {
        if let Some(Modal::New(popup)) = &mut self.modal
            && let Some((_, since)) = &popup.made
            && since.elapsed() > OPEN_WITHIN
        {
            popup.stop_waiting();
            popup.error = Some(CHAT_NOT_LISTED.to_owned());
            self.dirty = true;
        }
    }

    fn send_room_setting(&mut self, change: Change, cmd: ManageCmd, busy: &'static str) -> bool {
        if !self.worker_live() {
            let offline_reason = self.offline_or_demo_reason();
            self.setting_view_error(offline_reason);
            return false;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.error = None;
            info.notice = None;
            info.wait_for(Pending::Change(change), busy);
        }
        self.manage(cmd)
    }

    pub(super) fn setting_view_error(&mut self, message: impl Into<String>) {
        // (A question about an address.)
        self.asking.withdraw();
        let message = message.into();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        match info.on_top.page_mut() {
            Some(SettingSubview::EncryptConfirm { error, .. }) => *error = Some(message),
            Some(SettingSubview::Picture { error, notice, .. }) => {
                *error = Some(message);
                *notice = None;
            }
            Some(SettingSubview::Addresses { error, notice, .. }) => {
                *error = Some(message);
                *notice = None;
            }
            Some(SettingSubview::Permissions { error, .. }) => *error = Some(message),
            Some(SettingSubview::UpgradeConfirm { error, .. }) => *error = Some(message),
            Some(SettingSubview::JoinSpaces { error, .. }) => *error = Some(message),
            _ => info.error = Some(message),
        }
    }

    /// Asks the server for what the room settings show and the sync does not bring, now
    /// that they are open. Where nothing can be asked, that is what they say.
    pub(super) fn ask_access(&mut self) {
        let demo = self.is_demo();
        let room_id = match &self.modal {
            Some(Modal::RoomInfo(info)) if info.settings_open && !demo => info.room_id.clone(),
            _ => return,
        };
        let request = self.next_request();
        let sent = self.manage(ManageCmd::Access { request, room_id });
        let offline_reason = self.offline_or_demo_reason();
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.ask_access(request);
            if !sent {
                info.answer_access(
                    request,
                    Err(offline_reason.to_owned()),
                    Err(offline_reason.to_owned()),
                );
            }
        }
    }

    /// Lists the room in the public directory, as confirmed, or takes it out.
    fn set_listed(&mut self, listed: bool) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::Listed(listed),
            ManageCmd::SetListed { room_id, listed },
            "Asking the server…",
        );
    }

    /// The spaces whose members may join under `rule`, to be ticked.
    fn open_join_spaces(&mut self, rule: RoomJoinRule) {
        let joined: Vec<(String, String)> = self
            .spaces
            .iter()
            .enumerate()
            .map(|(at, space)| {
                let name = self
                    .space_display_name(at)
                    .unwrap_or_else(|| space.name.clone());
                (space.id.clone(), name)
            })
            .collect();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(details) = &info.details else {
            return;
        };
        // A room is not let in by itself. Another client may have said so all the same:
        // then it is in the list, and can be taken out.
        let rows = space_choices(
            &details.allow,
            joined.into_iter().filter(|(id, _)| *id != info.room_id),
        );
        info.on_top = OnTop::Page(SettingSubview::JoinSpaces {
            rule,
            rows,
            selected: 0,
            focus: 0,
            error: None,
        });
    }

    fn toggle_join_space(&mut self, idx: usize) {
        if let Some(Modal::RoomInfo(info)) = &mut self.modal
            && info.busy.is_none()
            && let Some(SettingSubview::JoinSpaces {
                rows,
                selected,
                focus,
                error,
                ..
            }) = info.on_top.page_mut()
            && let Some(row) = rows.get_mut(idx)
        {
            row.on = !row.on;
            *selected = idx;
            *focus = 0;
            *error = None;
        }
    }

    fn submit_join_spaces(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(SettingSubview::JoinSpaces { rule, rows, .. }) = info.on_top.page() else {
            return;
        };
        let rule = *rule;
        if !rows.iter().any(|row| row.on) {
            self.setting_view_error(NO_SPACE_CHOSEN);
            return;
        }
        let ids = |on: bool| -> Vec<String> {
            rows.iter()
                .filter(|row| row.on == on && row.was != on)
                .map(|row| row.id.clone())
                .collect()
        };
        let (add, remove) = (ids(true), ids(false));
        let current = info.details.as_ref().and_then(|d| d.join_rule);
        if current == Some(rule) && add.is_empty() && remove.is_empty() {
            info.on_top = OnTop::Nothing;
            return;
        }
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::JoinRule,
            ManageCmd::SetJoinRule {
                room_id,
                rule,
                add,
                remove,
            },
            "Saving…",
        );
    }

    fn activate_room_setting(&mut self, setting: RoomSetting) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(details) = &info.details else {
            return;
        };
        let editable = info.setting_editable(setting);
        match setting {
            RoomSetting::JoinRule => {
                if !editable {
                    info.error = Some(
                        info.join_rule_locked()
                            .unwrap_or("You do not have permission to change who can join.")
                            .to_owned(),
                    );
                    return;
                }
                info.on_top = OnTop::Page(join_rule_view(details.join_rule));
            }
            RoomSetting::GuestAccess => {
                if !editable {
                    info.error =
                        Some("You do not have permission to change guest access.".to_owned());
                    return;
                }
                let selected = info
                    .guests
                    .known()
                    .and_then(|cur| RoomGuestAccess::ALL.iter().position(|g| g == cur))
                    .unwrap_or(0);
                info.on_top = OnTop::Page(SettingSubview::GuestAccess { selected });
            }
            RoomSetting::Directory => match info.listed.value() {
                // On Cancel: making a room public takes a step more.
                Some(Ok(false)) => {
                    info.on_top = OnTop::Page(SettingSubview::ListConfirm {
                        focus: 2,
                        scroll: 0,
                    });
                }
                Some(Ok(true)) => self.set_listed(false),
                Some(Err(_)) => self.ask_access(),
                None => {
                    info.error = Some("The server has not answered yet.".to_owned());
                }
            },
            RoomSetting::History => {
                if !editable {
                    info.error =
                        Some("You do not have permission to change history visibility.".to_owned());
                    return;
                }
                let selected = details
                    .history_visibility
                    .and_then(|cur| RoomHistory::ALL.iter().position(|h| *h == cur))
                    .unwrap_or(0);
                info.on_top = OnTop::Page(SettingSubview::History { selected });
            }
            RoomSetting::Encryption => {
                if details.encrypted == Some(true) {
                    info.error =
                        Some("End-to-end encryption cannot be turned off once enabled.".to_owned());
                    return;
                }
                if details.encrypted.is_none() {
                    info.error = Some("Encryption status is not known yet.".to_owned());
                    return;
                }
                if !editable {
                    info.error =
                        Some("You do not have permission to turn on encryption.".to_owned());
                    return;
                }
                info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                    confirm: LineEdit::new().with_max_bytes(16),
                    focus: 0,
                    error: None,
                });
            }
            RoomSetting::Picture => {
                if !editable {
                    info.error =
                        Some("You do not have permission to change the room picture.".to_owned());
                    return;
                }
                info.on_top = OnTop::Page(SettingSubview::Picture {
                    path: LineEdit::new().with_max_bytes(FIELD_MAX),
                    focus: 0,
                    error: None,
                    notice: None,
                    picked: None,
                });
            }
            RoomSetting::Addresses => {
                info.address_guard = RowGuard::default();
                info.on_top = OnTop::Page(SettingSubview::Addresses {
                    input: LineEdit::new().with_max_bytes(FIELD_MAX),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                });
            }
            RoomSetting::Permissions => {
                info.on_top = OnTop::Page(SettingSubview::Permissions {
                    draft: PermissionsEdit::of(details.permissions),
                    selected: 0,
                    error: None,
                });
            }
            RoomSetting::Direct => {}
            RoomSetting::Upgrade => {
                if let Some(why) = info.upgrade_refused() {
                    info.error = Some(why.to_owned());
                    return;
                }
                // On Cancel: upgrading is for good, it takes a step more to do it.
                info.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
                    focus: 2,
                    error: None,
                    scroll: 0,
                });
            }
        }
    }

    fn on_setting_view_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let browser = self.platform.is_browser();
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let can_edit_addresses = info.setting_editable(RoomSetting::Addresses);
        let can_edit_permissions = info.setting_editable(RoomSetting::Permissions);
        let has_avatar = info
            .details
            .as_ref()
            .is_some_and(|d| d.avatar_url.is_some());
        let has_canonical = info
            .details
            .as_ref()
            .is_some_and(|d| d.canonical_alias.is_some());
        match info.on_top.page_mut() {
            Some(
                SettingSubview::JoinRule { selected }
                | SettingSubview::GuestAccess { selected }
                | SettingSubview::History { selected },
            ) => {
                if code == KeyCode::Enter && plain {
                    let choice = *selected;
                    self.on_setting_choice(choice);
                }
            }
            Some(SettingSubview::EncryptConfirm {
                confirm,
                focus,
                error,
            }) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, &[0, 1, 2], 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, &[0, 1, 2], -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, &[1, 2], step);
                    }
                    KeyCode::Enter if plain => {
                        if *focus == 2 {
                            info.on_top = OnTop::Nothing;
                        } else {
                            self.submit_enable_encryption();
                        }
                    }
                    _ if *focus == 0
                        && confirm.handle_key(code, mods, EditKeys::FULL).changed() =>
                    {
                        *error = None;
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::JoinSpaces {
                selected, focus, ..
            }) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, &[0, 1, 2], 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, &[0, 1, 2], -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, &[1, 2], step);
                    }
                    KeyCode::Char(' ') if *focus == 0 && plain => {
                        let choice = *selected;
                        self.toggle_join_space(choice);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') if plain => {
                        let slot = if *focus == 0 { 1 } else { *focus };
                        self.on_setting_slot(slot);
                    }
                    _ => {}
                }
            }
            Some(
                SettingSubview::UpgradeConfirm { focus, scroll, .. }
                | SettingSubview::ListConfirm { focus, scroll },
            ) => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, &[1, 2], 1);
                    }
                    KeyCode::Right if plain => {
                        *focus = step_focus(*focus, &[1, 2], 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, &[1, 2], -1);
                    }
                    KeyCode::Left if plain => {
                        *focus = step_focus(*focus, &[1, 2], -1);
                    }
                    // The text, where the window is too low for all of it (kept in
                    // bounds when drawn).
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(UPGRADE_PAGE),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(UPGRADE_PAGE),
                    KeyCode::Enter if plain => {
                        let slot = *focus;
                        self.on_setting_slot(slot);
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::Picture {
                path,
                focus,
                error,
                notice,
                picked,
            }) => {
                let stops: &[usize] = if has_avatar {
                    &[0, 1, 2, 3]
                } else {
                    &[0, 1, 3]
                };
                let btn_stops: &[usize] = if has_avatar { &[1, 2, 3] } else { &[1, 3] };
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    // In the browser the field is the file picker's: nothing to complete
                    // or type, and Backspace or Delete takes the picture picked off again.
                    KeyCode::Tab
                        if mods.is_empty() && *focus == 0 && !path.is_empty() && !browser =>
                    {
                        self.complete_room_avatar_path();
                    }
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, stops, 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, stops, -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, btn_stops, step);
                    }
                    KeyCode::Enter if plain => {
                        let slot = if *focus == 0 { 1 } else { *focus };
                        self.on_setting_slot(slot);
                    }
                    KeyCode::Backspace | KeyCode::Delete if browser && *focus == 0 => {
                        path.clear();
                        *picked = None;
                        *error = None;
                        *notice = None;
                    }
                    _ if browser => {}
                    _ if *focus == 0 && path.handle_key(code, mods, EditKeys::FULL).changed() => {
                        *error = None;
                        *notice = None;
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::Addresses {
                input,
                focus,
                selected,
                error,
                notice,
            }) => {
                if !can_edit_addresses {
                    return;
                }
                let stops: &[usize] = if has_canonical {
                    &[0, 1, 2, 3]
                } else {
                    &[0, 1, 2]
                };
                let btn_stops: &[usize] = if has_canonical { &[1, 2, 3] } else { &[1, 2] };
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *focus = step_focus(*focus, stops, 1);
                    }
                    KeyCode::BackTab => {
                        *focus = step_focus(*focus, stops, -1);
                    }
                    KeyCode::Left | KeyCode::Right if *focus >= 1 && plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        *focus = step_focus(*focus, btn_stops, step);
                    }
                    KeyCode::Enter if plain => {
                        let slot = if *focus == 0 { 1 } else { *focus };
                        self.on_setting_slot(slot);
                    }
                    KeyCode::Char('m') if *focus != 0 && plain => {
                        let idx = *selected;
                        if self.row_key_counts() {
                            self.make_main_alias_at(idx);
                        }
                    }
                    KeyCode::Char('u') if *focus != 0 && plain => {
                        let idx = *selected;
                        if self.row_key_counts() {
                            self.unpublish_alias_at(idx);
                        }
                    }
                    // Asks first, by the address.
                    KeyCode::Delete if *focus != 0 && plain => {
                        let highlighted = info.address_guard.highlighted(*selected);
                        if let Some(idx) = highlighted {
                            self.delete_local_alias_at(idx);
                        }
                    }
                    _ if *focus == 0 && input.handle_key(code, mods, EditKeys::FULL).changed() => {
                        *error = None;
                        *notice = None;
                    }
                    _ => {}
                }
            }
            Some(SettingSubview::Permissions {
                draft,
                selected,
                error,
            }) => {
                if !can_edit_permissions {
                    if code == KeyCode::Enter && plain {
                        info.on_top = OnTop::Nothing;
                    }
                    return;
                }
                let rows = PermAction::ALL.len();
                let max_sel = rows + 1;
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab if mods.is_empty() => {
                        *selected = if *selected < rows {
                            rows
                        } else if *selected == rows {
                            rows + 1
                        } else {
                            0
                        };
                    }
                    KeyCode::BackTab => {
                        *selected = if *selected == rows + 1 {
                            rows
                        } else if *selected == rows {
                            rows.saturating_sub(1)
                        } else if *selected == 0 {
                            rows + 1
                        } else {
                            *selected - 1
                        };
                    }
                    KeyCode::Left | KeyCode::Right if plain => {
                        let step = if code == KeyCode::Left { -1 } else { 1 };
                        if let Some(action) = PermAction::ALL.get(*selected).copied() {
                            let next = step_perm_level(action.get(&draft.next), step);
                            action.set(&mut draft.next, next);
                            *error = None;
                        } else if *selected >= rows {
                            *selected = if *selected == rows { rows + 1 } else { rows };
                        }
                    }
                    KeyCode::Enter if plain => {
                        if *selected == max_sel {
                            info.on_top = OnTop::Nothing;
                        } else {
                            self.submit_permissions();
                        }
                    }
                    _ => {}
                }
            }
            None => {}
        }
    }

    fn on_setting_choice(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let room_id = info.room_id.clone();
        match info.on_top.page_mut() {
            Some(SettingSubview::JoinRule { selected }) => {
                let Some(&rule) = RoomJoinRule::EDITABLE.get(idx) else {
                    return;
                };
                *selected = idx;
                info.error = None;
                if let Some(why) = info.join_rule_refused(rule) {
                    info.error = Some(format!("Not possible in this room: {why}."));
                    return;
                }
                // Which spaces, or which other ones.
                if rule.through_spaces() {
                    self.open_join_spaces(rule);
                    return;
                }
                if info.details.as_ref().and_then(|d| d.join_rule) == Some(rule) {
                    info.on_top = OnTop::Nothing;
                    return;
                }
                self.send_room_setting(
                    Change::JoinRule,
                    ManageCmd::SetJoinRule {
                        room_id,
                        rule,
                        add: Vec::new(),
                        remove: Vec::new(),
                    },
                    "Saving…",
                );
            }
            Some(SettingSubview::JoinSpaces { .. }) => self.toggle_join_space(idx),
            Some(SettingSubview::GuestAccess { selected }) => {
                let Some(&access) = RoomGuestAccess::ALL.get(idx) else {
                    return;
                };
                *selected = idx;
                if info.guests.known() == Some(&access) {
                    info.on_top = OnTop::Nothing;
                    return;
                }
                self.send_room_setting(
                    Change::GuestAccess(access),
                    ManageCmd::SetGuestAccess { room_id, access },
                    "Saving…",
                );
            }
            Some(SettingSubview::History { selected }) => {
                let Some(&visibility) = RoomHistory::ALL.get(idx) else {
                    return;
                };
                *selected = idx;
                if info.details.as_ref().and_then(|d| d.history_visibility) == Some(visibility) {
                    info.on_top = OnTop::Nothing;
                    return;
                }
                self.send_room_setting(
                    Change::HistoryVisibility,
                    ManageCmd::SetHistoryVisibility {
                        room_id,
                        visibility,
                    },
                    "Saving…",
                );
            }
            _ => {}
        }
    }

    fn on_setting_slot(&mut self, slot: usize) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        match info.on_top.page() {
            Some(SettingSubview::EncryptConfirm { .. }) => match slot {
                1 => self.submit_enable_encryption(),
                2 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::Picture { .. }) => match slot {
                1 => self.submit_room_avatar(),
                2 => self.submit_remove_room_avatar(),
                3 => {
                    info.on_top = OnTop::Nothing;
                    self.bump_modal_gen();
                    self.fs_queries.clear_avatar_and_drops();
                }
                _ => {}
            },
            Some(SettingSubview::Addresses { .. }) => match slot {
                1 => self.create_local_alias(),
                2 => self.publish_input_alt_alias(),
                3 => self.clear_main_alias(),
                _ => {}
            },
            Some(SettingSubview::Permissions { .. }) => match slot {
                0 => self.submit_permissions(),
                1 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::UpgradeConfirm { .. }) => match slot {
                1 => self.submit_upgrade(),
                2 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::ListConfirm { .. }) => match slot {
                1 => self.set_listed(true),
                2 => info.on_top = OnTop::Nothing,
                _ => {}
            },
            Some(SettingSubview::JoinSpaces { .. }) => match slot {
                1 => self.submit_join_spaces(),
                2 => self.manage_escape(),
                _ => {}
            },
            _ => {}
        }
    }

    /// Upgrades the room of the room info, as confirmed: answered with the new room,
    /// which is opened (see `on_upgraded`).
    fn submit_upgrade(&mut self) {
        let (why, room_id) = match &self.modal {
            Some(Modal::RoomInfo(info)) => (info.upgrade_refused(), info.room_id.clone()),
            _ => return,
        };
        if let Some(why) = why {
            self.setting_view_error(why);
            return;
        }
        if !self.worker_live() {
            let offline_reason = self.offline_or_demo_reason();
            self.setting_view_error(offline_reason);
            return;
        }
        let request = self.next_request();
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.error = None;
            info.notice = None;
            if let Some(SettingSubview::UpgradeConfirm { error, .. }) = info.on_top.page_mut() {
                *error = None;
            }
            info.wait_for(Pending::Upgrade(request), "Upgrading the room…");
        }
        self.note_upgrade(request);
        self.manage(ManageCmd::Upgrade { request, room_id });
    }

    fn submit_enable_encryption(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Encryption) {
            self.setting_view_error("Encryption cannot be turned on in this room.");
            return;
        }
        let room_id = info.room_id.clone();
        let typed = match info.on_top.page() {
            Some(SettingSubview::EncryptConfirm { confirm, .. }) => {
                confirm.as_str().trim().to_owned()
            }
            _ => return,
        };
        if typed != "ENCRYPT" {
            self.setting_view_error("Type ENCRYPT in capitals to turn encryption on.");
            return;
        }
        self.send_room_setting(
            Change::EnableEncryption,
            ManageCmd::EnableEncryption { room_id },
            "Turning encryption on…",
        );
    }

    pub(super) fn finish_room_picture_drop(
        &mut self,
        focus: usize,
        field_snapshot: &str,
        first_line: &str,
        result: Result<Option<std::path::PathBuf>, &'static str>,
    ) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let Some(SettingSubview::Picture {
            path,
            focus: cur_focus,
            error,
            notice,
            ..
        }) = info.on_top.page_mut()
        else {
            return;
        };
        if notice.as_deref() == Some("Looking…") {
            *notice = None;
        }
        match result {
            Ok(Some(dropped)) => {
                path.set(dropped.display().to_string());
                *cur_focus = 0;
                *error = None;
                *notice = Some("Image file ready — press Enter to upload.".to_owned());
            }
            Ok(None) => {
                if *cur_focus == 0
                    && focus == 0
                    && path.as_str() == field_snapshot
                    && path.paste(first_line).changed()
                {
                    *error = None;
                    *notice = None;
                }
            }
            Err(msg) => {
                *error = Some(msg.to_owned());
                *notice = None;
            }
        }
    }

    fn complete_room_avatar_path(&mut self) {
        let current = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                Some(SettingSubview::Picture {
                    path,
                    error,
                    notice,
                    ..
                }) => {
                    let current = path.as_str().to_owned();
                    if current.is_empty() {
                        *error = Some("Type the beginning of a file path first.".to_owned());
                        *notice = None;
                        return;
                    }
                    current
                }
                _ => return,
            },
            _ => return,
        };
        if self.fs_queries.path_complete.as_ref().is_some_and(|p| {
            p.target == super::fs_query::PathFieldTarget::RoomPicture && p.current == current
        }) {
            return;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal
            && let Some(SettingSubview::Picture { error, notice, .. }) = info.on_top.page_mut()
        {
            *error = None;
            *notice = Some("Looking…".to_owned());
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.path_complete = Some(super::fs_query::PendingPathComplete {
            id,
            started_at: Instant::now(),
            modal_gen: self.modal_gen,
            target: super::fs_query::PathFieldTarget::RoomPicture,
            current: current.clone(),
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::PathFieldComplete {
                target: super::fs_query::PathFieldTarget::RoomPicture,
                current,
            },
        });
    }

    pub(super) fn finish_room_avatar_complete(
        &mut self,
        current: &str,
        completion: Option<crate::upload::Completion>,
    ) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() {
            return;
        }
        let Some(SettingSubview::Picture {
            path,
            error,
            notice,
            ..
        }) = info.on_top.page_mut()
        else {
            return;
        };
        if path.as_str() != current {
            return;
        }
        match completion {
            Some(completion) => {
                let changed = completion.text != current;
                let has_options = !completion.options.is_empty();
                if changed {
                    path.set(&completion.text);
                }
                if changed || has_options {
                    *error = None;
                    *notice = super::format_completion_options(&completion.options);
                } else {
                    *error = Some("No file or folder starts with that path.".to_owned());
                    *notice = None;
                }
            }
            None => {
                *error = Some("No file or folder starts with that path.".to_owned());
                *notice = None;
            }
        }
    }

    fn submit_room_avatar(&mut self) {
        let limit = self.attach.limit;
        let browser = self.platform.is_browser();
        let (room_id, raw, picked) = match &self.modal {
            Some(Modal::RoomInfo(info)) => {
                if info.busy.is_some() {
                    return;
                }
                if !info.setting_editable(RoomSetting::Picture) {
                    self.setting_view_error(
                        "You do not have permission to change the room picture.",
                    );
                    return;
                }
                match info.on_top.page() {
                    Some(SettingSubview::Picture { path, picked, .. }) => (
                        info.room_id.clone(),
                        path.as_str().to_owned(),
                        picked.clone(),
                    ),
                    _ => return,
                }
            }
            _ => return,
        };
        if browser {
            // Nothing picked yet: Set picture (or Enter) opens the picker for one.
            let Some(source) = picked else {
                self.pick_files(true, false);
                return;
            };
            let source = match validate_avatar_source(&source, limit).map(|()| source) {
                Ok(source) => source,
                Err(err) => {
                    self.setting_view_error(err);
                    return;
                }
            };
            self.send_room_setting(
                Change::RoomAvatar,
                ManageCmd::SetRoomAvatar {
                    room_id,
                    source,
                    metadata: self.picture_metadata(),
                },
                "Uploading picture…",
            );
            return;
        }
        if raw.trim().is_empty() {
            self.setting_view_error("Enter an image file path first.");
            return;
        }
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.busy = Some("Checking picture…");
            if let Some(SettingSubview::Picture { error, notice, .. }) = info.on_top.page_mut() {
                *error = None;
                *notice = None;
            }
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.avatar_prepare = Some(super::fs_query::PendingAvatarPrepare {
            id,
            started_at: Instant::now(),
            decoding_since: None,
            modal_gen: self.modal_gen,
            target: super::fs_query::PathFieldTarget::RoomPicture,
            room_id: Some(room_id),
            raw: raw.clone(),
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::AvatarPrepare {
                target: super::fs_query::PathFieldTarget::RoomPicture,
                raw,
                limit,
            },
        });
    }

    pub(super) fn finish_room_avatar_prepare(
        &mut self,
        room_id: String,
        result: Result<std::path::PathBuf, String>,
    ) {
        let matches = match &mut self.modal {
            Some(Modal::RoomInfo(info))
                if info.room_id == room_id
                    && info.pending.is_none()
                    && matches!(info.on_top.page(), Some(SettingSubview::Picture { .. })) =>
            {
                info.busy = None;
                true
            }
            _ => false,
        };
        if !matches {
            return;
        }
        let path = match result {
            Ok(path) => path,
            Err(err) => {
                self.setting_view_error(err);
                return;
            }
        };
        self.send_room_setting(
            Change::RoomAvatar,
            ManageCmd::SetRoomAvatar {
                room_id,
                source: Source::Path(path),
                metadata: self.picture_metadata(),
            },
            "Uploading picture…",
        );
    }

    fn submit_remove_room_avatar(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Picture) {
            self.setting_view_error("You do not have permission to change the room picture.");
            return;
        }
        if info.details.as_ref().is_none_or(|d| d.avatar_url.is_none()) {
            self.setting_view_error("This room has no picture to remove.");
            return;
        }
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::RemoveRoomAvatar,
            ManageCmd::RemoveRoomAvatar { room_id },
            "Removing picture…",
        );
    }

    fn normalized_address_input(&mut self) -> Option<NormalizedAddressInput> {
        let (room_id, raw, own_hs, canonical, alts) = {
            let Some(Modal::RoomInfo(info)) = &self.modal else {
                return None;
            };
            let Some(details) = &info.details else {
                return None;
            };
            let Some(SettingSubview::Addresses { input, .. }) = info.on_top.page() else {
                return None;
            };
            (
                info.room_id.clone(),
                input.as_str().to_owned(),
                details.own_homeserver.clone(),
                details.canonical_alias.clone(),
                details.alt_aliases.clone(),
            )
        };
        match normalize_alias_input(&raw, own_hs.as_deref()) {
            Ok(alias) => Some(NormalizedAddressInput {
                room_id,
                alias,
                canonical,
                alts,
                own_hs,
            }),
            Err(err) => {
                self.setting_view_error(err);
                None
            }
        }
    }

    fn submit_addresses_update(&mut self, canonical: Option<String>, alt_aliases: Vec<String>) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let room_id = info.room_id.clone();
        self.send_room_setting(
            Change::Addresses,
            ManageCmd::SetAddresses {
                room_id,
                canonical,
                alt_aliases,
            },
            "Saving addresses…",
        );
    }

    fn create_local_alias(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let Some(parsed) = self.normalized_address_input() else {
            return;
        };
        if let Some(hs) = parsed.own_hs.as_deref()
            && !parsed.alias.ends_with(&format!(":{hs}"))
        {
            self.setting_view_error(format!(
                "Local addresses must be on your homeserver (:{hs})."
            ));
            return;
        }
        self.send_room_setting(
            Change::CreateLocalAlias,
            ManageCmd::CreateLocalAlias {
                room_id: parsed.room_id,
                alias: parsed.alias,
            },
            "Creating local address…",
        );
    }

    fn publish_input_alt_alias(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let Some(mut parsed) = self.normalized_address_input() else {
            return;
        };
        if parsed.canonical.as_deref() == Some(parsed.alias.as_str()) {
            self.setting_view_error("That address is already the main address.");
            return;
        }
        if parsed.alts.contains(&parsed.alias) {
            self.setting_view_error("That address is already published as an alternate.");
            return;
        }
        parsed.alts.push(parsed.alias);
        self.submit_addresses_update(parsed.canonical, parsed.alts);
    }

    fn clear_main_alias(&mut self) {
        // The main address is the first of the list: the one that was shown goes, and not one
        // that has just taken its place.
        if !self.row_click_counts(Some(0)) {
            return;
        }
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if !info.setting_editable(RoomSetting::Addresses) {
            self.setting_view_error("You do not have permission to edit room addresses.");
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        if details.canonical_alias.is_none() {
            return;
        }
        let alts = details.alt_aliases.clone();
        self.submit_addresses_update(None, alts);
    }

    fn make_main_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if entry.is_canonical {
            return;
        }
        let next_main = entry.alias.clone();
        let mut alts: Vec<String> = details
            .alt_aliases
            .iter()
            .filter(|a| *a != &next_main)
            .cloned()
            .collect();
        if let Some(prev) = &details.canonical_alias
            && prev != &next_main
            && !alts.contains(prev)
        {
            alts.push(prev.clone());
        }
        self.submit_addresses_update(Some(next_main), alts);
    }

    fn publish_alt_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if entry.is_canonical || entry.is_alt {
            return;
        }
        let canonical = details.canonical_alias.clone();
        let mut alts = details.alt_aliases.clone();
        alts.push(entry.alias.clone());
        self.submit_addresses_update(canonical, alts);
    }

    fn unpublish_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if !entry.is_canonical && !entry.is_alt {
            return;
        }
        let canonical = details
            .canonical_alias
            .clone()
            .filter(|a| a != &entry.alias);
        let alts = details
            .alt_aliases
            .iter()
            .filter(|a| *a != &entry.alias)
            .cloned()
            .collect();
        self.submit_addresses_update(canonical, alts);
    }

    fn delete_local_alias_at(&mut self, idx: usize) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() || !info.setting_editable(RoomSetting::Addresses) {
            return;
        }
        let room_id = info.room_id.clone();
        let Some(details) = &info.details else {
            return;
        };
        let entries = address_entries(details);
        let Some(entry) = entries.get(idx) else {
            return;
        };
        let own_hs = details.own_homeserver.as_deref();
        let local_on_own_hs =
            entry.is_local && own_hs.is_none_or(|hs| entry.alias.ends_with(&format!(":{hs}")));
        if !local_on_own_hs {
            self.setting_view_error("Only local addresses on your homeserver can be deleted here.");
            return;
        }
        let alias = entry.alias.clone();
        // (Asked is about the one that is highlighted.)
        if !info.may_delete(&alias) {
            return;
        }
        let Some(SettingSubview::Addresses { error, notice, .. }) = info.on_top.page_mut() else {
            return;
        };
        *error = None;
        *notice = None;
        if self.pressed(About::Address(alias.clone())) != Pressed::Yes {
            return;
        }
        self.send_room_setting(
            Change::DeleteLocalAlias,
            ManageCmd::DeleteLocalAlias { room_id, alias },
            "Deleting local address…",
        );
    }

    fn submit_permissions(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let Some(details) = &info.details else {
            return;
        };
        let Some(SettingSubview::Permissions { draft, .. }) = info.on_top.page() else {
            return;
        };
        if let Err(err) = validate_permissions_draft(details, draft) {
            self.setting_view_error(err);
            return;
        }
        let room_id = info.room_id.clone();
        let edit = *draft;
        self.send_room_setting(
            Change::Permissions,
            ManageCmd::SetPermissions { room_id, edit },
            "Saving permissions…",
        );
    }
}

struct NormalizedAddressInput {
    room_id: String,
    alias: String,
    canonical: Option<String>,
    alts: Vec<String>,
    own_hs: Option<String>,
}

/// What setting the room's name (`InfoRow::Name`), its topic (`InfoRow::Topic`) or
/// one's own name in it (`InfoRow::OwnName`) to `text` sends, after the checks every
/// way of doing so shares. `text` has been through `clean_input` already.
pub(super) fn room_text_change(
    row: InfoRow,
    room_id: String,
    text: String,
) -> Result<(ManageCmd, Change), &'static str> {
    match row {
        InfoRow::Name if text.is_empty() => Err("A room needs a name."),
        InfoRow::Name | InfoRow::OwnName if text.len() > NAME_MAX => Err("That name is too long."),
        _ if text.len() > FIELD_MAX => Err("That is too long."),
        InfoRow::Name => Ok((
            ManageCmd::SetName {
                room_id,
                name: text,
            },
            Change::Name,
        )),
        InfoRow::OwnName => Ok((
            ManageCmd::SetOwnName {
                room_id,
                name: (!text.is_empty()).then_some(text),
            },
            Change::OwnName,
        )),
        InfoRow::Topic
        | InfoRow::Favourite
        | InfoRow::LowPriority
        | InfoRow::Pinned
        | InfoRow::Gallery
        | InfoRow::Notify
        | InfoRow::Invite
        | InfoRow::AddToSpace
        | InfoRow::RemoveFromSpace
        | InfoRow::Leave
        | InfoRow::KnockRequest(_)
        | InfoRow::AddChild
        | InfoRow::Child(_)
        | InfoRow::ImagePack(_)
        | InfoRow::SettingsToggle
        | InfoRow::Setting(_)
        | InfoRow::Member(_) => Ok((
            ManageCmd::SetTopic {
                room_id,
                topic: text,
            },
            Change::Topic,
        )),
    }
}

fn step_focus(current: usize, stops: &[usize], step: isize) -> usize {
    let idx = stops.iter().position(|&s| s == current).unwrap_or(0) as isize;
    stops[(idx + step).rem_euclid(stops.len() as isize) as usize]
}

fn step_perm_level(current: i64, step: isize) -> i64 {
    let levels = PermAction::LEVELS;
    let idx = levels
        .iter()
        .position(|(level, _)| *level >= current)
        .unwrap_or(levels.len() - 1) as isize;
    let next_idx = (idx + step).clamp(0, levels.len() as isize - 1) as usize;
    levels[next_idx].0
}

/// The choice of who can join, on `rule` if it is one of them.
fn join_rule_view(rule: Option<RoomJoinRule>) -> SettingSubview {
    let selected = rule
        .and_then(|rule| RoomJoinRule::EDITABLE.iter().position(|r| *r == rule))
        .unwrap_or(0);
    SettingSubview::JoinRule { selected }
}

/// The demo's rooms have no server to ask: everyone who wrote is a member.
fn demo_details(room: &crate::model::Room) -> RoomDetails {
    let mut members: Vec<RoomMember> = Vec::new();
    for message in &room.messages {
        if matches!(message.kind, MsgKind::System | MsgKind::ReadMarker)
            || message.sender.is_empty()
            || members.iter().any(|member| member.name == message.sender)
        {
            continue;
        }
        members.push(RoomMember {
            user_id: format!("@{}:example.org", message.sender),
            name: message.sender.clone(),
            role: if members.is_empty() {
                MemberRole::Admin
            } else {
                MemberRole::User
            },
            power_level: if members.is_empty() { 100 } else { 0 },
            invited: false,
            own: message.own,
            removable: false,
            ..RoomMember::default()
        });
    }
    RoomDetails {
        name: room.name.clone(),
        topic: "Demo data. Log in to see your own rooms.".to_owned(),
        alias: (room.kind != RoomKind::Person).then(|| format!("#{}:example.org", room.name)),
        encrypted: Some(room.kind == RoomKind::Person),
        direct: room.kind == RoomKind::Person,
        joined: members.len() as u64,
        invited: 0,
        favourite: room.kind == RoomKind::Favourite,
        low_priority: room.kind == RoomKind::LowPriority,
        notify: Some(NotifyLevel::All),
        can_rename: false,
        can_set_topic: false,
        can_invite: false,
        members,
        ..RoomDetails::default()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(ManageState {
    pending_open,
    requests,
    pending_space,
    demo_suggested,
    leaving,
});

#[cfg(test)]
mod tests;
