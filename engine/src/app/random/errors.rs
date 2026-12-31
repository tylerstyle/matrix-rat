//! What went wrong, as the open window has it, and whether it can be seen there: for the rule
//! that whoever is told no sees why, on the lowest screen too. Where nothing is seen, Enter
//! seems to do nothing.

use crate::app::App;
use crate::app::collect::{ArchiveStage, CatchUpStage, Popup as Collect};
use crate::catching::{CatchStep, NOT_THE_KEY};
use crate::devices::{KeysStage, SessionStage};
use crate::grant::{Digits, Step as GrantStep};
use crate::keymap::EditorStage;
use crate::manage::{NewPopup, SettingSubview, Stage};
use crate::matrix::VerifyStage;
use crate::modal::{Modal, ThreadsLoad};
use crate::qr_login::Step as CodeStep;
use crate::recovery::{NOT_ACCEPTED, OLD_KEY_LEFT, SetUpStep};
use crate::text::{is_blank, sanitize_line};
use crate::verify::{PopupKind, TOO_SMALL};

/// So much of an error is its beginning, blanks not counted.
const BEGINNING: usize = 12;

/// The error that the open window has to show: what it draws in the look of one because something
/// did not work or cannot be done. None while something is being done or asked: that stands in its
/// place.
///
/// Not among them, though in the same look:
/// - what is missing of a list that is shown all the same: the members of a room or its other
///   addresses that did not come (`members_error`, `local_aliases_error`), older files. It has the
///   row of a hint, and gives way to what is told of an action. Where nobody is listed the members'
///   stands among the lines that scroll, below the last row;
/// - how something stands (the encryption, a session, a reminder that is due), and the lines of a
///   report;
/// - what is lost by a yes. While that is asked, the rule for questions holds; else it warns of
///   what is typed or set (an address without `https`), as long as there is room.
pub(super) fn of(app: &App) -> Option<String> {
    if app.question().is_some() {
        return None;
    }
    let error: &str = match app.modal.as_ref()? {
        Modal::Login(form) => match &form.code {
            Some(code) => match &code.step {
                CodeStep::Digits(digits) => of_digits(digits),
                CodeStep::Ended { end, .. } => Some(crate::qr_login::end_words(*end)),
                CodeStep::Making
                | CodeStep::Code(_)
                | CodeStep::Approve { .. }
                | CodeStep::Keys { .. }
                | CodeStep::Stopping { .. } => None,
            },
            None => {
                let waits = form.busy.is_some() || form.browser_url.is_some();
                form.error.as_deref().filter(|_| !waits)
            }
        },
        Modal::Recovery(form) => form.error.as_deref().filter(|_| !form.busy),
        Modal::Verify(popup) if popup.kind == PopupKind::Flow => {
            match &app.verify.flow.as_ref()?.stage {
                VerifyStage::Cancelled { reason } => Some(reason.as_str()),
                VerifyStage::Compare { .. } => (!popup.compare_shown).then_some(TOO_SMALL),
                VerifyStage::Requested
                | VerifyStage::Invited
                | VerifyStage::Waiting
                | VerifyStage::Ready
                | VerifyStage::Starting
                | VerifyStage::Confirmed
                | VerifyStage::Saving
                | VerifyStage::Done
                | VerifyStage::Unsigned
                | VerifyStage::Unconfirmed => None,
            }
        }
        Modal::Verify(popup) => popup
            .password_error
            .filter(|_| popup.has_field(&app.verify)),
        Modal::New(form) => of_new(form),
        Modal::RoomInfo(info) => {
            let page = info.on_top.page();
            // (A page of a room whose details have not come is "Loading…".)
            if info.busy.is_some() || page.is_some() && info.details.is_none() {
                return None;
            }
            let error = page.and_then(of_page);
            // (Its own error first, then what is wrong with the levels that are picked.)
            if error.is_none()
                && let Some(SettingSubview::Permissions { draft, .. }) = page
                && let Some(refused) = info.levels_refused(draft)
            {
                return as_drawn(&refused);
            }
            error.or(info.error.as_deref())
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
                GrantStep::Digits(digits) => of_digits(digits),
                GrantStep::Ended(end) => Some(crate::grant::end_words(*end)),
                GrantStep::Asking
                | GrantStep::Refused(_)
                | GrantStep::Making
                | GrantStep::Code(_)
                | GrantStep::Approve { .. }
                | GrantStep::Keys
                | GrantStep::Done
                | GrantStep::Left => None,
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
            KeysStage::SetUp(form) if form.request.is_some() => None,
            KeysStage::SetUp(form) => match &form.step {
                SetUpStep::Failed(error) => Some(error.as_str()),
                SetUpStep::Password { rejected, .. } => rejected.then_some(NOT_ACCEPTED),
                SetUpStep::Ask
                | SetUpStep::Sure
                | SetUpStep::Web { .. }
                | SetUpStep::BackupExists
                | SetUpStep::LosesCaught => None,
            },
            KeysStage::Key(shown) => match &shown.save {
                Some(save) if save.request.is_some() => None,
                // What became of the last button comes first.
                None if shown.note.is_some() => None,
                save => {
                    let error = save.as_ref().and_then(|save| save.error.as_deref());
                    let old = || shown.old_key_left.then_some(OLD_KEY_LEFT);
                    error.filter(|error| !is_blank(error)).or_else(old)
                }
            },
            KeysStage::Catch(form) if form.request.is_some() => None,
            KeysStage::Catch(form) => match &form.step {
                CatchStep::Failed(error) => Some(error.as_str()),
                CatchStep::Key { rejected, .. } => rejected.then_some(NOT_THE_KEY),
                CatchStep::Asking
                | CatchStep::Offer { .. }
                | CatchStep::On(_)
                | CatchStep::TurnOff { .. }
                | CatchStep::Loses { .. } => None,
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
            CatchUpStage::Failed { why, .. } => Some(why.as_str()),
            _ => None,
        },
        Modal::Keybinds(editor) => match editor.stage {
            // (Whether another action gives up its key is a question.)
            EditorStage::Conflict { .. } => None,
            EditorStage::Browse | EditorStage::Capture => {
                let told = editor.feedback.as_ref();
                told.and_then(|(text, is_error)| is_error.then_some(text.as_str()))
            }
        },
        Modal::Threads(list) => {
            (list.load == ThreadsLoad::Failed).then_some(crate::modal::THREADS_NOT_LOADED)
        }
        Modal::Emoji(_)
        | Modal::QuickReact(_)
        | Modal::Settings(_)
        | Modal::Palette(_)
        | Modal::Search(_)
        | Modal::GlobalSearch(_)
        | Modal::Menu(_)
        | Modal::IgnoredUsers(_)
        | Modal::Stickers(_)
        | Modal::Details(_)
        | Modal::Identities(_)
        | Modal::Doctor(_)
        | Modal::CrashNote(_)
        | Modal::Gallery(_)
        | Modal::Toast(_) => None,
    }?;
    as_drawn(error)
}

/// Where the words of the open window stand that a key moves up and down, if they can hold an error:
/// their first line in sight. None where they have no row: then the title tells of it, and that
/// does not move.
pub(super) fn words_at(app: &App) -> Option<usize> {
    let Some(Modal::Verify(popup)) = &app.modal else {
        return None;
    };
    (popup.page > 0).then_some(popup.scroll)
}

/// Whether those words were moved from where they show an error that has just come: at their end if
/// it is why a password was not taken, else at their first line. Where all of them have room, nobody
/// can.
pub(super) fn moved(app: &App) -> bool {
    let Some(first) = words_at(app) else {
        return false;
    };
    match &app.modal {
        Some(Modal::Verify(popup)) if popup.most == 0 => false,
        Some(Modal::Verify(popup)) if popup.has_field(&app.verify) => !popup.at_the_end,
        _ => first > 0,
    }
}

/// An error as a window draws it. None where nothing is seen of it.
fn as_drawn(error: &str) -> Option<String> {
    Some(sanitize_line(error)).filter(|error| !is_blank(error))
}

/// The digits of a login by QR code, on either of the two devices. Once they are sent, the other
/// device is waited for.
fn of_digits(digits: &Digits) -> Option<&str> {
    digits.error.filter(|_| !digits.sent)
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

/// What a server might say, too long for one line of a window.
pub(super) const ERROR: &str =
    "The server said that this is not allowed here, and asks you to try again.";

/// What the open window was asked for goes wrong: [`ERROR`] comes where the window has the place
/// for one, or what it says in words of its own. Nothing happens in a window that cannot tell of
/// any.
///
/// Such a window has a line in [`of`] and one here: from here the random events and the tests of
/// this module know that there is something to ask for.
pub(super) fn put(app: &mut App) {
    say(app, ERROR);
}

/// As [`put`], with these words.
fn say(app: &mut App, why: &'static str) {
    let error = || Some(why.to_owned());
    let Some(modal) = &mut app.modal else {
        return;
    };
    match modal {
        Modal::Login(form) => match &mut form.code {
            Some(code) => {
                if let CodeStep::Digits(digits) = &mut code.step {
                    digits.error = Some(why);
                }
            }
            None => form.error = error(),
        },
        Modal::Recovery(form) => form.error = error(),
        Modal::Verify(popup) if popup.has_field(&app.verify) => popup.say_why_not(why),
        Modal::Verify(popup) if popup.kind == PopupKind::Flow => {
            if let Some(flow) = &mut app.verify.flow {
                let reason = why.to_owned();
                flow.stage = VerifyStage::Cancelled { reason };
                popup.rearm();
            }
        }
        Modal::Verify(_) => {}
        Modal::New(form) => match form.stage {
            Stage::Browse => form.dir_error = error(),
            Stage::Choose
            | Stage::Create
            | Stage::CreateSpace
            | Stage::Direct
            | Stage::Invite
            | Stage::Preview => form.error = error(),
        },
        Modal::RoomInfo(info) if info.details.is_none() => info.details_failed(why.to_owned()),
        Modal::RoomInfo(info) => info.error = error(),
        Modal::UserInfo(info) if info.profile.is_none() => info.not_looked_up(why.to_owned()),
        Modal::UserInfo(info) => info.error = error(),
        Modal::OwnProfile(form) => form.error = error(),
        Modal::Report(form) => form.error = error(),
        Modal::ReasonConfirm(form) => form.error = error(),
        Modal::Pinned(popup) => {
            popup.loading = false;
            popup.error = error();
        }
        Modal::PollForm(form) => form.error = error(),
        Modal::PollVote(vote) => vote.error = error(),
        Modal::Keywords(popup) => popup.error = error(),
        Modal::Keybinds(editor) => editor.feedback = Some((why.to_owned(), true)),
        Modal::Threads(list) => list.load = ThreadsLoad::Failed,
        Modal::Sessions(popup) => match &mut popup.stage {
            SessionStage::Rename(form) => form.error = error(),
            SessionStage::SignOut(form) => form.error = error(),
            SessionStage::List => app.devices.list = Some(Err(why.to_owned())),
            SessionStage::Grant(grant) => {
                if let GrantStep::Digits(digits) = &mut grant.step {
                    digits.error = Some(why);
                }
            }
        },
        Modal::Keys(popup) => match &mut popup.stage {
            KeysStage::Export(form) => form.error = error(),
            KeysStage::Import(form) => form.error = error(),
            KeysStage::Key(shown) => match &mut shown.save {
                Some(save) => save.error = error(),
                None => shown.old_key_left = true,
            },
            KeysStage::SetUp(form) => {
                if let SetUpStep::Password { rejected, .. } = &mut form.step {
                    *rejected = true;
                } else {
                    form.show(SetUpStep::Failed(why.to_owned()));
                }
            }
            KeysStage::Catch(form) => {
                if let CatchStep::Key { rejected, .. } = &mut form.step {
                    *rejected = true;
                } else {
                    form.show(CatchStep::Failed(why.to_owned()));
                }
            }
            KeysStage::Status => {}
        },
        Modal::Saved(popup) => match &mut popup.stage {
            crate::saved::Stage::Remind(form) => form.error = error(),
            crate::saved::Stage::List => {}
        },
        Modal::Collect(Collect::Archive(popup)) => {
            popup.stage = ArchiveStage::Failed(why.to_owned());
        }
        Modal::Collect(Collect::CatchUp(popup)) => popup.stage = CatchUpStage::failed(why),
        Modal::Emoji(_)
        | Modal::QuickReact(_)
        | Modal::Settings(_)
        | Modal::Palette(_)
        | Modal::Search(_)
        | Modal::GlobalSearch(_)
        | Modal::Menu(_)
        | Modal::IgnoredUsers(_)
        | Modal::Stickers(_)
        | Modal::Details(_)
        | Modal::Identities(_)
        | Modal::Doctor(_)
        | Modal::CrashNote(_)
        | Modal::Gallery(_)
        | Modal::Toast(_) => {}
    }
}

/// As [`put`], where a page of room info has a place of its own for what went wrong on it. Whether
/// it has one.
pub(super) fn put_on_page(app: &mut App) -> bool {
    say_on_page(app, ERROR)
}

/// As [`put_on_page`], with these words.
fn say_on_page(app: &mut App, why: &str) -> bool {
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        return false;
    };
    let error = match info.on_top.page_mut() {
        Some(
            SettingSubview::JoinSpaces { error, .. }
            | SettingSubview::EncryptConfirm { error, .. }
            | SettingSubview::Picture { error, .. }
            | SettingSubview::Addresses { error, .. }
            | SettingSubview::Permissions { error, .. }
            | SettingSubview::UpgradeConfirm { error, .. },
        ) => error,
        Some(
            SettingSubview::JoinRule { .. }
            | SettingSubview::GuestAccess { .. }
            | SettingSubview::ListConfirm { .. }
            | SettingSubview::History { .. },
        )
        | None => return false,
    };
    *error = Some(why.to_owned());
    true
}

/// Picks a level that the user may not give, where room info shows who may do what: that cannot be
/// saved, and the page says so. Whether it is that page.
///
/// The keys lead there only in a room whose permissions the user may change without being its
/// creator, and there is none in the inventory.
pub(super) fn pick_too_high(app: &mut App) -> bool {
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        return false;
    };
    let page = info.on_top.page_mut();
    let (Some(SettingSubview::Permissions { draft, .. }), Some(details)) =
        (page, &mut info.details)
    else {
        return false;
    };
    details.settings_power.can_permissions = true;
    details.own_is_creator = false;
    draft.next.kick = details.own_power_level + 50;
    true
}

/// Whether `text`, what stands in a window, has the beginning of `error`: all of a short one,
/// the first letters of a long one, or in a narrow window its first word (but three letters at
/// least) and "…".
pub(super) fn begins_in(text: &str, error: &str) -> bool {
    // (The window's sides, and the marks that there is more, stand between two of its lines.)
    let is_letter = |c: &char| !c.is_whitespace() && !matches!(c, '│' | '▲' | '▼' | '↕');
    let letters = |text: &str| -> String { text.chars().filter(is_letter).collect() };
    let (text, whole) = (letters(text), letters(error));
    let beginning: String = whole.chars().take(BEGINNING).collect();
    if text.contains(&beginning) {
        return true;
    }
    // An address that has no room is wrapped after its "https://".
    let mut words = error
        .split_whitespace()
        .flat_map(|word| word.split_inclusive("://"));
    let word = words.next().unwrap_or_default();
    let least = word.chars().count().clamp(3, BEGINNING);
    let cuts = whole.char_indices().map(|(at, _)| at).skip(least);
    cuts.take(BEGINNING)
        .any(|at| text.contains(&format!("{}…", &whole[..at])))
}

#[cfg(test)]
pub(super) mod tests;
