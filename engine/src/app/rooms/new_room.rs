//! The windows for finding and making, and what their keys do: a new chat, a new room or space,
//! the public rooms of a server, and what a room looks like before joining it.
//!
//! What the server answers comes in through `answers.rs`; what is special about inviting somebody
//! is in `invite.rs`.

use super::NO_INVITING;
use crate::app::begun::CHAT_BEGUN;
use crate::app::selected::breaks_line_of_begun;
use crate::app::{App, bump_search_gen, search_debounce_deadline, take_due_search_debounce};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::EditKeys;
use crate::manage::{
    BrowseTarget, DIR_FALLBACK, NAME_MAX, NewPopup, PAST_NOT_YET, PreviewButton, Stage,
    clean_input, parse_alias_local, parse_user,
};
use crate::matrix::{DirectoryPage, ManageCmd, MatrixCmd};
use crate::modal::Modal;
use crate::model::RoomKind;
use crate::not_yet::REQUEST_NOT_YET;
use crate::text::sanitize_line;
use crate::time::Instant;
use crate::ui::hit::InputTarget;

impl App {
    pub(super) fn open_new(&mut self, stage: Stage) {
        self.open_new_with(stage, |_| {});
    }

    pub(in crate::app) fn open_room_preview(&mut self, target: &str, via: Vec<String>) {
        let request = self.next_request();
        let has_matrix = self.worker_live();
        let owned_target = target.to_owned();
        let via_clone = via.clone();
        self.open_new_with(Stage::Preview, move |popup| {
            Self::prepare_preview_popup(popup, owned_target, via_clone, false, request, has_matrix);
        });
        if has_matrix {
            self.manage(ManageCmd::Preview {
                request,
                target: target.to_owned(),
                via,
            });
        }
    }

    /// After a restart of the worker: the preview that the one before it was asked for, or for
    /// which there was none to ask. Until it comes nobody joins the room unseen, unless they
    /// write the reason already: without a connection the window offers that.
    pub(in crate::app) fn ask_preview_again(&mut self) {
        let is_missing = matches!(
            &self.modal,
            Some(Modal::New(popup))
                if popup.stage == Stage::Preview && popup.preview_request.is_some()
        );
        if !is_missing {
            return;
        }
        let request = self.next_request();
        let nobody_to_ask = self.offline_or_demo_reason();
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        popup.preview_request = Some(request);
        // (Another worker asks: whether anybody is there is open again.)
        popup.preview_unreached = false;
        // (That is over. What came of a button is not.)
        if popup.error.as_deref() == Some(nobody_to_ask) {
            popup.error = None;
        }
        let writes = popup.field_mut().is_some() || !popup.preview_reason.is_empty();
        if !writes {
            popup.preview_loading = true;
            popup.focus = popup.default_preview_focus();
        }
        let (target, via) = (popup.preview_target.clone(), popup.preview_via.clone());
        self.manage(ManageCmd::Preview {
            request,
            target,
            via,
        });
    }

    /// After a restart of the worker: the people or the rooms of a server's list that the one
    /// before it was looking for, or that were typed while there was none.
    pub(in crate::app) fn search_again(&mut self) {
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        let for_people = matches!(popup.stage, Stage::Direct | Stage::Invite);
        if for_people && popup.user_search_gen.is_some() {
            popup.user_searching = true;
            self.user_search_debounce = Some(Instant::now());
        }
        // (Behind the preview of one of the rooms the list is asked for as that closes.)
        if popup.stage == Stage::Browse && popup.dir_wanted {
            self.start_dir_search();
        }
    }

    /// From the preview of a room back to the list in which it was found. Without a connection
    /// that is shown as far as it is there.
    pub(super) fn back_to_browse(&mut self) {
        let live = self.worker_live();
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        popup.go(Stage::Browse);
        if popup.dir_search_gen.is_none() || popup.dir_wanted && live {
            self.start_dir_search();
        }
    }

