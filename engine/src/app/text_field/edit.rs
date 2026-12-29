//! What is typed into a shell's own text field (`InputEvent::Edit`) comes as the whole text and the
//! place of the caret, not key by key. Here it goes into the field that has the keys. In the
//! message box the difference is worked out first, so that mentions and the undo steps stay whole.

use super::focused::{LineTarget, Target};
use crate::action::Pane;
use crate::app::{App, thread_list};
use crate::composer::clean_raw;
use crate::devices::{KeysStage, SessionStage};
use crate::lineedit::{EditOutcome, LineEdit};
use crate::manage::{NewPopup, SettingSubview, Stage as NewStage};
use crate::modal::Modal;
use crate::saved::{RemindForm, Stage as SavedStage};
use crate::time::Instant;
use crate::ui::hit::InputTarget;

impl App {
    /// An [`InputEvent::Edit`](crate::input::InputEvent::Edit): the whole text of the
    /// shell's field and its caret replace the text and cursor of the target in focus,
    /// as one edit of it. Not a paste: nothing is attached, and a line target's text is
    /// set, not inserted into. An edit that changes nothing does nothing. True if the
    /// composer's text changed: the caller then runs what typing runs after (the typing
    /// notice, the draft).
    pub(in crate::app) fn on_edit(&mut self, text: &str, cursor: usize) -> bool {
        let target = match self.text_target() {
            None => return false,
            Some(Target::Composer { .. }) => {
                let changed = self.edit_composer_text(text, cursor);
                if changed {
                    self.enter_let_go();
                }
                return changed;
            }
            Some(Target::Line(target)) => target,
        };
        let outcome = self.edit_line(target, text, cursor);
        if outcome.changed() {
            self.enter_let_go();
        }
        if outcome != EditOutcome::Ignored {
            self.dirty = true;
            // Typing defers a verification request (as a key does).
            self.verify.last_key = Some(Instant::now());
        }
        false
    }

    /// The composer's side of [`Self::on_edit`]: the change as one splice, which the
    /// pills follow. True if the text changed.
    fn edit_composer_text(&mut self, raw: &str, cursor: usize) -> bool {
        let raw_cursor = floor_char_boundary(raw, cursor);
        // What the composer would keep of it, and the caret in that; the text as it is
        // stays so (a draft can hold what typing would not leave, a tab say).
        let (text, at) = if raw == self.composer.text() {
            (raw.to_owned(), raw_cursor)
        } else {
            (clean_raw(raw), clean_raw(&raw[..raw_cursor]).len())
        };
        let at = crate::composer::floor_grapheme(&text, at);
        let changed = text != self.composer.text();
        if !changed && at == self.composer.cursor() {
            return false;
        }
        self.dirty = true;
        self.verify.last_key = Some(Instant::now());
        self.cancel_pending_jump();
        // From the messages: the composer takes the focus first, as with a paste.
        if self.focus != Pane::Composer {
            self.set_focus(Pane::Composer);
        }
        if !changed {
            self.composer.set_cursor(at);
            self.sync_completion();
            return false;
        }
        let (start, old_end, new_end) = splice(self.composer.text(), &text);
        self.composer
            .replace_range(start..old_end, &text[start..new_end]);
        self.adjust_marks_for_splice(start, old_end, new_end);
        self.composer.set_cursor(at);
        self.allow_text_edit_reopen_completion();
        true
    }

