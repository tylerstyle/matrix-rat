//! Which text field has the keys: the one function that looks through every window for it
//! (`App::focused_text`), and what a field is called everywhere else (`LineTarget`, `Target`).

use super::kinds::{EnterHint, LineKind, TextKind};
use crate::action::Pane;
use crate::app::App;
use crate::devices::{KeysStage, SessionStage};
use crate::lineedit::LineEdit;
use crate::manage::{NewPopup, RoomSetting, SettingSubview, Stage as NewStage};
use crate::modal::{Modal, PollFormSlot, ReasonConfirmKind, ReportForm};
use crate::palette::Pick;
use crate::people::OwnProfilePopup;
use crate::saved::Stage as SavedStage;
use crate::ui::hit::{HitId, InputTarget};

/// A one-line text target: the room filter, or a popup's field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum LineTarget {
    RoomFilter,
    Input(InputTarget),
}

/// Which text target is in focus, without what it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum Target {
    /// The composer; `focused` as [`TextFocus::focused`].
    Composer {
        focused: bool,
    },
    Line(LineTarget),
}

/// The text target in focus, as [`App::focused_text`] finds it.
pub(super) enum Focused<'a> {
    Composer {
        focused: bool,
        submit_enabled: bool,
    },
    Line {
        target: LineTarget,
        field: &'a LineEdit,
        kind: TextKind,
        label: &'static str,
        submit: &'static str,
        submit_enabled: bool,
        enter: EnterHint,
    },
}

fn line<'a>(
    target: InputTarget,
    kind: impl Into<TextKind>,
    field: &'a LineEdit,
    label: &'static str,
    submit: &'static str,
    enter: EnterHint,
) -> Option<Focused<'a>> {
    line_when(target, kind, field, label, submit, true, enter)
}

fn line_when<'a>(
    target: InputTarget,
    kind: impl Into<TextKind>,
    field: &'a LineEdit,
    label: &'static str,
    submit: &'static str,
    submit_enabled: bool,
    enter: EnterHint,
) -> Option<Focused<'a>> {
    Some(Focused::Line {
        target: LineTarget::Input(target),
        field,
        kind: kind.into(),
        label,
        submit,
        submit_enabled,
        enter,
    })
}

