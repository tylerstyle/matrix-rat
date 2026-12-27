//! What asks to be pressed again before it does what cannot be taken back: a row or a button of
//! a window, an entry of a menu.
//!
//! The windows keep these questions themselves, each in a field of its own. The tests ask here
//! what is asked, and have a window ask, without knowing where it keeps that.

use super::App;
use crate::manage::{Confirm, RoleChooser, SettingSubview};
use crate::menu::Run;
use crate::modal::Modal;

/// What is asked about, by what it is, not by where it stands.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum About {
    /// An entry of a menu.
    Entry(Run),
    /// The logout in the settings.
    Logout,
    /// The logout on the login form.
    LogoutAtLogin,
    /// A row or a button about a room or a person.
    Row(Confirm),
    /// A local address to delete.
    Address(String),
    /// The role that the last admin would get.
    LastAdmin { user_id: String, level: i64 },
    /// A keyword to remove.
    Keyword(String),
    /// The message written in the "New chat" window, to drop.
    Message,
}

/// Hand-written: the ids, addresses and keywords stay out of logs.
impl std::fmt::Debug for About {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Entry(_) => "About::Entry",
            Self::Logout => "About::Logout",
            Self::LogoutAtLogin => "About::LogoutAtLogin",
            Self::Row(row) => return write!(f, "About::Row({row:?})"),
            Self::Address(_) => "About::Address",
            Self::LastAdmin { .. } => "About::LastAdmin",
            Self::Keyword(_) => "About::Keyword",
            Self::Message => "About::Message",
        })
    }
}

impl App {
    /// What the open window asks. (It is an error to ask this where none is open: there a
    /// question has gone with its window.)
    pub(crate) fn window_asks(&self) -> Option<About> {
        let last_admin = |chooser: &Option<RoleChooser>| {
            let chooser = chooser.as_ref().filter(|it| it.confirm_last_admin)?;
            let (level, _) = chooser.chosen()?;
            let user_id = chooser.user_id.clone();
            Some(About::LastAdmin { user_id, level })
        };
        match self.modal.as_ref().expect("a window is open") {
            Modal::Menu(menu) => menu.run_at(menu.armed?).map(About::Entry),
            Modal::Settings(menu) => menu.confirm_logout.then_some(About::Logout),
            Modal::Login(form) => form.logout_offered.then_some(About::LogoutAtLogin),
            Modal::Keywords(popup) => popup.confirm.clone().map(About::Keyword),
            Modal::New(form) => form.drop_asked.then_some(About::Message),
            Modal::UserInfo(popup) => {
                let row = popup.confirm.clone().map(About::Row);
                row.or_else(|| last_admin(&popup.role_chooser))
            }
            Modal::RoomInfo(info) => {
                if let Some(SettingSubview::Addresses { confirm_delete, .. }) = &info.setting_view {
                    return confirm_delete.clone().map(About::Address);
                }
                let row = info.confirm.clone().map(About::Row);
                row.or_else(|| last_admin(&info.role_chooser))
            }
            other => panic!("{other:?} asks nothing"),
        }
    }

    /// The open window asks this, or nothing any more, whatever asked it or answered.
    pub(crate) fn set_window_asks(&mut self, about: Option<About>) {
        let modal = self.modal.as_mut().expect("a window is open");
        match (modal, about) {
            (Modal::Settings(menu), None) => menu.confirm_logout = false,
            (Modal::Settings(menu), Some(About::Logout)) => menu.confirm_logout = true,
            (Modal::Login(form), None) => form.logout_offered = false,
            (Modal::Login(form), Some(About::LogoutAtLogin)) => form.logout_offered = true,
            (Modal::Keywords(popup), Some(About::Keyword(word))) => popup.confirm = Some(word),
            (Modal::New(form), Some(About::Message)) => form.drop_asked = true,
            (Modal::UserInfo(popup), Some(About::Row(row))) => popup.confirm = Some(row),
            (Modal::RoomInfo(info), Some(About::Row(row))) => info.confirm = Some(row),
            (Modal::RoomInfo(info), Some(About::Address(address))) => {
                let Some(SettingSubview::Addresses { confirm_delete, .. }) = &mut info.setting_view
                else {
                    panic!("no addresses are shown");
                };
                *confirm_delete = Some(address);
            }
            (modal, about) => panic!("{modal:?} does not ask {about:?}"),
        }
    }
}
