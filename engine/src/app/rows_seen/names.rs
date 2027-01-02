//! Which entry a row is: a number made of what tells the entry from the others of its list, and
//! never of its place there. A row and a button about the same entry are two things to click, and
//! have different numbers: the one can come to where the other was.

use std::cell::{OnceCell, RefCell};
use std::hash::{BuildHasher, Hash, RandomState};
use std::mem::discriminant;

use super::Row;
use super::texts::{Parts, Texts};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::voice::DraftKey;
use crate::devices::Click as DevicesClick;
use crate::manage::{Click as ManageClick, SettingSubview};
use crate::modal::{Modal, Pick};
use crate::model::Message;
use crate::people::UserInfoRow;
use crate::ui::hit::HitId;

/// Whether this is a part of a message that is known by its place among others of its kind.
pub(super) fn in_message(hit: HitId) -> bool {
    matches!(
        hit,
        HitId::Reaction(..) | HitId::PollAnswer(..) | HitId::Link(..) | HitId::CopyCode(..)
    )
}

/// Whether this is the chat or something in it.
pub(super) fn in_chat(hit: HitId) -> bool {
    hit == HitId::Pane(Pane::Timeline) || hit.message().is_some()
}

/// Whether a click on this part of a message says something in the user's name at once.
pub(super) fn is_said_at_once(hit: HitId) -> bool {
    matches!(hit, HitId::Reaction(..) | HitId::PollAnswer(..))
}

/// What tells a message from the others: messages have the same reactions, and polls may number their
/// answers alike. (The event, where there is one: a timeline that is loaded anew has other ids.)
fn name_of(message: &Message) -> &str {
    message.event_id().unwrap_or(&message.id)
}

/// The entries of the lists as they are now.
pub(super) struct Names<'a> {
    app: &'a App,
    hashes: &'a RandomState,
    /// The rows of the info about a person, which are put together anew at each call.
    person: OnceCell<Vec<UserInfoRow>>,
    texts: RefCell<Texts>,
}

impl<'a> Names<'a> {
    pub(super) fn new(app: &'a App, hashes: &'a RandomState, texts: Texts) -> Self {
        Self {
            app,
            hashes,
            person: OnceCell::new(),
            texts: RefCell::new(texts.look_again()),
        }
    }

    /// The texts of the messages that it has taken apart, for the next time.
    pub(super) fn into_texts(self) -> Texts {
        self.texts.into_inner()
    }

    /// What can be clicked in the frame that was just drawn.
    pub(super) fn drawn(&self) -> Vec<Row> {
        let row = |&(at, id): &(_, HitId)| {
            let seen = self.of(id);
            Row {
                at,
                id,
                seen,
                known: seen,
            }
        };
        self.texts.borrow_mut().frame_is_drawn();
        self.app.hits.entries().iter().map(row).collect()
    }

    /// `list` keeps the entries of two lists apart that could be drawn at the same place.
    fn name(&self, list: &str, entry: impl Hash) -> Option<u64> {
        Some(self.hashes.hash_one((list, entry)))
    }

    /// The entry a click on `hit` is for, and as what of it (its row, its button). `None`: there is
    /// none in its list any more, or it is no row of a list that changes.
    pub(super) fn of(&self, hit: HitId) -> Option<u64> {
        let entry = self.entry(hit)?;
        Some(self.hashes.hash_one((discriminant(&hit), entry)))
    }