    fn prepare_preview_popup(
        popup: &mut NewPopup,
        target: String,
        via: Vec<String>,
        from_browse: bool,
        request: u64,
        is_asked: bool,
    ) {
        popup.preview_from_browse = from_browse;
        popup.preview_target = target;
        popup.preview_via = via;
        popup.preview = None;
        popup.preview_unreached = false;
        popup.preview_reason.set("");
        popup.preview_loading = is_asked;
        popup.preview_request = Some(request);
        popup.error = None;
        popup.busy = None;
        popup.focus = popup.default_preview_focus();
    }

    pub(in crate::app) fn open_new_with(&mut self, stage: Stage, fill: impl FnOnce(&mut NewPopup)) {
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
    pub(in crate::app) fn start_chat_with(&mut self, user_id: &str) {
        self.open_new_with(Stage::Direct, |popup| popup.user.set(user_id));
        self.submit_new();
    }

    pub(in crate::app) fn submit_new(&mut self) {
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
                let error = self.or_unreached(error);
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.error = Some(error);
                }
                // The answer may have been lost with a session that ended.
                if past_unknown {
                    self.ask_past_messages();
                }
            }
        }
    }

    pub(super) fn on_new_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if popup.takes_message() {
            let breaks = breaks_line_of_begun(&self.keymap, code, mods);
            self.edit_line(InputTarget::NewField(NewPopup::MESSAGE), |field| {
                if breaks {
                    field.insert("\n")
                } else {
                    field.handle_key(code, mods, EditKeys::FULL)
                }
            });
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
                    let slot = popup.focus;
                    self.type_in(InputTarget::NewField(slot), code, mods);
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
                    let slot = popup.focus;
                    self.type_in(InputTarget::NewField(slot), code, mods);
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
                let slot = popup.focus;
                self.type_in(InputTarget::NewField(slot), code, mods);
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

    pub(in crate::app) fn on_dir_search_input_changed(&mut self) {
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
            popup.dir_not_asked(offline_reason);
        }
    }

    pub(in crate::app) fn cancel_dir_search(&mut self) {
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

    pub(in crate::app) fn dir_search_deadline(&self) -> Option<Instant> {
        search_debounce_deadline(self.dir_search_debounce)
    }

    pub(in crate::app) fn tick_dir_search(&mut self) {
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
                    popup.dir_not_asked(offline_reason);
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
    pub(in crate::app) fn maybe_load_more_dir(&mut self, by_view: bool) {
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

    pub(in crate::app) fn on_directory_results(&mut self, page: DirectoryPage) {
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

    pub(in crate::app) fn on_directory_error(&mut self, generation: u64, message: String) {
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

    pub(in crate::app) fn open_joined_room_index(&mut self, index: usize) {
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

    pub(super) fn preview_dir_entry(&mut self) {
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
    pub(super) fn show_browse_target(&mut self, target: BrowseTarget) {
        if !self.worker_live() {
            let offline_reason = self.offline_or_demo_reason();
            if let Some(Modal::New(popup)) = &mut self.modal {
                popup.dir_not_asked(offline_reason);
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
    pub(super) fn preview_from_browse(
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
                request,
                has_matrix,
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

    pub(super) fn submit_preview_button(&mut self, button: PreviewButton) {
        let knock = match button {
            PreviewButton::Cancel => {
                let from_browse = matches!(
                    &self.modal,
                    Some(Modal::New(popup)) if popup.stage == Stage::Preview && popup.preview_from_browse
                );
                if from_browse {
                    self.back_to_browse();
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
                    Some(REQUEST_NOT_YET)
                } else {
                    None
                };
                if let Some(why) = not_now {
                    let why = self.or_unreached(why);
                    if let Some(Modal::New(popup)) = &mut self.modal {
                        popup.error = Some(why);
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
}

#[cfg(test)]
mod tests;
