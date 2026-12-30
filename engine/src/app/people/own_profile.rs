//! The user's own name and picture: the window that changes them, and what changes on the screen
//! when they do. A name for one room only is set in Room info.

use crate::app::App;
use crate::files::Source;
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{MatrixCmd, OwnProfile, OwnProfileAction, fallback_localpart};
use crate::modal::Modal;
use crate::model::MsgKind;
use crate::people::{OwnProfilePopup, PROFILE_NAME_MAX};
use crate::text::is_blank;
use crate::ui::hit::InputTarget;

/// The display name to set from what was typed (`None` clears it), after the checks
/// every way of setting it shares.
pub(in crate::app) fn checked_display_name(typed: &str) -> Result<Option<String>, &'static str> {
    let cleaned = crate::manage::clean_input(typed.trim());
    if cleaned.len() > PROFILE_NAME_MAX {
        return Err("That display name is too long.");
    }
    Ok((!is_blank(&cleaned)).then_some(cleaned))
}

impl App {
    pub(in crate::app) fn own_profile_summary(&self) -> String {
        let name = self
            .own_profile
            .as_ref()
            .and_then(|p| p.display_name.clone())
            .or_else(|| self.user_id.as_deref().map(fallback_localpart));
        let has_avatar = self
            .own_profile
            .as_ref()
            .is_some_and(|p| p.avatar.is_some());
        match (name, has_avatar) {
            (Some(n), true) => format!("{n} · photo"),
            (Some(n), false) => n,
            (None, _) => "Edit…".to_owned(),
        }
    }

    pub(in crate::app) fn own_profile_hint(&self) -> Option<String> {
        let uid = self.user_id.as_deref()?;
        Some(
            self.own_profile
                .as_ref()
                .and_then(|p| p.display_or_localpart(None, Some(uid)))
                .unwrap_or_else(|| fallback_localpart(uid)),
        )
    }

    pub(in crate::app) fn open_own_profile(&mut self) {
        let form = OwnProfilePopup::new(self.user_id.clone(), self.own_profile.as_ref());
        self.open_modal(Modal::OwnProfile(form));
    }

    pub(in crate::app) fn on_own_profile(&mut self, profile: OwnProfile) {
        self.own_profile = Some(profile.clone());
        let uid = self.user_id.clone();

        if let Some(Modal::OwnProfile(form)) = &mut self.modal {
            form.sync_from(&profile);
        }
        if let Some(Modal::UserInfo(info)) = &mut self.modal
            && uid.as_deref() == Some(info.user_id.as_str())
            && let Some(p) = &mut info.profile
        {
            p.display_name = profile
                .effective_display_name(info.room_id.as_deref())
                .map(str::to_owned);
            p.avatar = profile.avatar.clone();
        }

        let mut any_changed = false;
        let open_active = self.open_index();
        let has_thread = self.threads.open.is_some();

        for (idx, room) in self.rooms.iter_mut().enumerate() {
            let Some(eff) = profile.display_or_localpart(Some(&room.id), uid.as_deref()) else {
                continue;
            };
            let mut room_changed = false;
            for msg in &mut room.messages {
                if msg.own
                    && !matches!(msg.kind, MsgKind::System | MsgKind::ReadMarker)
                    && msg.sender != eff
                {
                    msg.sender = eff.clone();
                    // What the SDK found was about the name the message had: whether
                    // the new one is someone else's too is worked out anew from what
                    // is loaded (the SDK says it with its next update).
                    msg.sender_ambiguous = false;
                    room_changed = true;
                }
            }
            if room_changed {
                self.complete.mark_namesakes(&room.id, &mut room.messages);
            }
            if room_changed && Some(idx) == open_active {
                any_changed = true;
            }
        }

        if has_thread
            && let Some(active_id) = open_active
                .and_then(|open| self.rooms.get(open))
                .map(|r| r.id.as_str())
            && let Some(eff) = profile.display_or_localpart(Some(active_id), uid.as_deref())
            && let Some(view) = &mut self.threads.open
        {
            let complete = &self.complete;
            view.rename_own_sender(&eff, &|messages| {
                complete.mark_namesakes(active_id, messages);
            });
            any_changed = true;
        }

        if any_changed {
            self.row_cache = None;
            self.timeline_rev += 1;
            self.repaint = true;
        }
        self.dirty = true;
    }

