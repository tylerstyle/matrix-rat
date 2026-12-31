//! Every page of every window has an entry in the inventory. The tests that ask what was forgotten
//! about a window open it from there, so they would never see a page that is missing.

use std::collections::BTreeSet;

use super::{App, Fixture, extra_sweep_fixtures, fixtures};
use crate::app::collect;
use crate::devices::{KeysStage, SessionStage};
use crate::keymap::EditorStage;
use crate::manage::{OnTop, SettingSubview, Stage as NewStage};
use crate::modal::Modal;
use crate::saved::Stage as SavedStage;
use crate::ui::rows_in_view::none;

/// Names each page, so that a new one does not compile until it has a line, and lists them.
macro_rules! pages {
    ($($window:ident: $kind:ty { $($page:pat => $name:literal,)* })*) => {
        const PAGES: &[&str] = &[$($($name,)*)*];

        $(fn $window(page: &$kind) -> &'static str {
            match page {
                $($page => $name,)*
            }
        })*
    };
}

pages! {
    new: NewStage {
        NewStage::Choose => "new: choose",
        NewStage::Direct => "new: chat",
        NewStage::Create => "new: room",
        NewStage::CreateSpace => "new: space",
        NewStage::Browse => "new: browse",
        NewStage::Preview => "new: preview",
        NewStage::Invite => "new: invite",
    }
    room: OnTop {
        OnTop::Nothing => "room info",
        OnTop::Field(..) => "room info: a field",
        OnTop::Reason(_) => "room info: the reason for a ban",
        OnTop::Roles(_) => "room info: roles",
        OnTop::Page(SettingSubview::JoinRule { .. }) => "room info: who can join",
        OnTop::Page(SettingSubview::JoinSpaces { .. }) => "room info: spaces that can join",
        OnTop::Page(SettingSubview::GuestAccess { .. }) => "room info: guests",
        OnTop::Page(SettingSubview::ListConfirm { .. }) => "room info: whether to list it",
        OnTop::Page(SettingSubview::History { .. }) => "room info: history",
        OnTop::Page(SettingSubview::EncryptConfirm { .. }) => "room info: whether to encrypt",
        OnTop::Page(SettingSubview::Picture { .. }) => "room info: picture",
        OnTop::Page(SettingSubview::Addresses { .. }) => "room info: addresses",
        OnTop::Page(SettingSubview::Permissions { .. }) => "room info: permissions",
        OnTop::Page(SettingSubview::UpgradeConfirm { .. }) => "room info: whether to upgrade",
    }
    sessions: SessionStage {
        SessionStage::List => "sessions",
        SessionStage::Rename(_) => "sessions: rename",
        SessionStage::SignOut(_) => "sessions: sign out",
        SessionStage::Grant(_) => "sessions: add a device",
    }
    keys: KeysStage {
        KeysStage::Status => "keys",
        KeysStage::Export(_) => "keys: export",
        KeysStage::Import(_) => "keys: import",
        KeysStage::SetUp(_) => "keys: set up recovery",
        KeysStage::Key(_) => "keys: the recovery key",
        KeysStage::Catch(_) => "keys: catch messages",
    }
    bindings: EditorStage {
        EditorStage::Browse => "key bindings",
        EditorStage::Capture => "key bindings: press a key",
        EditorStage::Conflict { .. } => "key bindings: taken already",
    }
    saved: SavedStage {
        SavedStage::List => "saved messages",
        SavedStage::Remind(_) => "saved messages: remind me",
    }
    collected: collect::Popup {
        collect::Popup::Archive(_) => "archive",
        collect::Popup::CatchUp(_) => "summary",
    }
}

/// The page that the window shows, by its name above. `None` where nothing is known of pages.
fn page(app: &App) -> Option<&'static str> {
    if let Some(Modal::New(popup)) = &app.modal {
        Some(new(&popup.stage))
    } else if let Some(Modal::RoomInfo(info)) = &app.modal {
        Some(room(&info.on_top))
    } else if let Some(Modal::Sessions(popup)) = &app.modal {
        Some(sessions(&popup.stage))
    } else if let Some(Modal::Keys(popup)) = &app.modal {
        Some(keys(&popup.stage))
    } else if let Some(Modal::Keybinds(editor)) = &app.modal {
        Some(bindings(&editor.stage))
    } else if let Some(Modal::Saved(popup)) = &app.modal {
        Some(saved(&popup.stage))
    } else if let Some(Modal::Collect(popup)) = &app.modal {
        Some(collected(popup))
    } else {
        None
    }
}

#[test]
fn every_page_of_every_window_is_in_the_inventory() {
    let mut there = BTreeSet::new();
    let mut wrong = Vec::new();
    for Fixture { name, setup, .. } in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        let mut app = App::demo();
        setup(&mut app);
        let page = page(&app);
        // (User info has the pages of room info, but for its settings.)
        let user_info = matches!(app.modal, Some(Modal::UserInfo(_)));
        let has_pages = app.window_open().is_some_and(|window| window.has_pages());
        if has_pages && page.is_none() && !user_info {
            wrong.push(format!(
                "`page_of` in engine/src/app/held.rs knows pages of the window `{name}`: name \
                 each of them in `pages!` in engine/src/app/inventory/every_page.rs"
            ));
        }
        there.extend(page);
    }
    for page in PAGES.iter().filter(|page| !there.contains(*page)) {
        wrong.push(format!(
            "no test opens the page \"{page}\", which engine/src/app/inventory/every_page.rs \
             names: add it to `fixtures` in engine/src/app/inventory/windows.rs, and the tests \
             will tell what else it needs"
        ));
    }
    none(&wrong);
}
