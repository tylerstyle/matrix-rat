//! The context menu on `App`: opening it by right click or by key, moving in it, and
//! running what was chosen. What it offers is decided in `crate::menu`.
//!
//! The menu remembers what it is about by id. The thing is looked up again when an
//! entry is run, and a menu whose thing is gone closes (`menu_follow`).

use super::App;
use super::question::{About, Pressed};
use crate::action::{Action, Pane};
use crate::input::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::manage::{Click, InfoRow};
use crate::matrix::MatrixCmd;
use crate::menu::{self, Anchor, Menu, MessageFacts, MessageRef, Run, Target};
use crate::modal::Modal;
use crate::model::{ItemRef, RoomKind};
use crate::ui::hit::HitId;

impl App {
    fn menu_open(&self) -> bool {
        matches!(self.modal, Some(Modal::Menu(_)))
    }

    fn quick_react_open(&self) -> bool {
        matches!(self.modal, Some(Modal::QuickReact(_)))
    }

    // ----- what a menu is about ------------------------------------------------------

    pub(super) fn message_ref(&self, index: usize) -> Option<MessageRef> {
        let message = self.messages().get(index)?;
        Some(MessageRef {
            room_id: self.room_id()?,
            thread: self.thread_key().map(str::to_owned),
            id: message.id.clone(),
            index,
            state: message.state,
            kind: message.kind,
            pinned: message.pinned,
            on_server: matches!(message.item, Some(ItemRef::Event(_))),
        })
    }

    /// Where that message is now, if it is still among the messages shown and still
    /// what the menu was made for: one that was sent, failed or deleted meanwhile
    /// would need other entries (discarding is not deleting).
    pub(super) fn find_message(&self, wanted: &MessageRef) -> Option<usize> {
        let index = self.locate_message(wanted)?;
        wanted.fits(self.messages().get(index)?).then_some(index)
    }

    fn locate_message(&self, wanted: &MessageRef) -> Option<usize> {
        if self.room_id().as_deref() != Some(wanted.room_id.as_str())
            || self.thread_key() != wanted.thread.as_deref()
        {
            return None;
        }
        if wanted.id.is_empty() {
            // Demo data has no ids, and does not move either.
            return (wanted.index < self.messages().len()).then_some(wanted.index);
        }
        self.messages().iter().position(|m| m.id == wanted.id)
    }

    /// The position of `url` among the links of the message at `index`.
    fn find_link(&self, index: usize, url: &str) -> Option<usize> {
        let message = self.messages().get(index)?;
        crate::rich::Rich::of(message.html.as_deref(), &message.body)
            .links
            .iter()
            .position(|link| link == url)
    }

    fn menu_target_alive(&self, target: &Target) -> bool {
        match target {
            Target::Message(message) => self.find_message(message).is_some(),
            Target::Link { message, url } => self
                .find_message(message)
                .is_some_and(|index| self.find_link(index, url).is_some()),
            Target::Room { id, kind } => self.find_room(id, *kind).is_some(),
            Target::Composer { room_id } => self.room_id().as_deref() == Some(room_id.as_str()),
            Target::Space { id } => self.space == *id,
        }
    }

    /// The room a menu is about: its index in `rooms` and its place among the rooms
    /// the list shows. `None` once it has left the list (or what the list is narrowed
    /// to), or has moved to another section, whose menu would be another one.
    fn find_room(&self, id: &str, kind: RoomKind) -> Option<(usize, usize)> {
        let index = self.rooms.iter().position(|room| room.id == id)?;
        if self.rooms[index].kind != kind {
            return None;
        }
        let at = self.visible_rooms().iter().position(|i| *i == index)?;
        Some((index, at))
    }

    /// Closes a menu or standalone Quick-React Pill whose target is no longer present or
    /// no longer matches what it was opened for.
    #[cfg(test)]
    pub(crate) fn menu_follow(&mut self) {
        self.menu_follow_inner();
    }

    #[cfg(not(test))]
    pub(super) fn menu_follow(&mut self) {
        self.menu_follow_inner();
    }

