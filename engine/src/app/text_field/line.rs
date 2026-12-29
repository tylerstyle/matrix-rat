//! One text field of one line, by its name (`InputTarget`): where it is (`App::line_mut`), what
//! follows when its text has changed (`App::line_changed`), and what brings the keys to it
//! (`App::focus_line`). A key, a paste, a click and the phone's own text field all come through
//! here, so that none of them can forget a part. A new field gets its line in each of the three:
//! it does not compile without. When a field has the keys, `focused.rs` says.

use super::focused::LineTarget;
#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
use super::{TextKind, focused::Focused};
use crate::app::{App, thread_list};
use crate::devices::{KeysStage, SessionStage};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::{EditKeys, EditOutcome, LineEdit};
use crate::manage::{InfoRow, NewPopup, RoomSetting, SettingSubview, Stage as NewStage};
use crate::modal::{Modal, ReportForm};
use crate::people::OwnProfilePopup;
use crate::recovery::SetUpStep;
use crate::saved::{RemindForm, Stage as SavedStage};
use crate::ui::hit::InputTarget;

impl From<InputTarget> for LineTarget {
    fn from(target: InputTarget) -> Self {
        Self::Input(target)
    }
}

impl App {
    /// Changes the field `target` with `edit`, and does what follows if its text is another
    /// one then. Nothing happens where the field takes no text now (see [`Self::line_mut`]).
    pub(in crate::app) fn edit_line(
        &mut self,
        target: impl Into<LineTarget>,
        edit: impl FnOnce(&mut LineEdit) -> EditOutcome,
    ) -> EditOutcome {
        let target = target.into();
        let Some(field) = self.line_mut(target) else {
            return EditOutcome::Ignored;
        };
        let outcome = edit(field);
        if outcome.changed() {
            self.line_changed(target);
        }
        outcome
    }

    /// A key for the field `target`, with every chord that edits a line. (A window that keeps some
    /// of these for itself calls [`Self::edit_line`].)
    pub(in crate::app) fn type_in(
        &mut self,
        target: impl Into<LineTarget>,
        code: KeyCode,
        mods: KeyModifiers,
    ) -> EditOutcome {
        self.edit_line(target, |field| field.handle_key(code, mods, EditKeys::FULL))
    }

