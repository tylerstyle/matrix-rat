//! What the open window lists: which keys move in it, and what they and the wheel move.
//! [`crate::lists`] has what the lists have in common.

use super::collect::{ArchiveStage, Popup as CollectPopup};
use super::*;
use crate::devices::SessionStage;
use crate::keymap::EditorStage;
use crate::lists::{Keys, Move, Place};
use crate::manage::{
    InfoPopup, NewPopup, PermAction, RoomSetting, SettingSubview, Stage as NewStage,
    address_entries,
};
use crate::matrix::{RoomGuestAccess, RoomHistory, RoomJoinRule};
use crate::rowguard::RowGuard;
use crate::saved::Stage as SavedStage;

/// How far a page goes in the short lists of a room's settings, whose height nobody keeps.
const SHORT_PAGE: usize = 5;

impl App {
    /// Where this key goes in what the open window lists, if it moves in that. The keys ask
    /// here before the window does ([`Self::on_modal_key`]), and so does a browser that wants
    /// to know which chords mean something ([`Self::binds`]).
    pub(super) fn list_move(&self, key: KeyEvent) -> Option<Move> {
        if self.closes_again(key) {
            return None;
        }
        let (code, mods) = keymap::normalize(key);
        self.list_keys()?.to(code, mods)
    }

    /// This key opened the window, whatever it is bound to, and closes it again.
    pub(super) fn closes_again(&self, key: KeyEvent) -> bool {
        let (context, action) = match &self.modal {
            Some(Modal::GlobalSearch(_)) => {
                // Without one of these it is typed.
                let (code, mods) = keymap::normalize(key);
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !matches!(code, KeyCode::F(_))
                {
                    return false;
                }
                (Context::Global, Action::SearchEverywhere)
            }
            Some(Modal::Menu(_)) => (self.focus_context(), Action::ContextMenu),
            _ => return false,
        };
        action.available_on(self.platform) && self.keymap.lookup(context, key) == Some(action)
    }

    /// Which keys move in what the open window lists. `None` where it lists nothing, and while
    /// a field, a question or a request on its way has the keys.
    fn list_keys(&self) -> Option<Keys> {
        match self.modal.as_ref()? {
            Modal::Gallery(_) | Modal::Pinned(_) | Modal::Identities(_) => Some(Keys::FREE),
            Modal::Threads(_) | Modal::Keywords(_) | Modal::Stickers(_) => Some(Keys::TYPED),
            // Alt-P was the only one of the two there once.
            Modal::GlobalSearch(_) | Modal::IgnoredUsers(_) => Some(Keys {
                alt_p: true,
                ..Keys::TYPED
            }),
            // Ctrl-P is the key that opened it, and closes it.
            Modal::Palette(_) => Some(Keys {
                ctrl_p: false,
                alt_p: true,
                ..Keys::TYPED
            }),
            // In a browser it is a window of the page's, with keys of its own.
            Modal::Emoji(_) => (!self.platform.is_browser()).then_some(Keys::TYPED),
            Modal::Saved(popup) => Some(match popup.stage {
                SavedStage::List => Keys::FREE,
                // Typing anywhere in the form types a time.
                SavedStage::Remind(_) => Keys::TYPED.and_tab(),
            }),
            Modal::Sessions(popup) => {
                matches!(popup.stage, SessionStage::List).then_some(Keys::FREE)
            }
            Modal::Keybinds(editor) => {
                matches!(editor.stage, EditorStage::Browse).then_some(Keys::FREE.and_tab())
            }
            Modal::Settings(menu) => menu.editing.is_none().then_some(Keys::FREE.and_tab()),
            // A letter goes to the entry that begins with it.
            Modal::Menu(_) => Some(Keys::TAKEN.and_tab()),
            Modal::PollVote(_) => Some(Keys::FREE.and_tab()),
            Modal::Collect(CollectPopup::Archive(popup)) => {
                matches!(popup.stage, ArchiveStage::Asking).then_some(Keys::FREE.and_tab())
            }
            Modal::UserInfo(popup) if popup.role_chooser.is_some() => {
                popup.busy.is_none().then_some(Keys::FREE)
            }
            Modal::UserInfo(popup) => {
                let free = popup.busy.is_none() && popup.ban_prompt.is_none();
                free.then_some(Keys::FREE.and_tab())
            }
            Modal::RoomInfo(info) => room_info_keys(info),
            Modal::New(popup) => new_chat_keys(popup),
            Modal::Login(_)
            | Modal::Recovery(_)
            | Modal::Verify(_)
            | Modal::Search(_)
            | Modal::QuickReact(_)
            | Modal::OwnProfile(_)
            | Modal::Report(_)
            | Modal::ReasonConfirm(_)
            | Modal::Keys(_)
            | Modal::PollForm(_)
            | Modal::Details(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_)
            | Modal::Collect(CollectPopup::CatchUp(_))
            | Modal::Toast(_) => None,
        }
    }