    /// A new `HitId` with the number of a row belongs to the arms with a name, unless nothing but
    /// the user's own input can change what that number stands for.
    fn entry(&self, hit: HitId) -> Option<u64> {
        let app = self.app;
        match hit {
            HitId::Palette(row) => {
                let Some(Modal::Palette(palette)) = &app.modal else {
                    return None;
                };
                let entry = palette.entry_at(row)?;
                let id = match &entry.target {
                    crate::palette::Target::Room(id) => Some(id),
                    crate::palette::Target::Space(space) => space.as_ref().map(|(_, id)| id),
                    crate::palette::Target::Action(_) | crate::palette::Target::Theme(_) => None,
                };
                // (Rooms and spaces can have the same name, and change it.)
                let title = id.is_none().then_some(&entry.title);
                self.name("palette", (entry.category.label(), id, title))
            }
            HitId::GlobalSearch(row) => {
                let Some(Modal::GlobalSearch(search)) = &app.modal else {
                    return None;
                };
                let hit = search.hit_at(row)?;
                self.name("search", (&hit.room_id, &hit.event_id))
            }
            HitId::ThreadRow(row) => {
                let Some(Modal::Threads(popup)) = &app.modal else {
                    return None;
                };
                self.name("threads", &popup.thread_at(row)?.root)
            }
            HitId::GalleryRow(row) => {
                let Some(Modal::Gallery(popup)) = &app.modal else {
                    return None;
                };
                self.name("gallery", &popup.found.get(row)?.id)
            }
            HitId::StickerRow(row) => {
                let Some(Modal::Stickers(picker)) = &app.modal else {
                    return None;
                };
                let sticker = picker.sticker_at(row)?;
                self.name("stickers", (&sticker.url, &sticker.name))
            }
            // For the pack of the highlighted sticker, which it names.
            HitId::StickerPackGlobal => {
                let Some(Modal::Stickers(picker)) = &app.modal else {
                    return None;
                };
                self.name("pack", picker.selected_global_target()?)
            }
            HitId::Emoji(row) => {
                let Some(Modal::Emoji(picker)) = &app.modal else {
                    return None;
                };
                match picker.results.get(row)? {
                    Pick::Unicode(emoji) => self.name("emoji", emoji.as_str()),
                    Pick::Custom(_) => {
                        let custom = picker.custom_at(row)?;
                        self.name("own emoji", (&custom.url, &custom.shortcode))
                    }
                }
            }
            HitId::EmojiPackGlobal(section) => {
                let Some(Modal::Emoji(picker)) = &app.modal else {
                    return None;
                };
                self.name("pack", picker.section_global_target(section)?)
            }
            HitId::KeywordRow(row) | HitId::KeywordRemove(row) => {
                let Some(Modal::Keywords(popup)) = &app.modal else {
                    return None;
                };
                self.name("keywords", popup.keywords().get(row)?)
            }
            HitId::UserSearchRow(row) | HitId::UserSearchInfo(row) => {
                let Some(Modal::New(popup)) = &app.modal else {
                    return None;
                };
                self.name("people", &popup.user_results.get(row)?.user_id)
            }
            HitId::UserInfoRow(row) => self.about_a_person(row),
            HitId::UserInfoRoleOption(row) => self.role(row),
            HitId::PollVoteAnswer(row) => {
                let Some(Modal::PollVote(popup)) = &app.modal else {
                    return None;
                };
                self.name("answers", &popup.answers.get(row)?.id)
            }
            HitId::Menu(row) => {
                let Some(Modal::Menu(menu)) = &app.modal else {
                    return None;
                };
                self.name("menu", &menu.items.get(row)?.label)
            }
            HitId::QuickReact(slot) => {
                let slots = match &app.modal {
                    Some(Modal::QuickReact(popup)) => Some(&popup.slots),
                    Some(Modal::Menu(menu)) => menu.quick_react.as_ref(),
                    _ => None,
                };
                self.name("quick reactions", slots?.get(slot)?.as_str())
            }
            HitId::Complete(row) => {
                let completion = app.complete.active.as_ref()?;
                let entry = completion.items.get(row)?;
                self.name("completions", (&entry.primary, &entry.secondary))
            }
            HitId::Attachment(row) | HitId::AttachmentPlay(row) => {
                let files = app.attach.files(app.attach_scope().as_ref());
                match DraftKey::from_source(&files.get(row)?.source) {
                    DraftKey::Path(path) => self.name("file", path),
                    // (The bytes stay where they are as long as the file waits.)
                    DraftKey::Bytes(data) => self.name("bytes", data.as_ptr().addr()),
                    DraftKey::Picked(id) => self.name("picked", id),
                }
            }
            HitId::Reaction(message, at) => {
                let message = app.messages().get(message)?;
                let key = &message.reactions.get(at)?.key;
                self.name("reactions", (name_of(message), key))
            }
            HitId::PollAnswer(message, at) => {
                let message = app.messages().get(message)?;
                let answer = message.poll.as_ref()?.answers.get(at)?;
                self.name("answers", (name_of(message), &answer.id))
            }
            HitId::Link(message, at) => {
                self.in_text(message, |parts| self.name("links", parts.links.get(at)?))
            }
            HitId::CopyCode(message, at) => {
                self.in_text(message, |parts| self.name("code", parts.code.get(at)?))
            }
            // By its room: a call that is opened or declined is that one, also if it rings anew.
            HitId::Do(Action::OpenCall) => self.name("open call", app.call_to_open()?),
            HitId::Do(Action::DeclineCall) => {
                self.name("decline call", &app.ringing_call.as_ref()?.room_id)
            }
            HitId::Do(Action::Manage(click)) => self.in_room_popups(click),
            HitId::Do(Action::Devices(click)) => self.in_sessions(click),
            // They have a guard of their own.
            HitId::IgnoredRow(_)
            | HitId::IgnoredUnignore(_)
            | HitId::PinnedRow(_)
            | HitId::PinnedUnpin(_)
            | HitId::SavedRow(_)
            | HitId::SavedRemind(_)
            | HitId::SavedRemove(_) => None,
            // They are followed to where they went.
            HitId::Message(_)
            | HitId::Image(_)
            | HitId::PlayMedia(_)
            | HitId::NoteButton(..)
            | HitId::Thread(_)
            | HitId::ReplyQuote(_)
            | HitId::Sender(_)
            | HitId::Room(_)
            | HitId::BarRoom(_) => None,
            // The number stands for the same thing as long as the window is open, or until the
            // user changes the form themselves.
            HitId::Input(_)
            | HitId::InputLabel(_)
            | HitId::Setting(..)
            | HitId::KeybindRow(_)
            | HitId::KeybindBtn(_)
            | HitId::OwnProfileSlot(_)
            | HitId::ReasonConfirmBtn(_)
            | HitId::PollFormSlot(_)
            | HitId::PollFormRemove(_)
            | HitId::PollFormMaxStep(_)
            | HitId::PollVoteBtn(_)
            | HitId::EmojiCategory(_)
            | HitId::ViewerStep(_)
            | HitId::Collect(_)
            | HitId::ReminderChoice(_)
            | HitId::KeyBar(_) => None,
            // One of its kind.
            HitId::Pane(_)
            | HitId::RoomFilter
            | HitId::ComposerText
            | HitId::Splitter
            | HitId::Button(_)
            | HitId::Do(_)
            | HitId::Backdrop
            | HitId::Overlay
            | HitId::PopupEscape
            | HitId::ReportIgnoreToggle
            | HitId::ReportSubmit
            | HitId::UserInfoCopy
            | HitId::UserInfoBanSubmit
            | HitId::Toast
            | HitId::ToastDetails
            | HitId::QuickReactMore
            | HitId::DetailsFlip
            | HitId::DetailsCopy
            | HitId::DoctorCopy
            | HitId::CrashNoteView
            | HitId::CrashNoteCopy
            | HitId::CrashNoteHide
            | HitId::CrashNoteClear
            | HitId::PasteText
            | HitId::ThreadsMore
            | HitId::ThreadsMine
            | HitId::GalleryMore
            | HitId::ViewerPlay
            | HitId::SavedGap
            | HitId::ReminderDue
            | HitId::StatusMentions
            | HitId::StatusPlayback
            | HitId::AudioSpeed
            | HitId::StatusRecording
            | HitId::StatusUpload
            | HitId::UpdateReload
            | HitId::WorkerRestart
            | HitId::ComposerSend => None,
        }
    }