    /// The field `target`, while it takes text. `None` when its window or its page is not open,
    /// while that waits for an answer, and where the user has no right to change it. Which of
    /// a window's fields has the keys is not asked here: a click brings them to another one.
    ///
    /// Whoever changes the text calls [`Self::line_changed`] after it: [`Self::edit_line`] does
    /// both.
    pub(super) fn line_mut(&mut self, target: LineTarget) -> Option<&mut LineEdit> {
        let target = match target {
            LineTarget::RoomFilter => return Some(&mut self.sidebar.filter),
            LineTarget::Input(target) => target,
        };
        // In the browser no text names a file: there the two pictures' fields show the name of
        // the one that was picked.
        let browser = self.platform.is_browser();
        let modal = &mut self.modal;
        match target {
            InputTarget::Login(slot) => match modal {
                Some(Modal::Login(form)) if form.busy.is_none() => form.field_at_mut(slot),
                _ => None,
            },
            InputTarget::Recovery => match modal {
                Some(Modal::Recovery(form)) if !form.busy => Some(&mut form.key),
                _ => None,
            },
            // (Whichever setting is typed in: the folder was the first.)
            InputTarget::DownloadDir => match modal {
                Some(Modal::Settings(menu)) => menu.editing.as_mut(),
                _ => None,
            },
            InputTarget::EmojiQuery => match modal {
                Some(Modal::Emoji(picker)) => Some(&mut picker.query),
                _ => None,
            },
            InputTarget::PaletteQuery => match modal {
                Some(Modal::Palette(palette)) => Some(&mut palette.query),
                _ => None,
            },
            InputTarget::SearchQuery => match modal {
                Some(Modal::Search(bar)) => Some(&mut bar.query),
                _ => None,
            },
            InputTarget::GlobalSearchQuery => match modal {
                Some(Modal::GlobalSearch(search)) => Some(&mut search.query),
                _ => None,
            },
            // The first message is written while the chat is being made, so while the window
            // waits.
            InputTarget::NewField(slot) => match modal {
                Some(Modal::New(popup)) if popup.busy.is_none() || slot == NewPopup::MESSAGE => {
                    popup.field_at_mut(slot)
                }
                _ => None,
            },
            InputTarget::InfoEdit(row) => match modal {
                Some(Modal::RoomInfo(info)) => info
                    .on_top
                    .field_mut()
                    .and_then(|(typed_in, field)| (typed_in == row).then_some(field)),
                _ => None,
            },
            // The reason and the list of roles leave the members in sight, and close with a click
            // on the filter. (Also while the window waits: nothing that is asked for then hangs
            // on what is shown.)
            InputTarget::InfoFilter => match modal {
                Some(Modal::RoomInfo(info)) if info.on_top.leaves_the_rows() => {
                    Some(info.filter_mut())
                }
                _ => None,
            },
            InputTarget::BanReason => match modal {
                Some(Modal::RoomInfo(info)) => info.on_top.reason_mut().map(|p| &mut p.reason),
                Some(Modal::UserInfo(popup)) if popup.busy.is_none() => {
                    popup.on_top.reason_mut().map(|p| &mut p.reason)
                }
                _ => None,
            },
            InputTarget::VerifyPassword => match modal {
                Some(Modal::Verify(popup)) if popup.has_field(&self.verify) => {
                    popup.password.as_mut()
                }
                _ => None,
            },
            InputTarget::IgnoredFilter => match modal {
                Some(Modal::IgnoredUsers(popup)) => Some(&mut popup.filter),
                _ => None,
            },
            InputTarget::ReportReason => match modal {
                Some(Modal::Report(form)) => Some(&mut form.reason),
                _ => None,
            },
            InputTarget::ReasonConfirm => match modal {
                Some(Modal::ReasonConfirm(popup)) => Some(&mut popup.reason),
                _ => None,
            },
            InputTarget::Devices(slot) => match modal {
                Some(Modal::Login(form)) => form
                    .code
                    .as_mut()
                    .and_then(|code| code.digits_mut())
                    .map(|digits| &mut digits.field),
                Some(Modal::Sessions(popup)) => match &mut popup.stage {
                    SessionStage::Rename(rename) if rename.request.is_none() => {
                        Some(&mut rename.name)
                    }
                    SessionStage::SignOut(sign_out) if sign_out.typing() => {
                        sign_out.password.as_mut()
                    }
                    SessionStage::Grant(grant) => {
                        grant.digits_mut().map(|digits| &mut digits.field)
                    }
                    SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => None,
                },
                Some(Modal::Keys(popup)) => match &mut popup.stage {
                    // While the program looks at the file, neither its name nor what opens it
                    // changes: the answer would be about another one.
                    KeysStage::Export(form)
                        if form.request.is_none() && self.fs_queries.export_stat.is_none() =>
                    {
                        form.field_mut(slot)
                    }
                    KeysStage::Import(form)
                        if form.request.is_none() && self.fs_queries.import_stat.is_none() =>
                    {
                        form.field_mut(slot)
                    }
                    KeysStage::SetUp(form) => form.password_mut(),
                    KeysStage::Key(shown) => match &mut shown.save {
                        Some(save) if save.request.is_none() => Some(&mut save.path),
                        _ => None,
                    },
                    KeysStage::Catch(form) => form.field_mut(),
                    KeysStage::Status | KeysStage::Export(_) | KeysStage::Import(_) => None,
                },
                _ => None,
            },
            InputTarget::OwnProfileName => match modal {
                Some(Modal::OwnProfile(form)) if form.busy.is_none() => {
                    Some(&mut form.display_name)
                }
                _ => None,
            },
            InputTarget::OwnProfileAvatar => match modal {
                Some(Modal::OwnProfile(form)) if form.busy.is_none() && !browser => {
                    Some(&mut form.avatar_path)
                }
                _ => None,
            },
            InputTarget::RoomSettingEncrypt => match modal {
                Some(Modal::RoomInfo(info)) if info.busy.is_none() => {
                    match info.on_top.page_mut() {
                        Some(SettingSubview::EncryptConfirm { confirm, .. }) => Some(confirm),
                        _ => None,
                    }
                }
                _ => None,
            },
            InputTarget::RoomSettingAvatar => match modal {
                Some(Modal::RoomInfo(info)) if info.busy.is_none() && !browser => {
                    match info.on_top.page_mut() {
                        Some(SettingSubview::Picture { path, .. }) => Some(path),
                        _ => None,
                    }
                }
                _ => None,
            },
            InputTarget::RoomSettingAlias => match modal {
                Some(Modal::RoomInfo(info))
                    if info.busy.is_none() && info.setting_editable(RoomSetting::Addresses) =>
                {
                    match info.on_top.page_mut() {
                        Some(SettingSubview::Addresses { input, .. }) => Some(input),
                        _ => None,
                    }
                }
                _ => None,
            },
            InputTarget::PollQuestion => match modal {
                Some(Modal::PollForm(form)) => Some(&mut form.question),
                _ => None,
            },
            InputTarget::PollAnswer(i) => match modal {
                Some(Modal::PollForm(form)) => form.answers.get_mut(i),
                _ => None,
            },
            InputTarget::StickerFilter => match modal {
                Some(Modal::Stickers(picker)) => Some(&mut picker.filter),
                _ => None,
            },
            InputTarget::ThreadsFilter => match modal {
                Some(Modal::Threads(popup)) => Some(&mut popup.filter),
                _ => None,
            },
            InputTarget::Keyword => match modal {
                Some(Modal::Keywords(popup)) => Some(&mut popup.input),
                _ => None,
            },
            InputTarget::Reminder => match modal {
                Some(Modal::Saved(popup)) => match &mut popup.stage {
                    SavedStage::Remind(form) => Some(&mut form.input),
                    SavedStage::List => None,
                },
                _ => None,
            },
        }
    }