    pub(in crate::app) fn on_own_profile_result(
        &mut self,
        what: OwnProfileAction,
        result: Result<(), String>,
    ) {
        let done = match &what {
            OwnProfileAction::DisplayName => "Display name updated",
            OwnProfileAction::Avatar => "Avatar updated",
            OwnProfileAction::RemoveAvatar => "Avatar removed",
        };
        match &mut self.modal {
            Some(Modal::OwnProfile(form)) if form.pending.as_ref() == Some(&what) => {
                form.pending = None;
                form.busy = None;
                match result {
                    Ok(()) => {
                        form.error = None;
                        form.notice = Some(done.to_owned());
                        match what {
                            OwnProfileAction::DisplayName => {
                                form.dirty_name = false;
                                let cleaned =
                                    crate::manage::clean_input(form.display_name.as_str().trim());
                                form.current_name = (!is_blank(&cleaned)).then_some(cleaned);
                            }
                            OwnProfileAction::Avatar => {
                                form.avatar_path.clear();
                                form.avatar_file = None;
                            }
                            OwnProfileAction::RemoveAvatar => {
                                form.current_avatar = None;
                                form.set_focus(form.focus);
                            }
                        }
                    }
                    Err(err) => {
                        form.error = Some(err);
                    }
                }
            }
            _ => match result {
                Ok(()) => self.show_toast(done),
                Err(err) => self.show_toast(err),
            },
        }
    }

    pub(in crate::app) fn escape_own_profile(&mut self) {
        if let Some(Modal::OwnProfile(form)) = &mut self.modal {
            if form.pending.is_some() {
                return;
            }
            if form.busy.is_some() && self.fs_queries.avatar_prepare.is_some() {
                form.busy = None;
                self.fs_queries.clear_avatar_and_drops();
                return;
            }
            if form.busy.is_some() {
                return;
            }
        }
        self.modal = None;
        self.bump_modal_gen();
        self.fs_queries.clear_avatar_and_drops();
    }

    pub(in crate::app) fn finish_own_profile_drop(
        &mut self,
        focus: usize,
        field_snapshot: &str,
        first_line: &str,
        result: Result<Option<std::path::PathBuf>, &'static str>,
    ) {
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() {
            return;
        }
        if form.notice.as_deref() == Some("Looking…") {
            form.notice = None;
        }
        match result {
            Ok(Some(path)) => {
                form.avatar_path.set(path.display().to_string());
                form.set_focus(OwnProfilePopup::SET_AVATAR);
                form.error = None;
                form.notice = None;
            }
            Err(err) => {
                form.error = Some(err.to_owned());
                form.notice = None;
            }
            Ok(None) => {
                if form.focus != focus {
                    return;
                }
                let target = match form.focus {
                    OwnProfilePopup::NAME_INPUT if form.display_name.as_str() == field_snapshot => {
                        InputTarget::OwnProfileName
                    }
                    OwnProfilePopup::AVATAR_PATH if form.avatar_path.as_str() == field_snapshot => {
                        InputTarget::OwnProfileAvatar
                    }
                    _ => return,
                };
                self.edit_line(target, |field| field.paste(first_line));
            }
        }
    }

    pub(in crate::app) fn click_own_profile_slot(&mut self, slot: usize) {
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() {
            return;
        }
        form.set_focus(slot);
        match slot {
            OwnProfilePopup::SAVE_NAME => self.submit_own_display_name(),
            OwnProfilePopup::SET_AVATAR => self.submit_own_avatar(),
            OwnProfilePopup::REMOVE_AVATAR => self.submit_remove_avatar(),
            _ => {}
        }
    }