    /// The name of a part of the text of the message at this position, as that text is now.
    fn in_text(&self, at: usize, name: impl FnOnce(&Parts) -> Option<u64>) -> Option<u64> {
        let message = self.app.messages().get(at)?;
        let mut texts = self.texts.borrow_mut();
        name(texts.parts(at, message, self.hashes))
    }

    /// A row of the info about a person: something to do with them, or a room shared with them.
    fn about_a_person(&self, row: usize) -> Option<u64> {
        let Some(Modal::UserInfo(popup)) = &self.app.modal else {
            return None;
        };
        let ctx = || self.app.user_info_ctx(&popup.user_id);
        let rows = self.person.get_or_init(|| popup.rows(&ctx()));
        match rows.get(row)? {
            // By what it says: the row for ignoring them also ends that.
            UserInfoRow::Action(action) => {
                let ignored = self.app.ignored_users.contains(&popup.user_id);
                self.name("person", action.label(ignored))
            }
            UserInfoRow::SharedRoom(at) => {
                self.name("shared rooms", &popup.shared_rooms().get(*at)?.room_id)
            }
        }
    }

    fn role(&self, row: usize) -> Option<u64> {
        let on_top = match &self.app.modal {
            Some(Modal::RoomInfo(info)) => &info.on_top,
            Some(Modal::UserInfo(popup)) => &popup.on_top,
            _ => return None,
        };
        self.name("roles", on_top.roles()?.options.get(row)?)
    }