    /// Where the user is in the list of the open window, how many entries that has, and what
    /// guards the keys in it: of a list whose entries take the same number of lines each.
    fn open_place(&mut self) -> Option<(&mut Place, usize, Option<&mut RowGuard>)> {
        Some(match &mut self.modal {
            Some(Modal::Gallery(popup)) => {
                let rows = popup.rows();
                (&mut popup.place, rows, None)
            }
            Some(Modal::Threads(popup)) => {
                let rows = popup.rows();
                (&mut popup.place, rows, None)
            }
            Some(Modal::Keywords(popup)) => {
                let rows = popup.keywords().len();
                (&mut popup.place, rows, None)
            }
            Some(Modal::Stickers(popup)) => (&mut popup.place, popup.filtered.len(), None),
            Some(Modal::Palette(popup)) => (&mut popup.place, popup.filtered.len(), None),
            Some(Modal::GlobalSearch(popup)) => (&mut popup.place, popup.hits.len(), None),
            Some(Modal::Identities(popup)) => {
                (&mut popup.place, self.identities.people.len(), None)
            }
            Some(Modal::IgnoredUsers(popup)) => {
                let rows = popup.filtered.len();
                (&mut popup.place, rows, Some(&mut popup.guard))
            }
            Some(Modal::Pinned(popup)) => {
                let rows = popup.items.len();
                (&mut popup.place, rows, Some(&mut popup.guard))
            }
            Some(Modal::Saved(popup)) if matches!(popup.stage, SavedStage::List) => {
                let rows = self.bookmarks.store.len();
                (&mut popup.place, rows, Some(&mut popup.guard))
            }
            Some(Modal::New(popup)) if popup.stage == NewStage::Browse && popup.busy.is_none() => {
                (&mut popup.dir_place, popup.dir_results.len(), None)
            }
            Some(Modal::Sessions(popup)) if matches!(popup.stage, SessionStage::List) => {
                let sessions = self.devices.sessions();
                popup.place.selected = popup.selected_index(sessions);
                (&mut popup.place, sessions.len(), None)
            }
            _ => return None,
        })
    }

