//! Mouse hit-testing. While drawing, every clickable thing registers its rectangle;
//! mouse events are then resolved against what was actually on screen. When a list changes
//! before the next frame, what was drawn is moved along with it (see `app::drawn`).

use ratatui::layout::{Position, Rect};

use crate::action::{Action, Pane};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Help,
    Settings,
    Theme,
    CancelCompose,
    JumpToNewest,
    Palette,
    OwnProfile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputTarget {
    Login(usize),
    Recovery,
    /// The text setting being typed in the settings: the download folder, or the audio
    /// player.
    DownloadDir,
    EmojiQuery,
    PaletteQuery,
    SearchQuery,
    GlobalSearchQuery,
    NewField(usize),
    InfoEdit(crate::manage::InfoRow),
    InfoFilter,
    VerifyPassword,
    IgnoredFilter,
    ReportReason,
    /// Reason input inside `ReasonConfirmPopup`.
    ReasonConfirm,
    /// Inline ban reason input inside `RoomInfo`.
    BanReason,
    /// A text field of the sessions popup or the key backup popup, by its slot.
    Devices(usize),
    /// Display name input inside `OwnProfilePopup`.
    OwnProfileName,
    /// Avatar file path input inside `OwnProfilePopup`.
    OwnProfileAvatar,
    /// Confirmation input inside `SettingSubview::EncryptConfirm`.
    RoomSettingEncrypt,
    /// Image path input inside `SettingSubview::Picture`.
    RoomSettingAvatar,
    /// Alias input inside `SettingSubview::Addresses`.
    RoomSettingAlias,
    /// Question input inside `PollFormPopup`.
    PollQuestion,
    /// Answer input inside `PollFormPopup`, by 0-based index.
    PollAnswer(usize),
    /// Filter input of the sticker picker.
    StickerFilter,
    /// Filter input of the threads popup.
    ThreadsFilter,
    /// The field of the notification keywords popup.
    Keyword,
    /// The typed time of the reminder form.
    Reminder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitId {
    Pane(Pane),
    /// Index into `App::rooms`.
    Room(usize),
    /// A room in the rooms bar above the chat (index into `App::rooms`).
    BarRoom(usize),
    RoomFilter,
    /// Index into the active room's messages.
    Message(usize),
    /// Message index and reaction index.
    Reaction(usize, usize),
    /// Message index and link index within it.
    Link(usize, usize),
    ComposerText,
    /// Clickable value region of a one-line text input (`rect.x` is column 0 of the viewport).
    Input(InputTarget),
    /// The label of a one-line text input: a tap or click on it focuses the input (and
    /// opens a phone's keyboard) as one on the value does, but leaves its caret alone. Drawn
    /// under [`HitId::Input`], whose rectangle stays the value's alone.
    InputLabel(InputTarget),
    /// Index into the emoji picker's results.
    Emoji(usize),
    /// A row of the settings menu, and the step to change it by (0: just activate).
    Setting(usize, i8),
    Splitter,
    Button(Button),
    /// A clickable hint that performs an action, like the ones in the status line.
    Do(Action),
    /// The dimmed area around an overlay; clicking it steps back or closes the overlay
    /// (ignored on popups where a stray tap must not act).
    Backdrop,
    Overlay,
    /// The `Esc` part of a popup's, find-in-room bar's, or help overlay's footer;
    /// tapping it does what `Esc` does there.
    PopupEscape,
    /// The picture of the message at this index.
    Image(usize),
    /// The play badge / summary line of an audio, voice, or video message.
    PlayMedia(usize),
    /// The button on a message that transcribes or translates it (or stops that,
    /// hides or shows the text): message index and which of the two.
    NoteButton(usize, crate::notes::NoteKind),
    /// The "copy" label on the first line of a code block: message index and the
    /// block's index among that message's code blocks.
    CopyCode(usize, usize),
    /// The thread line under the message at this index.
    Thread(usize),
    /// The quoted-reply row above the message at this index.
    ReplyQuote(usize),
    /// The ✕ of the waiting file at this index in the composer.
    Attachment(usize),
    /// The ▶ / ■ of a waiting voice message at this index in the composer.
    AttachmentPlay(usize),
    /// A row in the command palette (index into its filtered entries).
    Palette(usize),
    /// A result row in the global search popup.
    GlobalSearch(usize),
    /// A row in the composer completion popup (index into `completion.items`).
    Complete(usize),
    /// A row of the context menu.
    Menu(usize),
    /// A row in the key-bindings editor (index into `editor.rows()`).
    KeybindRow(usize),
    /// A button in the key-bindings editor.
    KeybindBtn(crate::keymap::EditorButton),
    /// A row in the ignored-users popup.
    IgnoredRow(usize),
    /// The stop-ignoring button on a row of the ignored-users popup.
    IgnoredUnignore(usize),
    /// Toggle for "Also ignore this user" in the report popup.
    ReportIgnoreToggle,
    /// Send report button in the report popup.
    ReportSubmit,
    /// A match in the user directory dropdown inside the direct-chat / invite popup.
    UserSearchRow(usize),
    /// Info action button on a highlighted user directory search row.
    UserSearchInfo(usize),
    /// Clicking a message sender header in the timeline opens User Info.
    Sender(usize),
    /// Selectable row inside `UserInfoPopup`.
    UserInfoRow(usize),
    /// Copy user ID button inside `UserInfoPopup`.
    UserInfoCopy,
    /// Confirm button (`true`) or Cancel (`false`) inside `UserInfoPopup` inline confirm? Or inline Ban submit.
    UserInfoBanSubmit,
    /// Inline role option inside `UserInfoPopup`.
    UserInfoRoleOption(usize),
    /// Focusable slot/button inside `OwnProfilePopup`.
    OwnProfileSlot(usize),
    /// Clickable row in the Pinned messages popup (jump to message).
    PinnedRow(usize),
    /// Unpin action button on a row in the Pinned messages popup.
    PinnedUnpin(usize),
    /// Submit (`true`) or Cancel (`false`) button inside `ReasonConfirmPopup`.
    ReasonConfirmBtn(bool),
    /// Clickable "Open ->" affordance on a forward-success toast.
    Toast,
    /// Clickable truncated toast text on the phone status line (opens full text popup).
    ToastDetails,
    /// Clickable poll answer row in the timeline (message index, answer index).
    PollAnswer(usize, usize),
    /// Focusable/clickable slot inside `PollFormPopup`.
    PollFormSlot(usize),
    /// Remove-answer button (`×`) on an answer row in `PollFormPopup`.
    PollFormRemove(usize),
    /// Stepper `-1`/`+1` on max selections in `PollFormPopup`.
    PollFormMaxStep(i8),
    /// Answer row inside `PollVotePopup`.
    PollVoteAnswer(usize),
    /// Submit (`true`) or Cancel (`false`) button inside `PollVotePopup`.
    PollVoteBtn(bool),
    /// A row of the sticker picker (index into its filtered list); clicking sends it.
    StickerRow(usize),
    /// "Use this pack in all rooms" toggle in the sticker picker.
    StickerPackGlobal,
    /// "all rooms" toggle pill on a custom pack header in the emoji picker (section index).
    EmojiPackGlobal(usize),
    /// A category tab on the emoji picker's category bar (index into `EmojiCategory::ALL`).
    EmojiCategory(usize),
    /// A slot in the floating Quick-React Pill (index into `slots`).
    QuickReact(usize),
    /// The `+` button in the floating Quick-React Pill (morphs into full emoji picker).
    QuickReactMore,
    /// "View source" / "Back to details" in the message details popup.
    DetailsFlip,
    /// "Copy event ID" / "Copy JSON" in the message details popup.
    DetailsCopy,
    /// "Copy as text" in the doctor's popup.
    DoctorCopy,
    /// `Last run crashed [ View ]` pill in the status line (`Action::ShowCrashNote`).
    CrashNoteView,
    /// `[ Copy ]` button inside `Modal::CrashNote`.
    CrashNoteCopy,
    /// `[ Hide ]` button inside `Modal::CrashNote` (hides status pill for this session).
    CrashNoteHide,
    /// `[ Clear ]` button inside `Modal::CrashNote`.
    CrashNoteClear,
    /// "Paste text" button in a browser modal (e.g. Recovery key): issues
    /// `OsRequest::ReadClipboard` inside the tap gesture.
    PasteText,
    /// A thread in the threads popup (index into what it shows); clicking opens it.
    ThreadRow(usize),
    /// The row after the threads in the threads popup that loads more of them.
    ThreadsMore,
    /// The "only mine" switch of the threads popup.
    ThreadsMine,
    /// An entry of the gallery (index into its list); clicking opens it.
    GalleryRow(usize),
    /// The gallery's last row: goes on with the walk back where it stopped.
    GalleryMore,
    /// A side of the picture viewer (opened from a message or the gallery): the next
    /// picture (or video in the gallery) towards older ones (`true`, left `‹`) or newer
    /// ones (`false`, right `›`).
    ViewerStep(bool),
    /// "Play" under a video's still picture in the viewer.
    ViewerPlay,
    /// A row of the "how far back" list or a button in the popup of an archive or of
    /// catching up (see `app::collect`).
    Collect(u8),
    /// A row of the notification keywords popup.
    KeywordRow(usize),
    /// The remove mark on a row of the notification keywords popup.
    KeywordRemove(usize),
    /// An entry of the saved messages popup; clicking goes to the message.
    SavedRow(usize),
    /// The "remind" mark on an entry of the saved messages popup.
    SavedRemind(usize),
    /// The "remove" mark on an entry of the saved messages popup.
    SavedRemove(usize),
    /// The space between the marks of an entry: a click that missed a mark must not
    /// go to the message instead.
    SavedGap,
    /// A row of the reminder form: a fixed choice, the typed time, or "no reminder".
    ReminderChoice(usize),
    /// "n reminders due" in the status line.
    ReminderDue,
    /// Unread mentions indicator (`@N` / `@N in M rooms`) on the browser bottom bar.
    StatusMentions,
    /// Active audio/voice playback indicator on the browser bottom bar.
    StatusPlayback,
    /// Clickable playback speed pill (`1×` / `1.25×` / `1.5×` / `2×`) on the audio bar.
    AudioSpeed,
    /// The time of the recording that runs, in the bottom line: a click ends it and keeps it.
    StatusRecording,
    /// Active file/media upload progress indicator on the browser bottom bar.
    StatusUpload,
    /// " Reload " pill on the browser's status-line offer: an update's
    /// (`UpdateBanner::Offer`) or the sync's (`UpdateBanner::SyncReload`).
    UpdateReload,
    /// " Restart " pill on the fail-visible status line when the Matrix worker stopped
    /// after exhausting its automatic restart budget.
    WorkerRestart,
    /// A key on the phone grid key bar (`☰`, `Esc`, `Tab`, `Ctrl`, `Alt`, `↵`, arrows, `Paste`).
    KeyBar(crate::keybar::BarKey),
    /// The phone Send block beside the message box (`➤`).
    ComposerSend,
}

impl HitId {
    /// The position of the message this is a part of, among those of the open conversation.
    fn message_mut(&mut self) -> Option<&mut usize> {
        match self {
            HitId::Message(at)
            | HitId::Reaction(at, _)
            | HitId::Link(at, _)
            | HitId::Image(at)
            | HitId::PlayMedia(at)
            | HitId::PollAnswer(at, _)
            | HitId::Thread(at)
            | HitId::CopyCode(at, _)
            | HitId::ReplyQuote(at)
            | HitId::Sender(at)
            | HitId::NoteButton(at, _) => Some(at),
            HitId::Room(_)
            | HitId::BarRoom(_)
            | HitId::Pane(_)
            | HitId::RoomFilter
            | HitId::ComposerText
            | HitId::Input(_)
            | HitId::InputLabel(_)
            | HitId::Emoji(_)
            | HitId::Setting(..)
            | HitId::Splitter
            | HitId::Button(_)
            | HitId::Do(_)
            | HitId::Backdrop
            | HitId::Overlay
            | HitId::PopupEscape
            | HitId::Attachment(_)
            | HitId::AttachmentPlay(_)
            | HitId::Palette(_)
            | HitId::GlobalSearch(_)
            | HitId::Complete(_)
            | HitId::Menu(_)
            | HitId::KeybindRow(_)
            | HitId::KeybindBtn(_)
            | HitId::IgnoredRow(_)
            | HitId::IgnoredUnignore(_)
            | HitId::ReportIgnoreToggle
            | HitId::ReportSubmit
            | HitId::UserSearchRow(_)
            | HitId::UserSearchInfo(_)
            | HitId::UserInfoRow(_)
            | HitId::UserInfoCopy
            | HitId::UserInfoBanSubmit
            | HitId::UserInfoRoleOption(_)
            | HitId::OwnProfileSlot(_)
            | HitId::PinnedRow(_)
            | HitId::PinnedUnpin(_)
            | HitId::ReasonConfirmBtn(_)
            | HitId::Toast
            | HitId::ToastDetails
            | HitId::PollFormSlot(_)
            | HitId::PollFormRemove(_)
            | HitId::PollFormMaxStep(_)
            | HitId::PollVoteAnswer(_)
            | HitId::PollVoteBtn(_)
            | HitId::StickerRow(_)
            | HitId::StickerPackGlobal
            | HitId::EmojiPackGlobal(_)
            | HitId::EmojiCategory(_)
            | HitId::QuickReact(_)
            | HitId::QuickReactMore
            | HitId::DetailsFlip
            | HitId::DetailsCopy
            | HitId::DoctorCopy
            | HitId::CrashNoteView
            | HitId::CrashNoteCopy
            | HitId::CrashNoteHide
            | HitId::CrashNoteClear
            | HitId::PasteText
            | HitId::ThreadRow(_)
            | HitId::ThreadsMore
            | HitId::ThreadsMine
            | HitId::GalleryRow(_)
            | HitId::GalleryMore
            | HitId::ViewerStep(_)
            | HitId::ViewerPlay
            | HitId::Collect(_)
            | HitId::KeywordRow(_)
            | HitId::KeywordRemove(_)
            | HitId::SavedRow(_)
            | HitId::SavedRemind(_)
            | HitId::SavedRemove(_)
            | HitId::SavedGap
            | HitId::ReminderChoice(_)
            | HitId::ReminderDue
            | HitId::StatusMentions
            | HitId::StatusPlayback
            | HitId::AudioSpeed
            | HitId::StatusRecording
            | HitId::StatusUpload
            | HitId::UpdateReload
            | HitId::WorkerRestart
            | HitId::KeyBar(_)
            | HitId::ComposerSend => None,
        }
    }

    /// The position of the room this stands for, among the app's rooms.
    fn room_mut(&mut self) -> Option<&mut usize> {
        if let HitId::Room(at) | HitId::BarRoom(at) = self {
            Some(at)
        } else {
            None
        }
    }

    /// The position of the message this is a part of, if it is one.
    pub(crate) fn message(mut self) -> Option<usize> {
        self.message_mut().copied()
    }

    /// The same part of the message at `to`, if this is a part of a message.
    pub(crate) fn on_message(mut self, to: usize) -> Self {
        if let Some(at) = self.message_mut() {
            *at = to;
        }
        self
    }
}

#[derive(Debug, Default)]
pub struct HitMap {
    entries: Vec<(Rect, HitId)>,
}

impl HitMap {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Later registrations lie on top of earlier ones.
    pub fn add(&mut self, rect: Rect, id: HitId) {
        if rect.width > 0 && rect.height > 0 {
            self.entries.push((rect, id));
        }
    }

    pub fn at(&self, column: u16, row: u16) -> Option<HitId> {
        self.at_rect(column, row).map(|(_, id)| id)
    }

    pub fn at_rect(&self, column: u16, row: u16) -> Option<(Rect, HitId)> {
        let position = Position::new(column, row);
        self.entries
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(position))
            .copied()
    }

    /// Where something was drawn in the last frame: the smallest rectangle around
    /// everything registered for it (a message is registered row by row).
    pub fn rect_of(&self, id: HitId) -> Option<Rect> {
        self.entries
            .iter()
            .filter(|(_, entry)| *entry == id)
            .map(|(rect, _)| *rect)
            .reduce(|all, rect| all.union(rect))
    }

    /// Whether nothing of `rect`, one row high, is under a window that is open: around the window
    /// its backdrop is what a click finds.
    pub fn is_beside_windows(&self, rect: Rect) -> bool {
        rect.columns()
            .all(|cell| self.at(cell.x, cell.y) == Some(HitId::Backdrop))
    }

    /// The topmost (last-registered) rectangle for `id`, useful when nested popups
    /// register the same hit kind twice in one frame.
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn last_rect_of(&self, id: HitId) -> Option<Rect> {
        self.entries
            .iter()
            .rev()
            .find(|(_, entry)| *entry == id)
            .map(|(rect, _)| *rect)
    }

    /// Every registered `(rect, id)` pair in draw order (later entries sit on top).
    pub(crate) fn entries(&self) -> &[(Rect, HitId)] {
        &self.entries
    }

    /// The positions of the messages that something was drawn for, each once.
    pub(crate) fn messages(&self) -> Vec<usize> {
        self.positions(HitId::message_mut)
    }

    /// The positions of the rooms that something was drawn for, each once.
    pub(crate) fn rooms(&self) -> Vec<usize> {
        self.positions(HitId::room_mut)
    }

    /// What was drawn for the message at the first position of a pair stands for the one at the
    /// second from now on; without one it is taken out. The pairs are in the order of their first
    /// positions, as [`HitMap::messages`] gives them.
    pub(crate) fn move_messages(&mut self, moved: &[(usize, Option<usize>)]) {
        self.move_positions(moved, HitId::message_mut);
    }

    /// As [`HitMap::move_messages`], for the rooms.
    pub(crate) fn move_rooms(&mut self, moved: &[(usize, Option<usize>)]) {
        self.move_positions(moved, HitId::room_mut);
    }

    fn positions(&self, of: fn(&mut HitId) -> Option<&mut usize>) -> Vec<usize> {
        let mut all: Vec<usize> = self
            .entries
            .iter()
            .filter_map(|&(_, mut id)| of(&mut id).copied())
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    fn move_positions(
        &mut self,
        moved: &[(usize, Option<usize>)],
        of: fn(&mut HitId) -> Option<&mut usize>,
    ) {
        if moved.is_empty() {
            return;
        }
        self.entries.retain_mut(|(_, id)| {
            let Some(at) = of(id) else {
                return true;
            };
            let Ok(found) = moved.binary_search_by_key(at, |&(from, _)| from) else {
                return true;
            };
            if let Some(to) = moved[found].1 {
                *at = to;
            }
            moved[found].1.is_some()
        });
    }

    /// The message whose part is on top at this place, by its position, and that part. (The pill with
    /// the speed of a sound is one: it lies on the row of the message that sounds.)
    pub(crate) fn message_at(&self, column: u16, row: u16) -> Option<(usize, HitId)> {
        let position = Position::new(column, row);
        let here = |(rect, _): &&(Rect, HitId)| rect.contains(position);
        let mut here = self.entries.iter().rev().filter(here).map(|(_, id)| *id);
        let top = here.next()?;
        let of = if top == HitId::AudioSpeed {
            here.next()?
        } else {
            top
        };
        Some((of.message()?, top))
    }

    /// Whether the pill with the speed was drawn on the message at this position.
    pub(crate) fn has_speed(&self, message: usize) -> bool {
        let speed = |(rect, id): &(Rect, HitId)| {
            *id == HitId::AudioSpeed
                && (self.message_at(rect.x, rect.y)).is_some_and(|(of, _)| of == message)
        };
        self.entries.iter().any(speed)
    }

    /// What the clickable things at this place lie on: a pane, a window or a list, or the dimmed
    /// ground around a window.
    pub(crate) fn ground_at(&self, column: u16, row: u16) -> Option<HitId> {
        let position = Position::new(column, row);
        let ground = |id| matches!(id, HitId::Pane(_) | HitId::Overlay | HitId::Backdrop);
        let mut below = self.entries.iter().rev();
        let found = below.find(|(rect, id)| rect.contains(position) && ground(*id))?;
        Some(found.1)
    }

    /// The pane under the pointer, looking through whatever lies on top of it.
    pub fn pane_at(&self, column: u16, row: u16) -> Option<Pane> {
        let position = Position::new(column, row);
        self.entries.iter().rev().find_map(|(rect, id)| {
            if let HitId::Pane(pane) = id
                && rect.contains(position)
            {
                Some(*pane)
            } else {
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topmost_wins_and_empty_rects_are_ignored() {
        let mut map = HitMap::default();
        map.add(Rect::new(0, 0, 10, 10), HitId::Pane(Pane::Timeline));
        map.add(Rect::new(2, 2, 3, 1), HitId::Message(4));
        map.add(Rect::new(0, 0, 0, 5), HitId::Splitter);
        assert_eq!(map.at(3, 2), Some(HitId::Message(4)));
        assert_eq!(map.at(5, 2), Some(HitId::Pane(Pane::Timeline)));
        assert_eq!(map.at(0, 0), Some(HitId::Pane(Pane::Timeline)));
        assert_eq!(map.at(10, 10), None);
        assert_eq!(map.pane_at(3, 2), Some(Pane::Timeline));
        assert_eq!(map.rect_of(HitId::Message(4)), Some(Rect::new(2, 2, 3, 1)));
        map.add(Rect::new(2, 3, 5, 1), HitId::Message(4));
        assert_eq!(map.rect_of(HitId::Message(4)), Some(Rect::new(2, 2, 5, 2)));
        assert_eq!(map.rect_of(HitId::Message(5)), None);
        map.clear();
        assert_eq!(map.at(3, 2), None);
    }

    #[test]
    fn a_place_that_a_window_covers_in_part_is_not_beside_it() {
        let pill = Rect::new(23, 8, 9, 1);
        let screen = Rect::new(0, 0, 80, 10);
        let beside = |windows: &[Rect]| {
            let mut map = HitMap::default();
            map.add(pill, HitId::WorkerRestart);
            for window in windows {
                map.add(screen, HitId::Backdrop);
                map.add(*window, HitId::Overlay);
            }
            map.is_beside_windows(pill)
        };
        assert!(!beside(&[]), "no window is open");
        assert!(beside(&[Rect::new(32, 0, 40, 9)]));
        assert!(beside(&[Rect::new(23, 0, 40, 8)]));
        // Its left end is free, its right end, neither.
        assert!(!beside(&[Rect::new(24, 0, 40, 9)]));
        assert!(!beside(&[Rect::new(31, 0, 40, 9)]));
        assert!(!beside(&[Rect::new(0, 0, 25, 9)]));
        assert!(!beside(&[Rect::new(10, 0, 60, 9)]));
    }

    #[test]
    fn places_move_with_their_messages_and_rooms() {
        let mut map = HitMap::default();
        let ids = [
            HitId::Pane(Pane::Timeline),
            HitId::Message(1),
            HitId::Reaction(1, 5),
            HitId::Message(2),
            HitId::Image(3),
            HitId::Room(1),
            HitId::BarRoom(2),
            HitId::Emoji(1),
        ];
        for (row, id) in (0..).zip(ids) {
            map.add(Rect::new(0, row, 9, 1), id);
        }
        assert_eq!((map.messages(), map.rooms()), (vec![1, 2, 3], vec![1, 2]));
        // Two that change places are not mixed up, and one that is gone is taken out.
        map.move_messages(&[(1, Some(2)), (2, Some(1)), (3, None)]);
        map.move_rooms(&[(1, None), (2, Some(7))]);
        let now: Vec<_> = (0..8).map(|row| map.at(0, row)).collect();
        let want = [
            Some(HitId::Pane(Pane::Timeline)),
            Some(HitId::Message(2)),
            Some(HitId::Reaction(2, 5)),
            Some(HitId::Message(1)),
            None,
            None,
            Some(HitId::BarRoom(7)),
            Some(HitId::Emoji(1)),
        ];
        assert_eq!(now, want);
    }
}