    /// The windows about rooms.
    fn in_room_popups(&self, click: ManageClick) -> Option<u64> {
        let popup = || match &self.app.modal {
            Some(Modal::New(popup)) => Some(popup),
            _ => None,
        };
        match click {
            ManageClick::BrowseRow(row) => {
                self.name("directory", &popup()?.dir_results.get(row)?.room_id)
            }
            ManageClick::PreviewBtn(at) => {
                let button = *popup()?.preview_buttons().get(at)?;
                self.name("preview", button.label())
            }
            ManageClick::RoleOption(row) => self.role(row),
            ManageClick::SettingChoice(row) => {
                let Some(Modal::RoomInfo(info)) = &self.app.modal else {
                    return None;
                };
                match info.on_top.page()? {
                    SettingSubview::JoinSpaces { rows, .. } => {
                        self.name("spaces", &rows.get(row)?.id)
                    }
                    // Always the same ones.
                    SettingSubview::JoinRule { .. }
                    | SettingSubview::GuestAccess { .. }
                    | SettingSubview::ListConfirm { .. }
                    | SettingSubview::History { .. }
                    | SettingSubview::EncryptConfirm { .. }
                    | SettingSubview::UpgradeConfirm { .. }
                    | SettingSubview::Picture { .. }
                    | SettingSubview::Addresses { .. }
                    | SettingSubview::Permissions { .. } => None,
                }
            }
            // The rows of a room's info and of its addresses, and what is done with the
            // highlighted one: they have a guard of their own.
            ManageClick::Row(_)
            | ManageClick::Step(..)
            | ManageClick::Select(_)
            | ManageClick::MemberChat
            | ManageClick::MemberRemove
            | ManageClick::MemberBan
            | ManageClick::MemberUnban
            | ManageClick::MemberRole
            | ManageClick::MemberIgnore
            | ManageClick::KnockAccept
            | ManageClick::KnockDecline
            | ManageClick::KnockBan
            | ManageClick::ChildOpen
            | ManageClick::ChildSuggest
            | ManageClick::ChildRemove
            | ManageClick::AddressRow(_)
            | ManageClick::AddressMakeMain(_)
            | ManageClick::AddressPublishAlt(_)
            | ManageClick::AddressUnpublish(_)
            | ManageClick::AddressDeleteLocal(_) => None,
            // The slots of a form, the actions a power is asked for, and buttons.
            ManageClick::Stage(_)
            | ManageClick::Slot(_)
            | ManageClick::Flip(_)
            | ManageClick::Submit
            | ManageClick::Favourite
            | ManageClick::LowPriority
            | ManageClick::BrowseAddress
            | ManageClick::OpenInfo
            | ManageClick::SettingSlot(_)
            | ManageClick::PermSet(..)
            | ManageClick::AddToSpace
            | ManageClick::RemoveFromSpace
            | ManageClick::AddRoomToSpace => None,
        }
    }

    /// The account's sessions, the buttons for the highlighted one, and all others of that window:
    /// they stand close below the list, and move with its length.
    fn in_sessions(&self, click: DevicesClick) -> Option<u64> {
        let Some(Modal::Sessions(popup)) = &self.app.modal else {
            return None;
        };
        let sessions = self.app.devices.sessions();
        let session = match click {
            DevicesClick::Row(row) => Some(sessions.get(row)?),
            DevicesClick::Rename | DevicesClick::Verify | DevicesClick::SignOut => {
                Some(popup.selected_session(sessions)?)
            }
            DevicesClick::Addresses
            | DevicesClick::Confirm
            | DevicesClick::Cancel
            | DevicesClick::OpenWeb
            | DevicesClick::RecoveryKey
            | DevicesClick::Export
            | DevicesClick::Import
            | DevicesClick::SetUpRecovery
            | DevicesClick::ResetRecoveryKey
            | DevicesClick::CopyKey
            | DevicesClick::SaveKey
            | DevicesClick::KeySaved
            | DevicesClick::Catch
            | DevicesClick::CatchOff
            | DevicesClick::AddDevice
            | DevicesClick::NewCode
            | DevicesClick::CopyAddress => None,
        };
        let session = session.map(|session| &session.device_id);
        self.name("sessions", (discriminant(&click), session))
    }
}