impl App {
    /// Where a typed key would go, with what the shell shows for it. A popup's field
    /// counts where its keys type (a paste into some popups moves the focus to their
    /// field first, which typing does not).
    pub(super) fn focused_text(&self) -> Option<Focused<'_>> {
        use EnterHint::{Done, Go, Next, Search, Send};
        use InputTarget as T;
        use LineKind as K;
        let Some(modal) = &self.modal else {
            // The help, picture viewer, and video overlay cover the composer: nothing is
            // typed where it cannot be seen (as with a paste).
            if self.help_open || self.images.viewer_open() || self.video_open() {
                return None;
            }
            return Some(match self.focus {
                Pane::Sidebar => Focused::Line {
                    target: LineTarget::RoomFilter,
                    field: &self.sidebar.filter,
                    kind: K::Search.into(),
                    label: "Filter rooms",
                    submit: "Open",
                    submit_enabled: self.cursor_room().is_some(),
                    enter: Go,
                },
                Pane::Composer | Pane::Timeline => Focused::Composer {
                    focused: self.focus == Pane::Composer,
                    submit_enabled: self.composer_submit_enabled(),
                },
            });
        };
        match modal {
            Modal::Login(form) => {
                if let Some(digits) = form.code.as_ref().and_then(|code| code.digits()) {
                    return line(
                        T::Devices(0),
                        K::Identifier,
                        &digits.field,
                        "Digits",
                        "Send",
                        Go,
                    );
                }
                if form.busy.is_some() {
                    return None;
                }
                let slot = form.focus;
                let field = form.field_at(slot)?;
                match slot {
                    0 => line(T::Login(slot), K::Url, field, "Homeserver", "Next", Next),
                    1 => line(T::Login(slot), K::Username, field, "Username", "Next", Next),
                    _ => line(
                        T::Login(slot),
                        TextKind::ACCOUNT_PASSWORD,
                        field,
                        "Password",
                        "Log in",
                        Go,
                    ),
                }
            }
            Modal::Recovery(form) => {
                if form.busy {
                    return None;
                }
                line(
                    T::Recovery,
                    TextKind::RECOVERY_KEY,
                    &form.key,
                    "Recovery key",
                    "Unlock",
                    Go,
                )
            }
            Modal::Settings(menu) => {
                let field = menu.editing.as_ref()?;
                line(
                    T::DownloadDir,
                    K::Identifier,
                    field,
                    menu.current().label(),
                    "Save",
                    Done,
                )
            }
            Modal::Emoji(picker) => {
                if self.platform.is_browser() {
                    return None;
                }
                line_when(
                    T::EmojiQuery,
                    K::Search,
                    &picker.query,
                    "Find emoji",
                    "Pick",
                    picker.selected().is_some(),
                    Done,
                )
            }
            Modal::Palette(palette) => {
                let query = &palette.query;
                let enabled = !palette.filtered.is_empty();
                // As a room or space picker, it is called what its title says and its
                // button does what its footer's Enter does.
                let Some(pick) = &palette.pick else {
                    return line_when(
                        T::PaletteQuery,
                        K::Search,
                        query,
                        "Find a command",
                        "Run",
                        enabled,
                        Go,
                    );
                };
                let (title, ..) = pick.texts();
                match pick {
                    Pick::Forward(_) => line_when(
                        T::PaletteQuery,
                        K::Search,
                        query,
                        title,
                        "Forward",
                        enabled,
                        Send,
                    ),
                    Pick::IntoSpace { .. } | Pick::ToSpace { .. } => line_when(
                        T::PaletteQuery,
                        K::Search,
                        query,
                        title,
                        "Add",
                        enabled,
                        Done,
                    ),
                }
            }
            Modal::Search(bar) => line_when(
                T::SearchQuery,
                K::Search,
                &bar.query,
                "Find in room",
                "Find",
                !bar.query.trim().is_empty(),
                Search,
            ),
            Modal::GlobalSearch(search) => {
                let label = "Search messages";
                if search.hits.is_empty() {
                    line_when(
                        T::GlobalSearchQuery,
                        K::Search,
                        &search.query,
                        label,
                        "Search",
                        search.pending_at.is_some(),
                        Search,
                    )
                } else {
                    line_when(
                        T::GlobalSearchQuery,
                        K::Search,
                        &search.query,
                        label,
                        "Open",
                        true,
                        Go,
                    )
                }
            }
            Modal::Verify(popup) => {
                if !(popup.field_focused && popup.has_field(&self.verify)) {
                    return None;
                }
                let field = popup.password.as_ref()?;
                line(
                    T::VerifyPassword,
                    TextKind::ACCOUNT_PASSWORD,
                    field,
                    "Password",
                    "Set up",
                    Go,
                )
            }
            Modal::New(popup) => {
                // It is called as the message box is, where what is typed goes on once the
                // chat is open. Nothing is sent from here.
                if popup.takes_message() {
                    return line_when(
                        T::NewField(NewPopup::MESSAGE),
                        TextKind::Composer,
                        &popup.message,
                        "Message",
                        "Send",
                        false,
                        Send,
                    );
                }
                if popup.busy.is_some() {
                    return None;
                }
                let slot = popup.focus;
                let field = popup.field_at(slot)?;
                let target = T::NewField(slot);
                match popup.stage {
                    // Enter on a person picked from the search: their profile (a chat
                    // starts from there), or their ID into the field.
                    NewStage::Direct
                        if popup.user_selected.is_some() && !popup.message_written() =>
                    {
                        line(target, K::Identifier, field, "User ID", "Open profile", Go)
                    }
                    NewStage::Direct | NewStage::Invite if popup.user_selected.is_some() => {
                        line(target, K::Identifier, field, "User ID", "Pick", Done)
                    }
                    NewStage::Direct => {
                        line(target, K::Identifier, field, "User ID", "Start chat", Go)
                    }
                    NewStage::Invite => line(target, K::Identifier, field, "User ID", "Invite", Go),
                    NewStage::Browse => {
                        let (line_kind, label) = if slot == NewPopup::DIR_SERVER {
                            (K::Url, "Server")
                        } else {
                            (K::Search, "Search")
                        };
                        // An address: Enter shows what it names. Otherwise Enter searches
                        // until there is something to preview (and does nothing while a
                        // search is already in flight with no results).
                        if let Some(address) = popup.dir_address() {
                            let submit = match address {
                                crate::manage::BrowseTarget::Room { .. } => "Preview",
                                crate::manage::BrowseTarget::Person(_) => "Open profile",
                            };
                            line(target, line_kind, field, label, submit, Go)
                        } else if self.dir_search_debounce.is_some() || popup.dir_results.is_empty()
                        {
                            let enabled =
                                self.dir_search_debounce.is_some() || !popup.dir_searching;
                            line_when(target, line_kind, field, label, "Search", enabled, Search)
                        } else {
                            line_when(target, line_kind, field, label, "Preview", true, Go)
                        }
                    }
                    // Enter in these fields steps to the next slot (the knock's
                    // reason: to the first button); only a button submits.
                    NewStage::Preview => line(target, K::Prose, field, "Reason", "Next", Next),
                    NewStage::Create | NewStage::CreateSpace => {
                        let (line_kind, label) = match slot {
                            NewPopup::NAME => (K::Name, "Name"),
                            NewPopup::TOPIC => (K::Prose, "Topic"),
                            _ => (K::Identifier, "Address"),
                        };
                        line(target, line_kind, field, label, "Next", Next)
                    }
                    NewStage::Choose => None,
                }
            }
            Modal::RoomInfo(info) => {
                if let Some(view) = info.on_top.page() {
                    if info.busy.is_some() {
                        return None;
                    }
                    return match view {
                        SettingSubview::EncryptConfirm {
                            confirm, focus: 0, ..
                        } => line(
                            T::RoomSettingEncrypt,
                            K::Identifier,
                            confirm,
                            "Type ENCRYPT",
                            "Turn on",
                            Go,
                        ),
                        // In the browser the field is the file picker's: nothing to type.
                        SettingSubview::Picture { path, focus: 0, .. }
                            if !self.platform.is_browser() =>
                        {
                            line(
                                T::RoomSettingAvatar,
                                K::Identifier,
                                path,
                                "Image path",
                                "Set picture",
                                Done,
                            )
                        }
                        SettingSubview::Addresses {
                            input, focus: 0, ..
                        } if info.setting_editable(RoomSetting::Addresses) => line(
                            T::RoomSettingAlias,
                            K::Identifier,
                            input,
                            "Address",
                            "Create local",
                            Done,
                        ),
                        SettingSubview::EncryptConfirm { .. }
                        | SettingSubview::Picture { .. }
                        | SettingSubview::Addresses { .. }
                        | SettingSubview::JoinRule { .. }
                        | SettingSubview::JoinSpaces { .. }
                        | SettingSubview::GuestAccess { .. }
                        | SettingSubview::ListConfirm { .. }
                        | SettingSubview::History { .. }
                        | SettingSubview::Permissions { .. }
                        | SettingSubview::UpgradeConfirm { .. } => None,
                    };
                }
                if let Some(prompt) = info.on_top.reason() {
                    return line(T::BanReason, K::Prose, &prompt.reason, "Reason", "Ban", Go);
                }
                // The role chooser takes its keys; none of them type.
                if info.on_top.roles().is_some() {
                    return None;
                }
                if let Some((row, field)) = info.on_top.field() {
                    let is_text = row == crate::manage::InfoRow::Topic;
                    let kind = if is_text { K::Prose } else { K::Name };
                    return line(
                        T::InfoEdit(row),
                        kind,
                        field,
                        row.edit_label(),
                        "Save",
                        Done,
                    );
                }
                let has_members = info
                    .details
                    .as_ref()
                    .is_some_and(|d| !d.members.is_empty() || d.members_loading);
                let filter_shown = self.hits.rect_of(HitId::Overlay).is_none()
                    || self.hits.rect_of(HitId::Input(T::InfoFilter)).is_some();
                if info.busy.is_some() || !has_members || !filter_shown {
                    return None;
                }
                line_when(
                    T::InfoFilter,
                    K::Search,
                    &info.filter,
                    "Filter",
                    "Select",
                    !info.typing_blind() && info.current().is_some(),
                    Go,
                )
            }
            Modal::UserInfo(popup) => {
                if popup.busy.is_some() {
                    return None;
                }
                let prompt = popup.on_top.reason()?;
                line(T::BanReason, K::Prose, &prompt.reason, "Reason", "Ban", Go)
            }
            Modal::OwnProfile(form) => {
                if form.busy.is_some() {
                    return None;
                }
                match form.focus {
                    OwnProfilePopup::NAME_INPUT => line(
                        T::OwnProfileName,
                        K::Name,
                        &form.display_name,
                        "Display name",
                        "Save name",
                        Done,
                    ),
                    // In the browser the field is the file picker's: nothing to type.
                    OwnProfilePopup::AVATAR_PATH if !self.platform.is_browser() => line(
                        T::OwnProfileAvatar,
                        K::Identifier,
                        &form.avatar_path,
                        "Avatar file",
                        "Set avatar",
                        Done,
                    ),
                    _ => None,
                }
            }
            Modal::IgnoredUsers(popup) => line_when(
                T::IgnoredFilter,
                K::Search,
                &popup.filter,
                "Filter",
                "Unignore",
                popup.selected_user().is_some(),
                Go,
            ),
            // Its keys type only into the reason (a paste moves the focus there).
            Modal::Report(form) => {
                if form.focus != ReportForm::REASON {
                    return None;
                }
                line(
                    T::ReportReason,
                    K::Prose,
                    &form.reason,
                    "Reason",
                    "Report",
                    Send,
                )
            }
            // Likewise.
            Modal::ReasonConfirm(popup) => {
                if !popup.on_reason() {
                    return None;
                }
                let submit = match popup.kind {
                    ReasonConfirmKind::Redact { .. } => "Delete",
                    ReasonConfirmKind::Ban { .. } => "Ban",
                    ReasonConfirmKind::Kick { .. } => "Remove",
                    ReasonConfirmKind::Unban { .. } => "Unban",
                };
                line(
                    T::ReasonConfirm,
                    K::Prose,
                    &popup.reason,
                    "Reason",
                    submit,
                    Go,
                )
            }
            Modal::PollForm(form) => match form.current_slot() {
                PollFormSlot::Question => line(
                    T::PollQuestion,
                    K::Prose,
                    &form.question,
                    "Question",
                    "Next",
                    Next,
                ),
                PollFormSlot::Answer(i) => {
                    let field = form.answers.get(i)?;
                    if i + 1 < form.answers.len() {
                        line(T::PollAnswer(i), K::Prose, field, "Answer", "Next", Next)
                    } else if form.editing.is_some() {
                        line(T::PollAnswer(i), K::Prose, field, "Answer", "Save poll", Go)
                    } else {
                        line(
                            T::PollAnswer(i),
                            K::Prose,
                            field,
                            "Answer",
                            "Create poll",
                            Go,
                        )
                    }
                }
                PollFormSlot::AddAnswer
                | PollFormSlot::Kind
                | PollFormSlot::MaxSelections
                | PollFormSlot::Submit
                | PollFormSlot::Cancel => None,
            },
            Modal::Stickers(picker) => line_when(
                T::StickerFilter,
                K::Search,
                &picker.filter,
                "Filter",
                "Send",
                !picker.filtered.is_empty(),
                Send,
            ),
            Modal::Threads(popup) => line_when(
                T::ThreadsFilter,
                K::Search,
                &popup.filter,
                "Filter",
                "Open",
                popup.thread_at(popup.place.selected).is_some()
                    || (popup.place.selected == popup.shown.len()
                        && popup.load == crate::modal::ThreadsLoad::More
                        && popup.next.is_some()),
                Go,
            ),
            Modal::Keywords(popup) => line(
                T::Keyword,
                K::Identifier,
                &popup.input,
                "Keyword",
                "Add",
                Done,
            ),
            // Typing anywhere in the reminder form types a time.
            Modal::Saved(popup) => match &popup.stage {
                SavedStage::Remind(form) => line(
                    T::Reminder,
                    K::Identifier,
                    &form.input,
                    "Remind at",
                    "Set",
                    Done,
                ),
                SavedStage::List => None,
            },
            Modal::Sessions(popup) => match &popup.stage {
                SessionStage::Rename(rename) if rename.request.is_none() => {
                    line(T::Devices(0), K::Name, &rename.name, "Name", "Rename", Done)
                }
                SessionStage::SignOut(sign_out) if sign_out.typing() => {
                    let field = sign_out.password.as_ref()?;
                    line(
                        T::Devices(0),
                        TextKind::ACCOUNT_PASSWORD,
                        field,
                        "Password",
                        "Sign out",
                        Go,
                    )
                }
                SessionStage::Grant(grant) => {
                    let digits = grant.digits()?;
                    line(
                        T::Devices(0),
                        K::Identifier,
                        &digits.field,
                        "Digits",
                        "Send",
                        Go,
                    )
                }
                SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => None,
            },
            Modal::Keys(popup) => match &popup.stage {
                KeysStage::Export(form)
                    if form.request.is_none() && self.fs_queries.export_stat.is_none() =>
                {
                    let slot = form.focus;
                    let field = form.field(slot)?;
                    match slot {
                        0 => line(T::Devices(slot), K::Identifier, field, "File", "Next", Next),
                        1 => line(
                            T::Devices(slot),
                            TextKind::PASSPHRASE,
                            field,
                            "Passphrase",
                            "Next",
                            Next,
                        ),
                        _ => line(
                            T::Devices(slot),
                            TextKind::PASSPHRASE,
                            field,
                            "Once more",
                            "Export",
                            Go,
                        ),
                    }
                }
                KeysStage::Import(form)
                    if form.request.is_none() && self.fs_queries.import_stat.is_none() =>
                {
                    let slot = form.focus;
                    let field = form.field(slot)?;
                    match slot {
                        0 => line(T::Devices(slot), K::Identifier, field, "File", "Next", Next),
                        _ => line(
                            T::Devices(slot),
                            TextKind::PASSPHRASE,
                            field,
                            "Passphrase",
                            "Import",
                            Go,
                        ),
                    }
                }
                KeysStage::SetUp(form) => line(
                    T::Devices(0),
                    TextKind::ACCOUNT_PASSWORD,
                    form.password()?,
                    "Password",
                    "Continue",
                    Go,
                ),
                KeysStage::Key(shown) => match &shown.save {
                    Some(save) if save.request.is_none() && save.focus == 0 => {
                        line(T::Devices(0), K::Identifier, &save.path, "File", "Save", Go)
                    }
                    _ => None,
                },
                KeysStage::Catch(form) => line(
                    T::Devices(0),
                    TextKind::RECOVERY_KEY,
                    form.field()?,
                    "Recovery key",
                    "Continue",
                    Go,
                ),
                KeysStage::Status | KeysStage::Export(_) | KeysStage::Import(_) => None,
            },
            // No text field: a paste into them is ignored too.
            Modal::Menu(_)
            | Modal::QuickReact(_)
            | Modal::Keybinds(_)
            | Modal::PollVote(_)
            | Modal::Pinned(_)
            | Modal::Identities(_)
            | Modal::Details(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_)
            | Modal::Collect(_)
            | Modal::Gallery(_)
            | Modal::Toast(_) => None,
        }
    }

    /// Whether the field with the keys shows dots, one for each character: a password does, the
    /// recovery key does not.
    pub(super) fn shows_dots(&self) -> bool {
        matches!(
            self.focused_text(),
            Some(Focused::Line {
                kind: TextKind::Secret { masked: true, .. },
                ..
            })
        )
    }

    /// Whether the field with the keys asks for a recovery key.
    pub(super) fn asks_for_recovery_key(&self) -> bool {
        matches!(
            self.focused_text(),
            Some(Focused::Line {
                kind: TextKind::RECOVERY_KEY,
                ..
            })
        )
    }

    pub(super) fn text_target(&self) -> Option<Target> {
        Some(match self.focused_text()? {
            Focused::Composer { focused, .. } => Target::Composer { focused },
            Focused::Line { target, .. } => Target::Line(target),
        })
    }

    /// The text target in focus, and what it holds.
    pub(in crate::app) fn target_text(&self) -> Option<(Target, &str)> {
        Some(match self.focused_text()? {
            Focused::Composer { focused, .. } => {
                (Target::Composer { focused }, self.composer.text())
            }
            Focused::Line { target, field, .. } => (Target::Line(target), field.as_str()),
        })
    }
}

#[cfg(test)]
mod tests;