    fn menu_follow_inner(&mut self) {
        match &self.modal {
            Some(Modal::Menu(menu)) if !self.menu_target_alive(&menu.target) => {
                self.modal = None;
            }
            Some(Modal::QuickReact(qr)) if self.find_message(&qr.target).is_none() => {
                self.modal = None;
            }
            _ => {}
        }
    }

    // ----- opening -------------------------------------------------------------------

    pub(super) fn show_menu(
        &mut self,
        target: Target,
        title: &str,
        mut items: Vec<menu::Item>,
        at: Anchor,
    ) {
        menu::filter_for_platform_with_voice(
            &mut items,
            self.platform,
            self.browser_voice_enabled(),
        );
        match Menu::new(target, title, items, at) {
            Some(menu) => self.open_modal(Modal::Menu(menu)),
            None => self.show_toast("Nothing to do here"),
        }
        self.dirty = true;
    }

    /// The message becomes the selected one, as with a click.
    fn select_for_menu(&mut self, index: usize) -> bool {
        if !self.selectable(index) {
            return false;
        }
        self.set_focus(Pane::Timeline);
        self.timeline.selected = Some(index);
        true
    }

    pub(super) fn open_message_menu(&mut self, index: usize, at: Anchor) {
        if !self.select_for_menu(index) {
            return;
        }
        let (Some(target), Some(message)) = (self.message_ref(index), self.messages().get(index))
        else {
            return;
        };
        let event = match &message.item {
            Some(ItemRef::Event(id)) => Some(id.as_str()),
            _ => None,
        };
        let room = self.room();
        let can_redact_other =
            room.is_some_and(|r| !message.own && Self::can_redact_message(r, message));
        let can_pin = room.is_some_and(|r| Self::can_pin_message(r, message));
        let can_ban_sender = room.is_some_and(|r| self.sender_to_ban(r, message).is_ok());
        let facts = MessageFacts {
            connected: !self.is_demo(),
            in_thread: self.thread_open(),
            read_markers: self.read_markers,
            permalink: event.is_some_and(|event| {
                menu::permalink(&target.room_id, event, self.user_id.as_deref()).is_some()
            }),
            sender_ignored: message
                .sender_id
                .as_deref()
                .is_some_and(|id| self.is_user_ignored(id)),
            can_redact_other,
            can_pin,
            can_ban_sender,
            permissions_pending: !message.is_system_or_marker()
                && room.is_some_and(|r| !r.is_pending() && !r.power.levels_known),
            audio: self.audio_caps(),
            notes: self.note_caps(),
            can_keep: self.saved_key(index).is_some(),
            picture_plays: message
                .image
                .as_ref()
                .is_some_and(|image| self.images.plays_on_click(image)),
            // (Not a second one while a key is at work.)
            wants_recovery_key: !self.devices.key_at_work
                && message
                    .utd
                    .zip(self.verify.security.as_ref())
                    .is_some_and(|(why, security)| why.recovery_key_helps(security)),
            browser: self.platform.is_browser(),
        };
        let items = menu::message_items(message, facts, &self.keymap);
        let quick = menu::can_react(message, facts.connected).then(|| self.quick_reactions());
        self.show_menu(Target::Message(target), "", items, at);
        if let Some(quick) = quick
            && let Some(Modal::Menu(menu)) = &mut self.modal
        {
            menu.quick_react = Some(quick);
        }
    }

    fn open_link_menu(&mut self, index: usize, link: usize, at: Anchor) {
        if !self.select_for_menu(index) {
            return;
        }
        let url = self.messages().get(index).and_then(|message| {
            crate::rich::Rich::of(message.html.as_deref(), &message.body)
                .links
                .into_iter()
                .nth(link)
        });
        let (Some(message), Some(url)) = (self.message_ref(index), url) else {
            return;
        };
        let title = url.clone();
        self.show_menu(
            Target::Link { message, url },
            &title,
            menu::link_items(),
            at,
        );
    }