    pub(in crate::app) fn on_own_profile_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let focus = match &self.modal {
            Some(Modal::OwnProfile(form)) => {
                if form.busy.is_some() {
                    return;
                }
                form.focus
            }
            _ => return,
        };
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // In the browser the avatar field is the file picker's: nothing to complete or
        // type, and Backspace or Delete takes the picture picked off again.
        let browser = self.platform.is_browser();
        match (code, mods) {
            (KeyCode::Tab, KeyModifiers::NONE) => {
                if focus == OwnProfilePopup::AVATAR_PATH
                    && !browser
                    && self.complete_own_avatar_path()
                {
                    return;
                }
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.step(1);
                }
            }
            (KeyCode::BackTab, _) => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.step(-1);
                }
            }
            (KeyCode::Up, KeyModifiers::NONE)
                if focus != OwnProfilePopup::NAME_INPUT
                    && focus != OwnProfilePopup::AVATAR_PATH =>
            {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.step(-1);
                }
            }
            (KeyCode::Down, KeyModifiers::NONE)
                if focus != OwnProfilePopup::NAME_INPUT
                    && focus != OwnProfilePopup::AVATAR_PATH =>
            {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.step(1);
                }
            }
            (KeyCode::Left, KeyModifiers::NONE) if focus == OwnProfilePopup::REMOVE_AVATAR => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.set_focus(OwnProfilePopup::SET_AVATAR);
                }
            }
            (KeyCode::Right, KeyModifiers::NONE) if focus == OwnProfilePopup::SET_AVATAR => {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.set_focus(OwnProfilePopup::REMOVE_AVATAR);
                }
            }
            (KeyCode::Enter, _) if plain => match focus {
                OwnProfilePopup::NAME_INPUT | OwnProfilePopup::SAVE_NAME => {
                    self.submit_own_display_name();
                }
                OwnProfilePopup::AVATAR_PATH | OwnProfilePopup::SET_AVATAR => {
                    self.submit_own_avatar();
                }
                OwnProfilePopup::REMOVE_AVATAR => self.submit_remove_avatar(),
                _ => {}
            },
            _ => match focus {
                OwnProfilePopup::NAME_INPUT => {
                    self.type_in(InputTarget::OwnProfileName, code, mods);
                }
                OwnProfilePopup::AVATAR_PATH if !browser => {
                    self.type_in(InputTarget::OwnProfileAvatar, code, mods);
                }
                OwnProfilePopup::AVATAR_PATH
                    if matches!(code, KeyCode::Backspace | KeyCode::Delete) =>
                {
                    if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                        form.avatar_path.clear();
                        form.avatar_file = None;
                        form.error = None;
                        form.notice = None;
                    }
                }
                _ => {}
            },
        }
    }

    fn complete_own_avatar_path(&mut self) -> bool {
        let current = match &mut self.modal {
            Some(Modal::OwnProfile(form)) => {
                let current = form.avatar_path.as_str().to_owned();
                if current.is_empty() {
                    return false;
                }
                current
            }
            _ => return false,
        };
        if self.fs_queries.path_complete.as_ref().is_some_and(|p| {
            p.target == crate::app::fs_query::PathFieldTarget::OwnAvatar && p.current == current
        }) {
            return true;
        }
        if let Some(Modal::OwnProfile(form)) = &mut self.modal {
            form.error = None;
            form.notice = Some("Looking…".to_owned());
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.path_complete = Some(crate::app::fs_query::PendingPathComplete {
            id,
            started_at: crate::time::Instant::now(),
            modal_gen: self.modal_gen,
            target: crate::app::fs_query::PathFieldTarget::OwnAvatar,
            current: current.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::PathFieldComplete {
                target: crate::app::fs_query::PathFieldTarget::OwnAvatar,
                current,
            },
        });
        true
    }

    pub(in crate::app) fn finish_own_avatar_complete(
        &mut self,
        current: &str,
        completion: Option<crate::upload::Completion>,
    ) {
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() || form.avatar_path.as_str() != current {
            return;
        }
        match completion {
            Some(completion) => {
                let changed = completion.text != current;
                let has_options = !completion.options.is_empty();
                if changed {
                    form.avatar_path.set(&completion.text);
                }
                form.error = None;
                form.notice = crate::app::format_completion_options(&completion.options);
                if !changed && !has_options && form.focus == OwnProfilePopup::AVATAR_PATH {
                    form.step(1);
                }
            }
            None => {
                form.notice = None;
                form.error = Some("No file or folder matches.".to_owned());
            }
        }
    }

    fn submit_own_display_name(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        form.error = None;
        form.notice = None;
        let target = match checked_display_name(form.display_name.as_str()) {
            Ok(target) => target,
            Err(error) => {
                form.error = Some(error.to_owned());
                return;
            }
        };
        if target == form.current_name {
            form.dirty_name = false;
            form.notice = Some("Display name is already up to date.".to_owned());
            return;
        }
        if !connected || self.user_id.is_none() {
            form.error = Some(if self.user_id.is_none() {
                "Sign in to update your display name.".to_owned()
            } else {
                offline_reason.to_owned()
            });
            return;
        }
        form.busy = Some("Saving display name…");
        form.pending = Some(OwnProfileAction::DisplayName);
        self.send_matrix(MatrixCmd::SetOwnDisplayName { name: target });
    }

    fn submit_own_avatar(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let limit = self.attach.limit;
        let signed_in = self.user_id.is_some();
        let browser = self.platform.is_browser();
        let (raw, picked) = match &mut self.modal {
            Some(Modal::OwnProfile(form)) => {
                if form.busy.is_some() {
                    return;
                }
                form.error = None;
                form.notice = None;
                (
                    form.avatar_path.as_str().trim().to_owned(),
                    form.avatar_file.clone(),
                )
            }
            _ => return,
        };
        if browser {
            // Nothing picked yet: Set avatar (or Enter) opens the picker for one.
            let Some(source) = picked else {
                self.pick_files(true, false);
                return;
            };
            let source = match crate::app::validate_avatar_source(&source, limit).map(|()| source) {
                Ok(source) => source,
                Err(err) => {
                    if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                        form.error = Some(err);
                    }
                    return;
                }
            };
            if !connected || !signed_in {
                if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                    form.error = Some(if !signed_in {
                        "Sign in to update your avatar.".to_owned()
                    } else {
                        offline_reason.to_owned()
                    });
                }
                return;
            }
            if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                form.busy = Some("Uploading avatar…");
                form.pending = Some(OwnProfileAction::Avatar);
            }
            self.send_matrix(MatrixCmd::SetOwnAvatar {
                source,
                metadata: self.picture_metadata(),
            });
            return;
        }
        if raw.is_empty() {
            if let Some(Modal::OwnProfile(form)) = &mut self.modal {
                form.error = Some("Enter an image file path first.".to_owned());
            }
            return;
        }
        if let Some(Modal::OwnProfile(form)) = &mut self.modal {
            form.busy = Some("Checking picture…");
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.avatar_prepare = Some(crate::app::fs_query::PendingAvatarPrepare {
            id,
            started_at: crate::time::Instant::now(),
            decoding_since: None,
            modal_gen: self.modal_gen,
            target: crate::app::fs_query::PathFieldTarget::OwnAvatar,
            room_id: None,
            raw: raw.clone(),
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::AvatarPrepare {
                target: crate::app::fs_query::PathFieldTarget::OwnAvatar,
                raw,
                limit,
            },
        });
    }

    pub(in crate::app) fn finish_own_avatar_prepare(
        &mut self,
        result: Result<std::path::PathBuf, String>,
    ) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let signed_in = self.user_id.is_some();
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        if form.pending.is_some() {
            return;
        }
        form.busy = None;
        let path = match result {
            Ok(path) => path,
            Err(err) => {
                form.error = Some(err);
                return;
            }
        };
        if !connected || !signed_in {
            form.error = Some(if !signed_in {
                "Sign in to update your avatar.".to_owned()
            } else {
                offline_reason.to_owned()
            });
            return;
        }
        form.busy = Some("Uploading avatar…");
        form.pending = Some(OwnProfileAction::Avatar);
        self.send_matrix(MatrixCmd::SetOwnAvatar {
            source: Source::Path(path),
            metadata: self.picture_metadata(),
        });
    }

    fn submit_remove_avatar(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let signed_in = self.user_id.is_some();
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        form.error = None;
        form.notice = None;
        if form.current_avatar.is_none() {
            return;
        }
        if !connected || !signed_in {
            form.error = Some(if !signed_in {
                "Sign in to remove your avatar.".to_owned()
            } else {
                offline_reason.to_owned()
            });
            return;
        }
        form.busy = Some("Removing avatar…");
        form.pending = Some(OwnProfileAction::RemoveAvatar);
        self.send_matrix(MatrixCmd::RemoveOwnAvatar);
    }
}

#[cfg(test)]
mod tests;