    /// A key moves in what the open window lists.
    pub(super) fn move_in_list(&mut self, to: Move) {
        if let Some((place, len, guard)) = self.open_place() {
            place.go(to, len, guard);
        }
        match &mut self.modal {
            Some(Modal::Threads(_)) => self.maybe_load_more_threads(false),
            Some(Modal::Keywords(popup)) => popup.moved(),
            Some(Modal::Saved(popup)) => {
                if let SavedStage::Remind(form) = &mut popup.stage {
                    form.step(to.rows(form.rows()));
                }
                self.saved_fetch_visible();
            }
            Some(Modal::Sessions(popup)) => popup.moved(self.devices.sessions()),
            Some(Modal::Emoji(picker)) => picker.step_rows(to.rows(picker.rows)),
            Some(Modal::Settings(menu)) => menu.go(to),
            Some(Modal::Keybinds(editor)) => editor.go(to),
            Some(Modal::Menu(menu)) => menu.go(to),
            Some(Modal::PollVote(popup)) => popup.step(to.rows(popup.answers.len())),
            Some(Modal::Collect(CollectPopup::Archive(popup))) => {
                let len = popup.spans().len();
                popup.selected = to.row_from(popup.selected, len, len);
            }
            Some(Modal::UserInfo(_)) => self.move_in_user_info(to),
            Some(Modal::RoomInfo(info)) => move_in_room_info(info, to),
            Some(Modal::New(popup)) => match popup.stage {
                NewStage::Choose => {
                    let len = NewStage::CHOICES.len();
                    popup.choice = to.round_from(popup.choice, len, len);
                }
                NewStage::Browse => self.maybe_load_more_dir(false),
                NewStage::Direct | NewStage::Invite => popup.go_user_search(to),
                NewStage::Create | NewStage::CreateSpace | NewStage::Preview => {}
            },
            _ => {}
        }
    }

    fn move_in_user_info(&mut self, to: Move) {
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        if let Some(chooser) = &mut popup.role_chooser {
            chooser.step(to.rows(chooser.options.len()));
            return;
        }
        let user_id = popup.user_id.clone();
        let ctx = self.user_info_ctx(&user_id);
        if let Some(Modal::UserInfo(popup)) = &mut self.modal {
            popup.go(to, &ctx);
        }
    }

    /// The wheel or a swipe anywhere, while a window is open: they are for what it lists or
    /// says. Whether it has any use for them.
    pub(super) fn wheel_in_window(&mut self, amount: ScrollAmount) -> bool {
        if let Some(text) = self.modal_text() {
            text.wheel(amount.delta(2));
            return true;
        }
        if self.wheel_in_list(amount) {
            return true;
        }
        let lines = amount.delta(2);
        match &mut self.modal {
            // It has no scrolling of its own: a menu taller than the window shows what is
            // around the highlighted entry.
            Some(Modal::Menu(menu)) => {
                let last = menu.items.len().saturating_sub(1);
                let to = menu.selected.saturating_add_signed(amount.delta(1));
                menu.select(to.min(last));
            }
            Some(Modal::Emoji(picker)) => picker.scroll_by(lines),
            Some(Modal::RoomInfo(info)) => info.scroll_by(lines),
            Some(Modal::Keybinds(editor)) => editor.scroll_by(lines),
            Some(Modal::UserInfo(_)) => self.scroll_user_info(lines),
            // Not while a value is being typed.
            Some(Modal::Settings(menu)) => {
                if menu.editing.is_none() {
                    menu.scroll_by(lines);
                }
            }
            Some(Modal::PollForm(form)) => {
                let last = form.slots().len().saturating_sub(3);
                form.scroll = form.scroll.saturating_add_signed(lines).min(last);
            }
            // As in a menu.
            Some(Modal::PollVote(popup)) => popup.step(amount.delta(1)),
            Some(Modal::Verify(popup)) => popup.scroll_by(lines),
            Some(Modal::Saved(popup)) => {
                if let SavedStage::Remind(form) = &mut popup.stage {
                    form.step(amount.delta(1));
                }
            }
            // The people found: its other windows list nothing. A notch is one of them, as there
            // are ten at most, and as few as two on the screen.
            Some(Modal::New(popup)) => {
                if popup.stage != NewStage::Browse {
                    popup.scroll_user_search(amount.delta(1));
                }
            }
            Some(Modal::Sessions(_)) => {}
            _ => return false,
        }
        true
    }

    /// The same in a list whose entries take the same number of lines each.
    fn wheel_in_list(&mut self, amount: ScrollAmount) -> bool {
        let Some((place, len, _)) = self.open_place() else {
            return false;
        };
        place.wheel(amount.delta(place.notch()), len);
        match &self.modal {
            Some(Modal::Threads(_)) => self.maybe_load_more_threads(true),
            Some(Modal::Saved(_)) => self.saved_fetch_visible(),
            Some(Modal::New(_)) if !amount.is_up() => self.maybe_load_more_dir(true),
            _ => {}
        }
        true
    }
}