    fn open_room_menu(&mut self, index: usize, at: Anchor) {
        let Some(room) = self.rooms.get(index) else {
            return;
        };
        let target = Target::Room {
            id: room.id.clone(),
            kind: room.kind,
        };
        let title = room.name.clone();
        let (in_space, can_add) = self.space_context(&room.id);
        let spaces = menu::RoomSpaces {
            can_add,
            // Only a space we may change: the room info says why the others are not.
            remove_from: in_space
                .filter(|space| space.can_edit)
                .map(|space| space.name),
            catch_up: self.summary_command().is_ok(),
        };
        let items = menu::room_items(room, &spaces, &self.keymap);
        self.show_menu(target, &title, items, at);
    }

    /// The menu of the room list's space line.
    fn open_space_menu(&mut self, at: Anchor) {
        let selected = self.selected_space().map(|space| space.can_edit);
        let title = self.space_name().unwrap_or_else(|| "All rooms".to_owned());
        let items = menu::space_items(selected, &self.keymap);
        let target = Target::Space {
            id: self.space.clone(),
        };
        self.show_menu(target, &title, items, at);
    }

    fn open_composer_menu(&mut self, at: Anchor) {
        let Some(room) = self.room() else {
            return;
        };
        let target = Target::Composer {
            room_id: room.id.clone(),
        };
        let can_attach =
            !room.is_pending() && !matches!(self.compose_mode, super::ComposeMode::Edit(_));
        let has_draft = !self.composer.is_empty() || !self.attachments().is_empty();
        self.set_focus(Pane::Composer);
        let can_record = self.recording_refused().is_none();
        let recording = self.recording().is_some();
        let voice_note = if self.playing_voice_note_here() {
            menu::ComposerVoiceNote::Playing
        } else if self.can_play_voice_note() {
            menu::ComposerVoiceNote::Waiting
        } else {
            menu::ComposerVoiceNote::None
        };
        let mut items = menu::composer_items(
            can_attach,
            can_record,
            recording,
            voice_note,
            has_draft,
            &self.keymap,
        );
        if self.platform.is_browser() && self.coarse_pointer {
            items.insert(0, menu::Item::new("Paste", "", Run::Paste));
        }
        self.show_menu(target, "", items, at);
    }

    /// Where a menu about the message at `index` hangs: next to the message if it is on
    /// screen, else in the pane.
    pub(super) fn message_anchor(&self, index: usize) -> Anchor {
        match self.hits.rect_of(HitId::Message(index)) {
            Some(rect) => Anchor::below(rect, 4),
            None => self
                .hits
                .rect_of(HitId::Pane(Pane::Timeline))
                .map_or(Anchor::at(0, 0), |pane| Anchor::at(pane.x + 5, pane.y + 1)),
        }
    }

    /// The menu key: the menu of what has the focus, next to it.
    pub(super) fn open_menu_by_key(&mut self) {
        if self.modal.is_some() || self.images.viewer_open() || self.video_open() {
            return;
        }
        match self.focus {
            Pane::Timeline => {
                let Some(index) = self.timeline.selected else {
                    self.show_toast("No message is selected");
                    return;
                };
                let at = self.message_anchor(index);
                self.open_message_menu(index, at);
            }
            Pane::Sidebar => {
                let Some(index) = self.cursor_room() else {
                    self.show_toast("No room is selected");
                    return;
                };
                let at = self
                    .hits
                    .rect_of(HitId::Room(index))
                    .or_else(|| self.hits.rect_of(HitId::Pane(Pane::Sidebar)))
                    .map_or(Anchor::at(0, 0), |rect| Anchor::below(rect, 4));
                self.open_room_menu(index, at);
            }
            Pane::Composer => {
                // At the cursor, else where the text starts; with no room for any text
                // (a tiny window), in the composer's frame.
                let view = &self.composer_view;
                let at = match view.cursor {
                    Some((column, row)) => Anchor::at(column, row),
                    None if !view.area.is_empty() => Anchor::at(view.area.x, view.area.y),
                    None => self
                        .hits
                        .rect_of(HitId::Pane(Pane::Composer))
                        .map_or(Anchor::at(0, 0), |rect| Anchor::below(rect, 2)),
                };
                self.open_composer_menu(at);
            }
        }
    }