    /// The text of the field `target` is another one now: what was said of the last try goes, a
    /// list is filtered again, a search starts. The one place for it, whoever changed the text.
    pub(super) fn line_changed(&mut self, target: LineTarget) {
        let target = match target {
            LineTarget::RoomFilter => {
                self.sidebar.filter_active = true;
                self.sidebar.filter_opened = false;
                self.sidebar.cursor = 0;
                self.sidebar.reveal_cursor = true;
                return;
            }
            LineTarget::Input(target) => target,
        };
        let modal = &mut self.modal;
        match target {
            InputTarget::Login(_) => {
                if let Some(Modal::Login(form)) = modal {
                    form.clear_attempt_error();
                }
            }
            InputTarget::EmojiQuery => {
                if let Some(Modal::Emoji(picker)) = modal {
                    picker.refilter();
                }
            }
            InputTarget::PaletteQuery => {
                if let Some(Modal::Palette(palette)) = modal {
                    palette.on_query_changed();
                }
            }
            InputTarget::SearchQuery => self.search_restart(),
            InputTarget::GlobalSearchQuery => self.on_global_search_query_changed(),
            // Nothing is said of a message, and nothing is looked for with it.
            InputTarget::NewField(NewPopup::MESSAGE) => {}
            InputTarget::NewField(_) => {
                let Some(Modal::New(popup)) = modal else {
                    return;
                };
                popup.error = None;
                match popup.stage {
                    NewStage::Direct | NewStage::Invite => self.on_user_search_input_changed(),
                    NewStage::Browse => self.on_dir_search_input_changed(),
                    NewStage::Choose
                    | NewStage::Create
                    | NewStage::CreateSpace
                    | NewStage::Preview => {}
                }
            }
            InputTarget::InfoFilter => {
                if let Some(Modal::RoomInfo(info)) = modal {
                    info.filter_changed();
                }
            }
            InputTarget::IgnoredFilter => {
                if let Some(Modal::IgnoredUsers(popup)) = modal {
                    popup.refilter();
                    popup.place.scroll = 0;
                }
            }
            InputTarget::ReportReason => {
                if let Some(Modal::Report(form)) = modal {
                    form.error = None;
                }
            }
            InputTarget::ReasonConfirm => {
                if let Some(Modal::ReasonConfirm(popup)) = modal {
                    popup.error = None;
                }
            }
            InputTarget::Devices(_) => match modal {
                Some(Modal::Login(form)) => {
                    if let Some(digits) = form.code.as_mut().and_then(|code| code.digits_mut()) {
                        digits.changed();
                    }
                }
                Some(Modal::Sessions(popup)) => match &mut popup.stage {
                    SessionStage::Rename(rename) => rename.error = None,
                    SessionStage::SignOut(sign_out) => sign_out.error = None,
                    SessionStage::Grant(grant) => {
                        if let Some(digits) = grant.digits_mut() {
                            digits.changed();
                        }
                    }
                    SessionStage::List => {}
                },
                Some(Modal::Keys(popup)) => match &mut popup.stage {
                    KeysStage::Export(form) => form.error = None,
                    KeysStage::Import(form) => form.error = None,
                    KeysStage::SetUp(form) => {
                        if let SetUpStep::Password { rejected, .. } = &mut form.step {
                            *rejected = false;
                        }
                    }
                    KeysStage::Key(shown) => {
                        if let Some(save) = &mut shown.save {
                            save.error = None;
                        }
                    }
                    KeysStage::Catch(form) => form.typed(),
                    KeysStage::Status => {}
                },
                _ => {}
            },
            InputTarget::OwnProfileName => {
                if let Some(Modal::OwnProfile(form)) = modal {
                    form.dirty_name = true;
                    form.error = None;
                    form.notice = None;
                }
            }
            InputTarget::OwnProfileAvatar => {
                if let Some(Modal::OwnProfile(form)) = modal {
                    form.error = None;
                    form.notice = None;
                }
            }
            InputTarget::RoomSettingEncrypt
            | InputTarget::RoomSettingAvatar
            | InputTarget::RoomSettingAlias => {
                if let Some(Modal::RoomInfo(info)) = modal {
                    match info.on_top.page_mut() {
                        Some(SettingSubview::EncryptConfirm { error, .. }) => *error = None,
                        Some(
                            SettingSubview::Picture { error, notice, .. }
                            | SettingSubview::Addresses { error, notice, .. },
                        ) => {
                            *error = None;
                            *notice = None;
                        }
                        _ => {}
                    }
                }
            }
            InputTarget::PollQuestion | InputTarget::PollAnswer(_) => {
                if let Some(Modal::PollForm(form)) = modal {
                    form.error = None;
                }
            }
            InputTarget::StickerFilter => {
                if let Some(Modal::Stickers(picker)) = modal {
                    picker.refilter();
                }
            }
            InputTarget::ThreadsFilter => {
                if let Some(Modal::Threads(popup)) = modal {
                    thread_list::refilter(popup);
                }
            }
            InputTarget::Keyword => {
                if let Some(Modal::Keywords(popup)) = modal {
                    popup.error = None;
                }
            }
            InputTarget::Reminder => {
                if let Some(Modal::Saved(popup)) = modal
                    && let SavedStage::Remind(form) = &mut popup.stage
                {
                    form.error = None;
                }
            }
            // These say what came of the last try somewhere else, or nowhere.
            InputTarget::Recovery
            | InputTarget::DownloadDir
            | InputTarget::InfoEdit(_)
            | InputTarget::BanReason
            | InputTarget::VerifyPassword => {}
        }
    }