fn room_info_keys(info: &InfoPopup) -> Option<Keys> {
    if let Some(view) = &info.setting_view {
        let editable = |setting| info.setting_editable(setting);
        return match view {
            _ if info.busy.is_some() => None,
            SettingSubview::JoinRule { .. }
            | SettingSubview::GuestAccess { .. }
            | SettingSubview::History { .. }
            | SettingSubview::JoinSpaces { .. } => Some(Keys::FREE),
            // On its field, where there is one.
            SettingSubview::Addresses { focus: 0, .. } if editable(RoomSetting::Addresses) => {
                Some(Keys::TYPED)
            }
            SettingSubview::Addresses { .. } => Some(Keys::FREE),
            SettingSubview::Permissions { .. } => {
                editable(RoomSetting::Permissions).then_some(Keys::FREE)
            }
            // Texts, and forms.
            SettingSubview::ListConfirm { .. }
            | SettingSubview::UpgradeConfirm { .. }
            | SettingSubview::EncryptConfirm { .. }
            | SettingSubview::Picture { .. } => None,
        };
    }
    if info.ban_prompt.is_some() {
        None
    } else if info.role_chooser.is_some() {
        Some(Keys::FREE)
    } else {
        // Typing anywhere filters the members.
        info.editing.is_none().then_some(Keys::TAKEN.and_tab())
    }
}

fn move_in_room_info(info: &mut InfoPopup, to: Move) {
    if let Some(chooser) = &mut info.role_chooser
        && info.setting_view.is_none()
    {
        chooser.step(to.rows(chooser.options.len()));
        return;
    }
    let addresses = info
        .details
        .as_ref()
        .map_or(0, |d| address_entries(d).len());
    let round = |selected: &mut usize, len| *selected = to.round_from(*selected, len, len);
    match &mut info.setting_view {
        None => info.go(to),
        Some(SettingSubview::JoinRule { selected }) => {
            round(selected, RoomJoinRule::EDITABLE.len());
        }
        Some(SettingSubview::GuestAccess { selected }) => {
            round(selected, RoomGuestAccess::ALL.len());
        }
        Some(SettingSubview::History { selected }) => round(selected, RoomHistory::ALL.len()),
        Some(SettingSubview::JoinSpaces {
            rows,
            selected,
            focus,
            ..
        }) => {
            *selected = to.row_from(*selected, SHORT_PAGE, rows.len());
            *focus = 0;
        }
        Some(SettingSubview::Addresses {
            selected,
            confirm_delete,
            ..
        }) => {
            if to.is_page() {
                info.address_guard.paging();
            }
            let by = to.rows(SHORT_PAGE);
            *selected = info.address_guard.step(*selected, by, addresses);
            *confirm_delete = None;
        }
        Some(SettingSubview::Permissions { selected, .. }) => {
            // Its two buttons are rows, too.
            let rows = PermAction::ALL.len() + 2;
            *selected = to.row_from(*selected, rows, rows);
        }
        Some(_) => {}
    }
}

fn new_chat_keys(popup: &NewPopup) -> Option<Keys> {
    if popup.busy.is_some() {
        return None;
    }
    match popup.stage {
        NewStage::Choose => Some(Keys::FREE.and_tab()),
        NewStage::Browse => Some(Keys::TYPED),
        // The people found, while the field they were searched in has the keys.
        NewStage::Direct | NewStage::Invite => {
            let found = !popup.user_results.is_empty() && popup.field_at(popup.focus).is_some();
            found.then_some(Keys::TYPED)
        }
        NewStage::Preview | NewStage::Create | NewStage::CreateSpace => None,
    }
}

#[cfg(test)]
mod tests;