    /// A right click on `hit`.
    fn open_menu_at(&mut self, hit: Option<HitId>, at: Anchor) {
        match hit {
            Some(HitId::Link(message, link)) => self.open_link_menu(message, link, at),
            Some(
                HitId::Message(index)
                | HitId::Reaction(index, _)
                | HitId::Image(index)
                | HitId::PlayMedia(index)
                | HitId::NoteButton(index, _)
                | HitId::Thread(index)
                | HitId::CopyCode(index, _)
                | HitId::ReplyQuote(index),
            ) => self.open_message_menu(index, at),
            Some(HitId::Room(index) | HitId::BarRoom(index)) => self.open_room_menu(index, at),
            Some(HitId::Do(Action::SpaceNext | Action::SpacePrev)) => self.open_space_menu(at),
            Some(
                HitId::ComposerText
                | HitId::Attachment(_)
                | HitId::AttachmentPlay(_)
                | HitId::Pane(Pane::Composer),
            ) => {
                self.open_composer_menu(at);
            }
            _ => {}
        }
    }

    // ----- input ---------------------------------------------------------------------

    /// Applies reaction slot `slot_idx` from the open `Modal::QuickReact` and closes.
    pub(super) fn pick_quick_react(&mut self, slot_idx: usize) {
        let Some(Modal::QuickReact(qr)) = self.modal.take() else {
            return;
        };
        let Some(emoji) = qr.slots.get(slot_idx).copied() else {
            return;
        };
        self.react_with_quick_emoji(&qr.target, emoji);
    }

    /// Morphs the open `Modal::QuickReact` directly into the full `Modal::Emoji` picker,
    /// optionally carrying a typed character into `picker.query`.
    pub(super) fn morph_quick_react_to_picker(&mut self, seed_query: Option<char>) {
        let Some(Modal::QuickReact(qr)) = self.modal.take() else {
            return;
        };
        let Some(index) = self.find_message(&qr.target) else {
            self.show_toast("That message has changed or is gone");
            return;
        };
        self.open_emoji_picker_for_message(index, seed_query);
    }

    /// Builds an [`crate::modal::EmojiPicker`] for `target` when a live resize leaves
    /// `Modal::QuickReact` too narrow to draw; if `target` disappeared, shows the usual
    /// toast and clears modal state.
    pub(crate) fn promote_quick_react_for_draw(
        &mut self,
        target: &MessageRef,
    ) -> Option<crate::modal::EmojiPicker> {
        let Some(index) = self.find_message(target) else {
            self.show_toast("That message has changed or is gone");
            self.bump_modal_gen();
            self.fs_queries.clear_modal();
            return None;
        };
        let message_id = self.messages().get(index)?.id.clone();
        self.want_emotes();
        Some(crate::modal::EmojiPicker::open(
            Some((index, message_id)),
            self.recent_emoji.entries(),
            &self.emotes.catalog,
            self.skin_tone,
        ))
    }

    pub(super) fn react_with_quick_emoji(
        &mut self,
        target: &MessageRef,
        emoji: &'static emojis::Emoji,
    ) {
        let Some(index) = self.find_message(target) else {
            self.show_toast("That message has changed or is gone");
            return;
        };
        if !self.select_for_menu(index) {
            return;
        }
        self.record_recent_unicode(emoji.as_str());
        self.toggle_reaction_named(index, emoji.as_str(), None);
    }