    /// The line target's side of [`Self::on_edit`]: its text and cursor are set, then
    /// what a paste into it runs after (refilter, a new search, an error cleared, …).
    pub(super) fn edit_line(
        &mut self,
        target: LineTarget,
        raw: &str,
        cursor: usize,
    ) -> EditOutcome {
        use EditOutcome::Ignored;
        let set = |field: &mut LineEdit| field.set_text(raw, cursor);
        let target = match target {
            LineTarget::RoomFilter => {
                let outcome = set(&mut self.sidebar.filter);
                if outcome != Ignored {
                    self.sidebar.filter_active = true;
                    self.cancel_pending_jump();
                }
                if outcome.changed() {
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
                return outcome;
            }
            LineTarget::Input(target) => target,
        };
        let modal = &mut self.modal;
        match target {
            InputTarget::Login(slot) => match modal {
                Some(Modal::Login(form)) => {
                    let outcome = form.field_at_mut(slot).map_or(Ignored, set);
                    if outcome.changed() {
                        form.clear_attempt_error();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Recovery => match modal {
                Some(Modal::Recovery(form)) => set(&mut form.key),
                _ => Ignored,
            },
            InputTarget::DownloadDir => match modal {
                Some(Modal::Settings(menu)) => menu.editing.as_mut().map_or(Ignored, set),
                _ => Ignored,
            },
            InputTarget::EmojiQuery => match modal {
                Some(Modal::Emoji(picker)) => {
                    let outcome = set(&mut picker.query);
                    if outcome.changed() {
                        picker.refilter();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::PaletteQuery => match modal {
                Some(Modal::Palette(palette)) => {
                    let outcome = set(&mut palette.query);
                    if outcome.changed() {
                        palette.on_query_changed();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::SearchQuery => {
                let outcome = match modal {
                    Some(Modal::Search(bar)) => set(&mut bar.query),
                    _ => Ignored,
                };
                if outcome.changed() {
                    self.search_restart();
                }
                outcome
            }
            InputTarget::GlobalSearchQuery => {
                let outcome = match modal {
                    Some(Modal::GlobalSearch(search)) => set(&mut search.query),
                    _ => Ignored,
                };
                if outcome.changed() {
                    self.on_global_search_query_changed();
                }
                outcome
            }
            InputTarget::NewField(slot) => {
                let Some(Modal::New(popup)) = modal else {
                    return Ignored;
                };
                let stage = popup.stage;
                let outcome = popup.field_at_mut(slot).map_or(Ignored, set);
                if slot != NewPopup::MESSAGE && outcome.changed() {
                    popup.error = None;
                    match stage {
                        NewStage::Direct | NewStage::Invite => self.on_user_search_input_changed(),
                        NewStage::Browse => self.on_dir_search_input_changed(),
                        NewStage::Choose
                        | NewStage::Create
                        | NewStage::CreateSpace
                        | NewStage::Preview => {}
                    }
                }
                outcome
            }
            InputTarget::InfoEdit(row) => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.field_mut() {
                    Some((typed_in, field)) if typed_in == row => set(field),
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::InfoFilter => match modal {
                Some(Modal::RoomInfo(info)) => info.apply_filter(set),
                _ => Ignored,
            },
            InputTarget::BanReason => match modal {
                Some(Modal::RoomInfo(info)) => info
                    .on_top
                    .reason_mut()
                    .map_or(Ignored, |p| set(&mut p.reason)),
                Some(Modal::UserInfo(popup)) => popup
                    .on_top
                    .reason_mut()
                    .map_or(Ignored, |p| set(&mut p.reason)),
                _ => Ignored,
            },
            InputTarget::VerifyPassword => match modal {
                Some(Modal::Verify(popup)) => popup.password.as_mut().map_or(Ignored, set),
                _ => Ignored,
            },
            InputTarget::IgnoredFilter => match modal {
                Some(Modal::IgnoredUsers(popup)) => {
                    let outcome = set(&mut popup.filter);
                    if outcome.changed() {
                        popup.refilter();
                        popup.place.scroll = 0;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::ReportReason => match modal {
                Some(Modal::Report(form)) => {
                    let outcome = set(&mut form.reason);
                    if outcome.changed() {
                        form.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::ReasonConfirm => match modal {
                Some(Modal::ReasonConfirm(popup)) => {
                    let outcome = set(&mut popup.reason);
                    if outcome.changed() {
                        popup.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Devices(slot) => match modal {
                Some(Modal::Login(form)) => form
                    .code
                    .as_mut()
                    .and_then(|code| code.digits_mut())
                    .map_or(Ignored, |digits| digits.edit(set)),
                Some(Modal::Sessions(popup)) => match &mut popup.stage {
                    SessionStage::Rename(rename) => {
                        let outcome = set(&mut rename.name);
                        if outcome.changed() {
                            rename.error = None;
                        }
                        outcome
                    }
                    SessionStage::SignOut(sign_out) => {
                        let outcome = sign_out.password.as_mut().map_or(Ignored, set);
                        if outcome.changed() {
                            sign_out.error = None;
                        }
                        outcome
                    }
                    SessionStage::Grant(grant) => grant
                        .digits_mut()
                        .map_or(Ignored, |digits| digits.edit(set)),
                    SessionStage::List => Ignored,
                },
                Some(Modal::Keys(popup)) => match &mut popup.stage {
                    KeysStage::Export(form) => {
                        let outcome = form.field_mut(slot).map_or(Ignored, set);
                        if outcome.changed() {
                            form.error = None;
                        }
                        outcome
                    }
                    KeysStage::Import(form) => {
                        let outcome = form.field_mut(slot).map_or(Ignored, set);
                        if outcome.changed() {
                            form.error = None;
                        }
                        outcome
                    }
                    KeysStage::SetUp(form) => {
                        let outcome = form.password_mut().map_or(Ignored, set);
                        if outcome.changed()
                            && let crate::recovery::SetUpStep::Password { rejected, .. } =
                                &mut form.step
                        {
                            *rejected = false;
                        }
                        outcome
                    }
                    KeysStage::Key(shown) => match &mut shown.save {
                        Some(save) if save.request.is_none() => {
                            let outcome = set(&mut save.path);
                            if outcome.changed() {
                                save.error = None;
                            }
                            outcome
                        }
                        _ => Ignored,
                    },
                    KeysStage::Catch(form) => {
                        let outcome = form.field_mut().map_or(Ignored, set);
                        if outcome.changed() {
                            form.typed();
                        }
                        outcome
                    }
                    KeysStage::Status => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::OwnProfileName => match modal {
                Some(Modal::OwnProfile(form)) => {
                    let outcome = set(&mut form.display_name);
                    if outcome.changed() {
                        form.dirty_name = true;
                        form.error = None;
                        form.notice = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::OwnProfileAvatar => match modal {
                Some(Modal::OwnProfile(form)) => {
                    let outcome = set(&mut form.avatar_path);
                    if outcome.changed() {
                        form.error = None;
                        form.notice = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::RoomSettingEncrypt => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                    Some(SettingSubview::EncryptConfirm { confirm, error, .. }) => {
                        let outcome = set(confirm);
                        if outcome.changed() {
                            *error = None;
                        }
                        outcome
                    }
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::RoomSettingAvatar => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                    Some(SettingSubview::Picture {
                        path,
                        error,
                        notice,
                        ..
                    }) => {
                        let outcome = set(path);
                        if outcome.changed() {
                            *error = None;
                            *notice = None;
                        }
                        outcome
                    }
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::RoomSettingAlias => match modal {
                Some(Modal::RoomInfo(info)) => match info.on_top.page_mut() {
                    Some(SettingSubview::Addresses {
                        input,
                        error,
                        notice,
                        ..
                    }) => {
                        let outcome = set(input);
                        if outcome.changed() {
                            *error = None;
                            *notice = None;
                        }
                        outcome
                    }
                    _ => Ignored,
                },
                _ => Ignored,
            },
            InputTarget::PollQuestion => match modal {
                Some(Modal::PollForm(form)) => {
                    let outcome = set(&mut form.question);
                    if outcome.changed() {
                        form.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::PollAnswer(i) => match modal {
                Some(Modal::PollForm(form)) => {
                    let outcome = form.answers.get_mut(i).map_or(Ignored, set);
                    if outcome.changed() {
                        form.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::StickerFilter => match modal {
                Some(Modal::Stickers(picker)) => {
                    let outcome = set(&mut picker.filter);
                    if outcome.changed() {
                        picker.refilter();
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::ThreadsFilter => match modal {
                Some(Modal::Threads(popup)) => {
                    let outcome = set(&mut popup.filter);
                    if outcome.changed() {
                        thread_list::refilter(popup);
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Keyword => match modal {
                Some(Modal::Keywords(popup)) => {
                    let outcome = set(&mut popup.input);
                    if outcome.changed() {
                        popup.error = None;
                    }
                    outcome
                }
                _ => Ignored,
            },
            InputTarget::Reminder => match modal {
                Some(Modal::Saved(popup)) => match &mut popup.stage {
                    SavedStage::Remind(form) => {
                        let outcome = set(&mut form.input);
                        if outcome != Ignored {
                            form.select(RemindForm::TYPED);
                        }
                        if outcome.changed() {
                            form.error = None;
                        }
                        outcome
                    }
                    SavedStage::List => Ignored,
                },
                _ => Ignored,
            },
        }
    }
}

/// `at` at most `text`'s length and moved down to a character boundary.
fn floor_char_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The one splice that turns `old` into `new`: `old[start..old_end]` is replaced by
/// `new[start..new_end]`, and what is before and after stays (the longest common start,
/// then the longest common end of the rest). Each on a character boundary of both.
fn splice(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let room = old.len().min(new.len()) - start;
    let mut end = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
        end -= 1;
    }
    (start, old.len() - end, new.len() - end)
}

#[cfg(test)]
mod tests;