    /// A click on the field `target`: on its value (`col` is the column in it, where the caret
    /// goes) or on its label (`None`: the caret stays). Either brings the keys there.
    pub(in crate::app) fn click_line(&mut self, target: InputTarget, col: Option<usize>) {
        if self.line_mut(target.into()).is_none() {
            return;
        }
        self.focus_line(target);
        let dots = self.shows_dots();
        if let Some(col) = col
            && let Some(field) = self.line_mut(target.into())
        {
            field.place(col, dots);
        }
    }

    /// The keys go to the field `target` from now on: after a click on it, and when a text went
    /// into it from somewhere else in its window.
    pub(in crate::app) fn focus_line(&mut self, target: InputTarget) {
        let modal = &mut self.modal;
        match target {
            InputTarget::Login(slot) => self.move_login_focus(|form| form.focus_slot(slot)),
            // Up and Down begin a new column in the grid below.
            InputTarget::EmojiQuery => {
                if let Some(Modal::Emoji(picker)) = modal {
                    picker.goal = None;
                }
            }
            InputTarget::NewField(slot) => {
                if let Some(Modal::New(popup)) = modal
                    && slot < popup.slots()
                {
                    popup.focus = slot;
                }
            }
            InputTarget::InfoFilter => {
                if let Some(Modal::RoomInfo(info)) = modal {
                    info.clear_subprompts();
                    self.asking.withdraw();
                    // Keep the Members filter header in view if the viewport shrinks
                    // (e.g. a phone soft keyboard opening after tapping the filter).
                    if !matches!(info.current(), Some(InfoRow::Member(_)))
                        && let Some(first) = info
                            .rows()
                            .into_iter()
                            .find(|r| matches!(r, InfoRow::Member(_)))
                    {
                        info.select(first);
                    }
                }
            }
            InputTarget::VerifyPassword => {
                if let Some(Modal::Verify(popup)) = modal {
                    popup.field_focused = true;
                    popup.focus = None;
                }
            }
            InputTarget::ReportReason => {
                if let Some(Modal::Report(form)) = modal {
                    form.focus = ReportForm::REASON;
                }
            }
            InputTarget::ReasonConfirm => {
                if let Some(Modal::ReasonConfirm(popup)) = modal {
                    popup.focus_reason();
                }
            }
            InputTarget::Devices(slot) => {
                if let Some(Modal::Keys(popup)) = modal {
                    match &mut popup.stage {
                        KeysStage::Export(form) => form.focus = slot,
                        KeysStage::Import(form) => form.focus = slot,
                        KeysStage::Key(shown) => {
                            if let Some(save) = &mut shown.save {
                                save.focus = 0;
                            }
                        }
                        KeysStage::Status | KeysStage::SetUp(_) | KeysStage::Catch(_) => {}
                    }
                }
            }
            InputTarget::OwnProfileName => {
                if let Some(Modal::OwnProfile(form)) = modal {
                    form.set_focus(OwnProfilePopup::NAME_INPUT);
                }
            }
            InputTarget::OwnProfileAvatar => {
                if let Some(Modal::OwnProfile(form)) = modal {
                    form.set_focus(OwnProfilePopup::AVATAR_PATH);
                }
            }
            InputTarget::RoomSettingEncrypt
            | InputTarget::RoomSettingAvatar
            | InputTarget::RoomSettingAlias => {
                if let Some(Modal::RoomInfo(info)) = modal
                    && let Some(
                        SettingSubview::EncryptConfirm { focus, .. }
                        | SettingSubview::Picture { focus, .. }
                        | SettingSubview::Addresses { focus, .. },
                    ) = info.on_top.page_mut()
                {
                    *focus = 0;
                }
            }
            InputTarget::PollQuestion => {
                if let Some(Modal::PollForm(form)) = modal {
                    form.focus = 0;
                }
            }
            InputTarget::PollAnswer(i) => {
                if let Some(Modal::PollForm(form)) = modal {
                    form.focus = 1 + i;
                }
            }
            InputTarget::Reminder => {
                if let Some(Modal::Saved(popup)) = modal
                    && let SavedStage::Remind(form) = &mut popup.stage
                {
                    form.select(RemindForm::TYPED);
                }
            }
            // While these are there, they have the keys.
            InputTarget::Recovery
            | InputTarget::DownloadDir
            | InputTarget::PaletteQuery
            | InputTarget::SearchQuery
            | InputTarget::GlobalSearchQuery
            | InputTarget::InfoEdit(_)
            | InputTarget::BanReason
            | InputTarget::IgnoredFilter
            | InputTarget::StickerFilter
            | InputTarget::ThreadsFilter
            | InputTarget::Keyword => {}
        }
    }

    /// The field that has the keys by [`Self::focused_text`], where [`Self::line_mut`] does not
    /// give the very same one, or gives it as another kind of field. There is none: the first
    /// tells what a user sees of a field, the second changes it, and both know every field.
    #[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
    pub(in crate::app) fn lost_line(&mut self) -> Option<LineTarget> {
        let Focused::Line {
            target,
            field,
            kind,
            ..
        } = self.focused_text()?
        else {
            return None;
        };
        let told: *const LineEdit = field;
        let secret = matches!(kind, TextKind::Secret { .. });
        let message = kind == TextKind::Composer;
        let found = self.line_mut(target).is_some_and(|field| {
            std::ptr::eq(field, told)
                && field.is_secret() == secret
                && field.is_message() == message
        });
        (!found).then_some(target)
    }
}

#[cfg(test)]
mod tests;