    pub(super) fn on_quick_react_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::QuickReact(qr)) = &mut self.modal else {
            return;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Left | KeyCode::BackTab => qr.step(-1),
            KeyCode::Right | KeyCode::Tab => qr.step(1),
            KeyCode::Enter => {
                let selected = qr.selected;
                if selected < qr.slots.len() {
                    self.pick_quick_react(selected);
                } else {
                    self.morph_quick_react_to_picker(None);
                }
            }
            KeyCode::Char(d @ '1'..='7') if plain => {
                let idx = (d as u8 - b'1') as usize;
                if idx < qr.slots.len() {
                    self.pick_quick_react(idx);
                }
            }
            KeyCode::Char('+' | ' ') if plain => {
                self.morph_quick_react_to_picker(None);
            }
            KeyCode::Char(ch) if plain && (ch.is_alphabetic() || ch == ':') => {
                self.morph_quick_react_to_picker(Some(ch));
            }
            _ => {}
        }
    }

    /// The menu's and standalone Quick-React Pill's share of the mouse: right clicks open
    /// menus, and while either is open a click runs an entry / reaction or closes it.
    /// True if the event was dealt with.
    pub(super) fn menu_mouse(&mut self, mouse: &MouseEvent, hit: Option<HitId>) -> bool {
        let open = self.menu_open();
        let qr_open = self.quick_react_open();
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if qr_open => {
                self.dirty = true;
                match hit {
                    Some(HitId::QuickReact(idx)) => self.pick_quick_react(idx),
                    Some(HitId::QuickReactMore) => self.morph_quick_react_to_picker(None),
                    Some(HitId::Overlay) => {}
                    _ => self.modal = None,
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) if open => {
                self.dirty = true;
                match hit {
                    Some(HitId::Menu(index)) => self.run_menu_at(index),
                    Some(HitId::QuickReact(idx)) => {
                        let picked = self.modal.take().and_then(|modal| {
                            if let Modal::Menu(menu) = modal {
                                let emoji = menu.quick_react.as_ref()?.get(idx).copied()?;
                                let Target::Message(target) = menu.target else {
                                    return None;
                                };
                                Some((target, emoji))
                            } else {
                                None
                            }
                        });
                        if let Some((target, emoji)) = picked {
                            self.react_with_quick_emoji(&target, emoji);
                        }
                    }
                    Some(HitId::QuickReactMore) => {
                        let target = self.modal.take().and_then(|modal| {
                            if let Modal::Menu(menu) = modal
                                && let Target::Message(target) = menu.target
                            {
                                Some(target)
                            } else {
                                None
                            }
                        });
                        if let Some(target) = target {
                            if let Some(index) = self.find_message(&target) {
                                self.open_emoji_picker_for_message(index, None);
                            } else {
                                self.show_toast("That message has changed or is gone");
                            }
                        }
                    }
                    // Its border.
                    Some(HitId::Overlay) => {}
                    // Anywhere else closes it, and does nothing more.
                    _ => self.modal = None,
                }
                true
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if open || qr_open {
                    self.modal = None;
                    self.dirty = true;
                    if matches!(
                        hit,
                        Some(
                            HitId::Menu(_)
                                | HitId::QuickReact(_)
                                | HitId::QuickReactMore
                                | HitId::Overlay
                        )
                    ) {
                        return true;
                    }
                } else if self.modal.is_some()
                    || self.help_open
                    || self.images.viewer_open()
                    || self.video_open()
                {
                    // Another popup has the screen.
                    return false;
                }
                // With mouse capture switched off, a click that was still on its way
                // is the terminal's.
                if !self.mouse {
                    return open || qr_open;
                }
                self.open_menu_at(hit, Anchor::at(mouse.column, mouse.row));
                true
            }
            // Wheel scrolling over an open menu is handled by `App::scroll_at` so native
            // wheel notches and browser `InputEvent::Scroll` share one path.
            _ => false,
        }
    }

    pub(super) fn on_menu_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let quick_slot = if let KeyCode::Char(d @ '1'..='7') = code
            && plain
        {
            let idx = (d as u8 - b'1') as usize;
            match &self.modal {
                Some(Modal::Menu(menu))
                    if menu.quick_react_shown
                        && menu
                            .quick_react
                            .as_ref()
                            .is_some_and(|slots| idx < slots.len()) =>
                {
                    Some(idx)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(idx) = quick_slot {
            let picked = self.modal.take().and_then(|modal| {
                if let Modal::Menu(menu) = modal {
                    let emoji = menu.quick_react.as_ref()?.get(idx).copied()?;
                    let Target::Message(target) = menu.target else {
                        return None;
                    };
                    Some((target, emoji))
                } else {
                    None
                }
            });
            if let Some((target, emoji)) = picked {
                self.react_with_quick_emoji(&target, emoji);
            }
            return;
        }
        let Some(Modal::Menu(menu)) = &mut self.modal else {
            return;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Left => self.modal = None,
            KeyCode::Enter | KeyCode::Char(' ') => {
                let selected = menu.selected;
                self.run_menu_at(selected);
            }
            KeyCode::Char(letter) if plain => menu.jump(letter),
            _ => {}
        }
    }

    // ----- running -------------------------------------------------------------------

    /// Runs the entry at `index` of the open menu. The menu closes first: what runs
    /// may open a popup of its own.
    pub(super) fn run_menu_at(&mut self, index: usize) {
        // Of an entry that asks first, the first Enter or click is only the question.
        if let Some(Modal::Menu(menu)) = &mut self.modal
            && let Some(run) = menu.asks_first(index)
        {
            menu.selected = index;
            if self.pressed(About::Entry(run)) != Pressed::Yes {
                return;
            }
        }
        let Some(Modal::Menu(menu)) = self.modal.take() else {
            return;
        };
        // A line that only says something: choosing it just closes the menu.
        let Some(run) = menu.run_at(index) else {
            return;
        };
        match menu.target {
            Target::Message(wanted) => {
                let Some(index) = self.find_message(&wanted) else {
                    self.show_toast("That message has changed or is gone");
                    return;
                };
                if !self.select_for_menu(index) {
                    return;
                }
                match run {
                    Run::Do(Action::React) => self.open_emoji_picker_for_message(index, None),
                    Run::Do(action) => self.perform(action),
                    Run::CopyPermalink => self.copy_permalink(index),
                    Run::CopyCode(block) => self.copy_code_block(index, block),
                    Run::ReadBy => {
                        let read_by = &self.messages()[index].read_by;
                        let items = menu::read_by_items(read_by);
                        let Some(target) = self.message_ref(index) else {
                            return;
                        };
                        self.show_menu(Target::Message(target), "Read by", items, menu.anchor);
                    }
                    Run::IgnoreUser => {
                        if let Some(user_id) = self.messages()[index].sender_id.clone() {
                            self.send_ignore_user(user_id, true);
                        }
                    }
                    Run::UnignoreUser => {
                        if let Some(user_id) = self.messages()[index].sender_id.clone() {
                            self.send_ignore_user(user_id, false);
                        }
                    }
                    Run::Report => self.open_report_modal(index),
                    Run::BanUser => self.open_ban_confirm_from_message(index),
                    Run::VotePoll => self.open_poll_vote(index),
                    Run::EndPoll => self.end_poll(index),
                    Run::OpenLink
                    | Run::CopyLink
                    | Run::OpenRoom
                    | Run::MarkRead
                    | Run::MarkUnread
                    | Run::Notifications
                    | Run::ClearDraft
                    | Run::Paste => {}
                }
            }
            Target::Link { message, url } => {
                let found = self
                    .find_message(&message)
                    .and_then(|index| Some((index, self.find_link(index, &url)?)));
                let Some((index, link)) = found else {
                    self.show_toast("That link is no longer there");
                    return;
                };
                self.select_for_menu(index);
                match run {
                    Run::OpenLink => {
                        self.open_link(index, link);
                    }
                    Run::CopyLink => {
                        self.pending_copy = Some(url.into());
                        self.show_toast("Link copied");
                    }
                    Run::Do(_)
                    | Run::CopyPermalink
                    | Run::ReadBy
                    | Run::CopyCode(_)
                    | Run::OpenRoom
                    | Run::MarkRead
                    | Run::MarkUnread
                    | Run::Notifications
                    | Run::ClearDraft
                    | Run::Paste
                    | Run::IgnoreUser
                    | Run::UnignoreUser
                    | Run::Report
                    | Run::BanUser
                    | Run::VotePoll
                    | Run::EndPoll => {}
                }
            }
            Target::Room { id, kind } => {
                let Some((index, at)) = self.find_room(&id, kind) else {
                    self.show_toast("That room has changed or is no longer listed");
                    return;
                };
                match run {
                    Run::OpenRoom => self.perform(Action::OpenRoom(index)),
                    Run::MarkRead => {
                        self.mark_room_read(index);
                    }
                    Run::MarkUnread => {
                        self.mark_room_unread(index);
                    }
                    Run::Notifications => self.open_info(Some(index), Some(InfoRow::Notify)),
                    Run::Do(action) => self.perform_for_room(at, action),
                    Run::CopyPermalink
                    | Run::ReadBy
                    | Run::OpenLink
                    | Run::CopyLink
                    | Run::CopyCode(_)
                    | Run::ClearDraft
                    | Run::Paste
                    | Run::IgnoreUser
                    | Run::UnignoreUser
                    | Run::Report
                    | Run::BanUser
                    | Run::VotePoll
                    | Run::EndPoll => {}
                }
            }
            Target::Space { id } => {
                if self.space != id {
                    self.show_toast("The room list now shows another space");
                    return;
                }
                if let Run::Do(action) = run {
                    self.perform(action);
                }
            }
            Target::Composer { room_id } => {
                if self.room_id().as_deref() != Some(room_id.as_str()) {
                    return;
                }
                self.set_focus(Pane::Composer);
                match run {
                    Run::Do(Action::React) => self.open_emoji_picker_for_message(index, None),
                    Run::Do(action) => self.perform(action),
                    Run::ClearDraft => {
                        self.clear_draft();
                    }
                    Run::Paste => {
                        self.request_clipboard_paste();
                    }
                    Run::CopyPermalink
                    | Run::ReadBy
                    | Run::OpenLink
                    | Run::CopyLink
                    | Run::CopyCode(_)
                    | Run::OpenRoom
                    | Run::MarkRead
                    | Run::MarkUnread
                    | Run::Notifications
                    | Run::IgnoreUser
                    | Run::UnignoreUser
                    | Run::Report
                    | Run::BanUser
                    | Run::VotePoll
                    | Run::EndPoll => {}
                }
            }
        }
    }

    /// Performs a room-level action for the room at place `at` of the room list.
    /// Those actions are about the room under the list's cursor, so the cursor is
    /// put there for the moment; focus and cursor are as before afterwards.
    ///
    /// Only for the actions named here. They open a popup or send a command and
    /// touch neither focus nor cursor; one that did (opening a room, say) would have
    /// its effect undone by the restoring below, so nothing else gets through.
    fn perform_for_room(&mut self, at: usize, action: Action) {
        if !matches!(
            action,
            Action::RoomInfo
                | Action::LeaveRoom
                | Action::OpenGallery
                | Action::OpenThreads
                | Action::ArchiveRoom
                | Action::CatchUp
                | Action::Manage(
                    Click::Favourite
                        | Click::LowPriority
                        | Click::AddToSpace
                        | Click::RemoveFromSpace
                )
        ) {
            debug_assert!(false, "not a room action of the menu: {action:?}");
            return;
        }
        let before = (self.focus, self.sidebar.cursor);
        self.focus = Pane::Sidebar;
        self.sidebar.cursor = at;
        self.perform(action);
        debug_assert_eq!((self.focus, self.sidebar.cursor), (Pane::Sidebar, at));
        (self.focus, self.sidebar.cursor) = before;
    }

    /// Tells the server that everything in that room has been read. The room need
    /// not be the open one. Returns `false` if refused while the live worker is down.
    pub(super) fn mark_room_read(&mut self, index: usize) -> bool {
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; cannot mark as read right now");
            return false;
        }
        let public = self.read_receipts;
        // The worker takes the mark back along with the receipt.
        self.unmark_unread(index);
        self.no_unread_line_after_marking_read(index);
        let Some(room) = self.rooms.get_mut(index) else {
            return false;
        };
        // Shown at once; the next room list from the server has the last word.
        room.unread = 0;
        room.bold = false;
        room.mention = false;
        room.mentions = 0;
        if let Some(matrix) = &self.matrix {
            // About the room, also while one of its threads is open.
            matrix.send(MatrixCmd::MarkRead {
                room_id: room.id.clone(),
                public,
            });
        }
        true
    }

    fn copy_permalink(&mut self, index: usize) {
        let link = self.messages().get(index).and_then(|message| {
            let Some(ItemRef::Event(event)) = &message.item else {
                return None;
            };
            menu::permalink(&self.room_id()?, event, self.user_id.as_deref())
        });
        match link {
            Some(link) => {
                self.pending_copy = Some(link.into());
                self.show_toast("Link copied");
            }
            None => self.show_toast("This message has no link"),
        }
    }
}

#[cfg(test)]
mod tests;
