//! What went wrong, as the open window has it, and whether it can be seen there: for the rule
//! that whoever is told no sees why, on the lowest screen too. Where nothing is seen, Enter
//! seems to do nothing.

use crate::app::App;
use crate::app::collect::{ArchiveStage, CatchUpStage, Popup as Collect};
use crate::catching::CatchStep;
use crate::devices::{KeysStage, SessionStage};
use crate::grant::Step as GrantStep;
use crate::manage::{NewPopup, SettingSubview, Stage};
use crate::modal::Modal;
use crate::recovery::SetUpStep;
use crate::text::sanitize_line;

/// So much of an error is its beginning, blanks not counted.
const BEGINNING: usize = 12;

/// The error that the open window has to show. None while something is being done or asked: that
/// stands in its place.
///
/// Not among them is what a window says in words of its own (a list of threads that could not be
/// loaded), and what is missing of something it shows all the same.
pub(super) fn of(app: &App) -> Option<String> {
    if app.question().is_some() {
        return None;
    }
    let error: &str = match app.modal.as_ref()? {
        Modal::Login(form) => {
            let waits = form.busy.is_some() || form.browser_url.is_some() || form.code.is_some();
            form.error.as_deref().filter(|_| !waits)
        }
        Modal::Recovery(form) => form.error.as_deref().filter(|_| !form.busy),
        Modal::Verify(popup) => popup
            .password_error
            .filter(|_| popup.has_field(&app.verify)),
        Modal::New(form) => of_new(form),
        Modal::RoomInfo(info) => {
            let page = info.on_top.page().and_then(of_page);
            let error = page.or(info.error.as_deref());
            error.filter(|_| info.busy.is_none())
        }
        Modal::UserInfo(info) => info.error.as_deref().filter(|_| info.busy.is_none()),
        Modal::OwnProfile(form) => form.error.as_deref().filter(|_| form.busy.is_none()),
        Modal::Report(form) => form.error.as_deref(),
        Modal::ReasonConfirm(form) => form.error.as_deref(),
        Modal::Pinned(popup) => popup.error.as_deref().filter(|_| !popup.loading),
        Modal::Sessions(popup) => match &popup.stage {
            SessionStage::List => {
                let list = app.devices.list.as_ref()?;
                list.as_ref().err().map(String::as_str)
            }
            SessionStage::Rename(form) => form.error.as_deref().filter(|_| form.request.is_none()),
            SessionStage::SignOut(form) => form.error.as_deref().filter(|_| form.request.is_none()),
            SessionStage::Grant(grant) => match &grant.step {
                GrantStep::Digits(digits) => digits.error,
                _ => None,
            },
        },
        Modal::Keys(popup) => match &popup.stage {
            KeysStage::Export(form) => {
                let waits = form.request.is_some() || app.keys_fs_checking_export();
                form.error.as_deref().filter(|_| !waits)
            }
            KeysStage::Import(form) => {
                let waits = form.request.is_some()
                    || app.keys_fs_checking_import()
                    || app.keys_fs_checking_import_drop();
                form.error.as_deref().filter(|_| !waits)
            }
            KeysStage::SetUp(form) => match &form.step {
                SetUpStep::Failed(error) if form.request.is_none() => Some(error.as_str()),
                _ => None,
            },
            KeysStage::Key(shown) => {
                let save = shown.save.as_ref()?;
                save.error.as_deref().filter(|_| save.request.is_none())
            }
            KeysStage::Catch(form) => match &form.step {
                CatchStep::Failed(error) if form.request.is_none() => Some(error.as_str()),
                _ => None,
            },
            KeysStage::Status => None,
        },
        Modal::PollForm(form) => form.error.as_deref(),
        Modal::PollVote(vote) => vote.error.as_deref(),
        Modal::Keywords(popup) => popup.error.as_deref().filter(|_| popup.pending.is_none()),
        Modal::Saved(popup) => match &popup.stage {
            crate::saved::Stage::Remind(form) => form.error.as_deref(),
            crate::saved::Stage::List => None,
        },
        Modal::Collect(Collect::Archive(popup)) => match &popup.stage {
            ArchiveStage::Failed(error) => Some(error.as_str()),
            _ => None,
        },
        Modal::Collect(Collect::CatchUp(popup)) => match &popup.stage {
            CatchUpStage::Failed(error) => Some(error.as_str()),
            _ => None,
        },
        Modal::Emoji(_)
        | Modal::QuickReact(_)
        | Modal::Settings(_)
        | Modal::Palette(_)
        | Modal::Search(_)
        | Modal::GlobalSearch(_)
        | Modal::Menu(_)
        | Modal::Keybinds(_)
        | Modal::IgnoredUsers(_)
        | Modal::Stickers(_)
        | Modal::Details(_)
        | Modal::Threads(_)
        | Modal::Identities(_)
        | Modal::Doctor(_)
        | Modal::CrashNote(_)
        | Modal::Gallery(_)
        | Modal::Toast(_) => None,
    }?;
    Some(sanitize_line(error))
}

fn of_new(form: &NewPopup) -> Option<&str> {
    match form.stage {
        Stage::Choose => None,
        Stage::Browse => {
            let waits = form.dir_searching && form.dir_address().is_none();
            form.dir_error.as_deref().filter(|_| !waits)
        }
        Stage::Create | Stage::CreateSpace | Stage::Direct | Stage::Invite | Stage::Preview => {
            form.error.as_deref().filter(|_| form.busy.is_none())
        }
    }
}

fn of_page(page: &SettingSubview) -> Option<&str> {
    match page {
        SettingSubview::JoinSpaces { error, .. }
        | SettingSubview::EncryptConfirm { error, .. }
        | SettingSubview::Picture { error, .. }
        | SettingSubview::Addresses { error, .. }
        | SettingSubview::Permissions { error, .. }
        | SettingSubview::UpgradeConfirm { error, .. } => error.as_deref(),
        SettingSubview::JoinRule { .. }
        | SettingSubview::GuestAccess { .. }
        | SettingSubview::ListConfirm { .. }
        | SettingSubview::History { .. } => None,
    }
}

/// Whether `text`, what stands in a window, has the beginning of `error`: all of a short one,
/// the first letters of a long one, or in a narrow window its first word and "…".
pub(super) fn begins_in(text: &str, error: &str) -> bool {
    let letters = |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let (text, whole) = (letters(text), letters(error));
    let beginning: String = whole.chars().take(BEGINNING).collect();
    if text.contains(&beginning) {
        return true;
    }
    // An address that has no room is wrapped after its "https://".
    let mut words = error
        .split_whitespace()
        .flat_map(|word| word.split_inclusive("//"));
    let word = words.next().unwrap_or_default();
    let least = word.chars().count().min(BEGINNING);
    let cuts = whole.char_indices().map(|(at, _)| at).skip(least);
    cuts.take(BEGINNING)
        .any(|at| text.contains(&format!("{}…", &whole[..at])))
}

#[cfg(test)]
mod tests;
