//! State of the popups that take over input: login, recovery key, emoji picker.

use std::borrow::Cow;

use emojis::Emoji;

use crate::action::Action;
use crate::emoji;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Context, Keymap};
use crate::lineedit::LineEdit;
use crate::lists::{Move, Place};
use crate::matrix::{CustomEmoji, EmoteCatalog, Hold, ReauthKind, ReauthTarget, StickerItem};
use crate::qr_login::QrLogin;
use crate::rowguard::RowGuard;
use crate::time::Instant;
use crate::verify::GUARD;

#[derive(Clone, PartialEq, Eq)]
pub struct ReauthInfo {
    pub user_id: String,
    pub device_id: String,
    pub kind: ReauthKind,
}

/// Hand-written: whose account and which device stay out of logs.
impl std::fmt::Debug for ReauthInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReauthInfo")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct LoginForm {
    pub homeserver: LineEdit,
    pub username: LineEdit,
    pub password: LineEdit,
    /// 0–2 are the text fields, 3 to 5 the three login buttons, 6 "Log out" (on the
    /// re-authenticate form only), 7 "Try again" (after a start that could not open the
    /// saved session only).
    pub focus: usize,
    /// A progress message while a login is running; input is locked meanwhile.
    pub busy: Option<String>,
    pub error: Option<String>,
    /// Whether `error` came from a login/restore/logout attempt (cleared on edit),
    /// rather than from why login is needed or why the profile is blocked.
    pub error_from_attempt: bool,
    /// Non-error informational notice shown when entering re-authenticate mode.
    pub note: Option<String>,
    /// Shown during a browser login, in case the browser did not open by itself.
    pub browser_url: Option<String>,
    /// The login by a QR code, from its start until the user has seen how it ended: the
    /// form shows only that, and is `busy` all the while (nothing else of it works).
    pub code: Option<Box<QrLogin>>,
    /// There is no login by a QR code here (the browser app).
    pub no_code: bool,
    /// The re-authenticate form shows the offer to log out (what it loses): while the
    /// focus is on "Log out", or after Esc. Pressing the button then logs out.
    pub logout_offered: bool,
    /// Why there is no login by the browser here (the browser's, on a page on plain
    /// http elsewhere than this machine); None where there is one.
    pub no_browser: Option<&'static str>,
    /// Present after a soft logout: homeserver and user are fixed so logging in again
    /// preserves the device and local encrypted store.
    pub reauth: Option<ReauthInfo>,
    /// After a start that could not open the saved session: why. "Try again" comes
    /// first; a login makes a new device (and none is offered for [`Hold::Newer`]).
    pub blocked: Option<Hold>,
}

impl Default for LoginForm {
    fn default() -> Self {
        Self {
            homeserver: LineEdit::new(),
            username: LineEdit::new(),
            password: LineEdit::secret(),
            focus: 0,
            busy: None,
            error: None,
            error_from_attempt: false,
            note: None,
            browser_url: None,
            code: None,
            no_code: false,
            logout_offered: false,
            no_browser: None,
            reauth: None,
            blocked: None,
        }
    }
}

impl LoginForm {
    pub const FIELDS: usize = 3;
    pub const PASSWORD_BUTTON: usize = 3;
    pub const BROWSER_BUTTON: usize = 4;
    pub const CODE_BUTTON: usize = 5;
    pub const LOGOUT_BUTTON: usize = 6;
    pub const TRY_AGAIN_BUTTON: usize = 7;
    const SLOTS: usize = 8;

    /// What a login by a QR code is called while it goes on.
    const BY_CODE: &str = "Logging in with a QR code…";

    /// What the form says under why a start could not open the saved session.
    pub const BLOCKED_NOTE: &str = "Try again once that is mended. Logging in instead \
         makes this a new device: the old store is set aside with its keys, not deleted.";
    /// The same, when a newer matrix-rat wrote the saved session: no login is offered.
    pub const NEWER_NOTE: &str = "Start a matrix-rat that is at least as new as the one \
         that last used this profile. This one changes nothing here.";

    /// What the form says while "Log out" is offered: what it loses.
    pub const LOGOUT_OFFER: &str = "Log out here? It deletes this device's keys and the \
         messages kept here; messages you cannot decrypt elsewhere stay unreadable unless \
         your keys are backed up. The device stays listed on your account.";

    pub fn new(error: Option<String>) -> Self {
        Self {
            homeserver: LineEdit::from("matrix.org"),
            error,
            ..Self::default()
        }
    }

    /// After a start that could not open the saved session (`reason` says why): "Try
    /// again" has the focus.
    pub fn blocked(hold: Hold, reason: String) -> Self {
        let note = if hold == Hold::Newer {
            Self::NEWER_NOTE
        } else {
            Self::BLOCKED_NOTE
        };
        Self {
            homeserver: LineEdit::from("matrix.org"),
            focus: Self::TRY_AGAIN_BUTTON,
            error: Some(reason),
            note: Some(note.to_owned()),
            blocked: Some(hold),
            ..Self::default()
        }
    }

    /// Whether the form offers "Try again".
    pub fn can_try_again(&self) -> bool {
        self.blocked.is_some()
    }

    /// What the form says while the saved session is opened again ("Try again").
    pub const TRYING_AGAIN: &str = "Trying again…";

    /// Whether the saved session is being opened again: that cannot be stopped, and
    /// what comes of it replaces the form.
    pub fn retrying(&self) -> bool {
        self.busy.as_deref() == Some(Self::TRYING_AGAIN)
    }

    /// What the form says when Esc came too late ([`Self::too_late_to_stop`]).
    const TOO_LATE: &str = "This login cannot be stopped any more; it is over in a moment.";

    /// Records an error produced by an explicit attempt (cleared once the user edits a field).
    pub fn set_attempt_error(&mut self, error: String) {
        self.error = Some(error);
        self.error_from_attempt = true;
    }

    /// Clears any displayed error and its attempt flag.
    pub fn clear_error(&mut self) {
        self.error = None;
        self.error_from_attempt = false;
    }

    /// Clears the displayed error only when it came from a previous attempt, preserving
    /// `NeedLogin` and `blocked` explanations while the user types.
    pub fn clear_attempt_error(&mut self) {
        if self.error_from_attempt {
            self.clear_error();
        }
    }

    /// The login the user stopped had begun to be saved, or failed and is being logged out
    /// again, and is finished (the form is under way again: Esc had given it back).
    pub fn stopped_too_late(&mut self) {
        self.code = None;
        self.browser_url = None;
        self.clear_error();
        self.logout_offered = false;
        self.busy = Some(Self::TOO_LATE.to_owned());
    }

    /// Whether the login under way was stopped too late: what comes of it is waited for.
    pub fn too_late_to_stop(&self) -> bool {
        self.busy.as_deref() == Some(Self::TOO_LATE)
    }

    /// Whether what is under way cannot be stopped: Esc does nothing.
    pub fn cannot_stop(&self) -> bool {
        self.retrying() || self.too_late_to_stop()
    }

    /// Whether the homeserver, as typed or as the session that is logged in again was
    /// saved with it, is one on plain http that is not this machine: what goes there can
    /// be read, and changed, on the way. (Without `http://` before it, an address is asked
    /// for by https.)
    pub fn plain_http(&self) -> bool {
        self.offers_login()
            && url::Url::parse(self.homeserver.as_str().trim())
                .is_ok_and(|url| url.scheme() == "http" && !crate::matrix::https_or_loopback(&url))
    }

    /// Whether the form offers a login at all: not on a profile a newer matrix-rat wrote.
    pub fn offers_login(&self) -> bool {
        self.blocked != Some(Hold::Newer)
    }

    pub fn reauth(target: ReauthTarget, note: String) -> Self {
        let focus = match target.kind {
            ReauthKind::Password => 2,
            ReauthKind::Browser => Self::BROWSER_BUTTON,
        };
        Self {
            homeserver: LineEdit::from(target.homeserver),
            username: LineEdit::from(target.user_id.clone()),
            password: LineEdit::secret(),
            focus,
            busy: None,
            error: None,
            error_from_attempt: false,
            note: Some(note),
            browser_url: None,
            code: None,
            no_code: false,
            logout_offered: false,
            no_browser: None,
            reauth: Some(ReauthInfo {
                user_id: target.user_id,
                device_id: target.device_id,
                kind: target.kind,
            }),
            blocked: None,
        }
    }

    /// The form without its login by the browser where none can be offered (see
    /// `App::set_browser_login_offered`). Only the login screen says why: a login again
    /// by the browser keeps its button (it has no other, and the login's error then says
    /// why it cannot be done here), and one by password never shows one.
    pub fn browser_login(mut self, offered: bool) -> Self {
        if !offered && self.reauth.is_none() {
            self.no_browser = Some(Self::NO_BROWSER);
            if self.focus == Self::BROWSER_BUTTON {
                self.focus = Self::PASSWORD_BUTTON;
            }
        }
        self
    }

    const NO_BROWSER: &str = "A login by the browser needs this page on https (or on \
         localhost); log in with a password here.";

    pub fn is_reauth(&self) -> bool {
        self.reauth.is_some()
    }

    /// The form with the login by a QR code only where there is one.
    pub fn code_login(mut self, offered: bool) -> Self {
        self.no_code = !offered;
        if !self.can_focus(self.focus) {
            self.focus = Self::PASSWORD_BUTTON;
        }
        self
    }

    /// The login by a QR code makes a new device: it is not a way to log in again.
    pub fn allows_code(&self) -> bool {
        !self.no_code && self.offers_login() && !self.is_reauth()
    }

    /// Shows the login by a code in place of the form.
    pub fn show_code(&mut self, login: QrLogin) {
        self.clear_error();
        self.browser_url = None;
        self.logout_offered = false;
        self.busy = Some(Self::BY_CODE.to_owned());
        self.code = Some(Box::new(login));
    }

    /// Back to the form.
    pub fn leave_code(&mut self) {
        self.busy = None;
        self.code = None;
    }

    pub fn allows_password(&self) -> bool {
        self.offers_login()
            && matches!(
                &self.reauth,
                None | Some(ReauthInfo {
                    kind: ReauthKind::Password,
                    ..
                })
            )
    }

    pub fn allows_browser(&self) -> bool {
        self.no_browser.is_none()
            && self.offers_login()
            && matches!(
                &self.reauth,
                None | Some(ReauthInfo {
                    kind: ReauthKind::Browser,
                    ..
                })
            )
    }

    pub fn can_focus(&self, slot: usize) -> bool {
        if slot == Self::TRY_AGAIN_BUTTON {
            return self.can_try_again();
        }
        if !self.offers_login() {
            return false;
        }
        match &self.reauth {
            None => {
                slot < Self::LOGOUT_BUTTON
                    && (slot != Self::BROWSER_BUTTON || self.no_browser.is_none())
                    && (slot != Self::CODE_BUTTON || self.allows_code())
            }
            Some(info) => {
                slot == Self::LOGOUT_BUTTON
                    || match info.kind {
                        ReauthKind::Password => slot == 2 || slot == Self::PASSWORD_BUTTON,
                        ReauthKind::Browser => slot == Self::BROWSER_BUTTON,
                    }
            }
        }
    }

    pub fn focus_slot(&mut self, slot: usize) {
        if self.can_focus(slot) && slot != self.focus {
            self.move_focus(slot);
        }
    }

    /// The focus on `slot`: the offer to log out shows while it is on "Log out", and
    /// goes when it leaves.
    fn move_focus(&mut self, slot: usize) {
        self.focus = slot;
        self.logout_offered = slot == Self::LOGOUT_BUTTON;
    }

    /// "Log out" pressed on the re-authenticate form (Enter on it, or a tap or a click):
    /// with its offer shown (the focus moved onto it, or Esc showed it), that is the
    /// confirmation; otherwise the offer shows first, with the focus on the button.
    pub fn ask_logout(&mut self) -> bool {
        if !self.is_reauth() {
            return false;
        }
        if self.logout_offered {
            return true;
        }
        self.move_focus(Self::LOGOUT_BUTTON);
        false
    }

    /// Esc on an idle re-authenticate form: shows the offer to log out (what it loses),
    /// or takes it back. The focus stays: confirming is an act of its own (Tab to "Log
    /// out" and Enter, or a tap on it), never Enter right after Esc.
    pub fn escape(&mut self) {
        if self.is_reauth() {
            self.logout_offered = !self.logout_offered;
        }
    }

    pub fn field_mut(&mut self) -> Option<&mut LineEdit> {
        if !self.can_focus(self.focus) {
            return None;
        }
        match self.focus {
            0 => Some(&mut self.homeserver),
            1 => Some(&mut self.username),
            2 => Some(&mut self.password),
            _ => None,
        }
    }

    pub fn field_at_mut(&mut self, slot: usize) -> Option<&mut LineEdit> {
        if !self.can_focus(slot) {
            return None;
        }
        match slot {
            0 => Some(&mut self.homeserver),
            1 => Some(&mut self.username),
            2 => Some(&mut self.password),
            _ => None,
        }
    }

    /// [`Self::field_at_mut`], to read.
    pub fn field_at(&self, slot: usize) -> Option<&LineEdit> {
        if !self.can_focus(slot) {
            return None;
        }
        match slot {
            0 => Some(&self.homeserver),
            1 => Some(&self.username),
            2 => Some(&self.password),
            _ => None,
        }
    }

    pub fn next(&mut self) {
        let mut slot = self.focus;
        for _ in 0..Self::SLOTS {
            slot = (slot + 1) % Self::SLOTS;
            if self.can_focus(slot) {
                break;
            }
        }
        self.move_focus(slot);
    }

    pub fn previous(&mut self) {
        let mut slot = self.focus;
        for _ in 0..Self::SLOTS {
            slot = (slot + Self::SLOTS - 1) % Self::SLOTS;
            if self.can_focus(slot) {
                break;
            }
        }
        self.move_focus(slot);
    }
}

#[derive(Clone)]
pub struct RecoveryForm {
    pub key: LineEdit,
    pub busy: bool,
    pub error: Option<String>,
    /// Unlock (Enter or the button) counts from this moment on. Set when the popup
    /// opened by itself: an Enter meant for what was there before must not send what
    /// was typed as a key.
    pub armed_at: Option<crate::time::Instant>,
}

impl Default for RecoveryForm {
    fn default() -> Self {
        Self {
            key: LineEdit::secret(),
            busy: false,
            error: None,
            armed_at: None,
        }
    }
}

impl RecoveryForm {
    /// The popup that opens by itself when this device needs the key: Unlock counts
    /// only after [`crate::verify::GUARD`], as on the set-up offer.
    pub fn prompted() -> Self {
        Self {
            armed_at: Some(crate::time::Instant::now() + crate::verify::GUARD),
            ..Self::default()
        }
    }

    /// Unlock counts (the guard time is over, or there was none).
    pub fn armed(&self) -> bool {
        self.armed_at
            .is_none_or(|at| crate::time::Instant::now() >= at)
    }
}

// Hand-written so the password and the recovery key can never end up in a log.
impl std::fmt::Debug for LoginForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginForm")
            .field("homeserver", &self.homeserver)
            .field("username", &self.username)
            .field("focus", &self.focus)
            .field("busy", &self.busy)
            .field("code", &self.code)
            .field("reauth", &self.reauth.as_ref().map(|r| r.kind))
            .field("blocked", &self.blocked)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RecoveryForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryForm")
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

/// Columns an emoji takes in the picker: two for the glyph, one of spacing.
pub const EMOJI_CELL: u16 = 3;
/// Columns an emoji takes on touch screens: wider tap target with horizontal padding.
pub const EMOJI_CELL_TOUCH: u16 = 5;
/// Rows an emoji cell takes on touch screens: taller tap target.
pub const EMOJI_ROW_HEIGHT_TOUCH: u16 = 2;
/// Columns a custom emoji takes in the picker on non-Kitty terminals: its name, by which
/// it is known in every terminal.
pub const CUSTOM_CELL: u16 = 14;
/// Columns a custom emoji takes on touch screens.
pub const CUSTOM_CELL_TOUCH: u16 = 16;

/// One result of the emoji picker.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Unicode(&'static Emoji),
    /// Index into [`EmojiPicker::custom`].
    Custom(usize),
}

/// Outside tests: which emoji was picked stays out of logs, like a reaction's key.
#[cfg(not(test))]
impl std::fmt::Debug for Pick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unicode(_) => f.write_str("Pick::Unicode"),
            Self::Custom(index) => write!(f, "Pick::Custom({index})"),
        }
    }
}

/// A result of the emoji picker as what it is rather than where it is among the
/// results, which change when packs arrive.
#[derive(Clone, PartialEq, Eq)]
enum Chosen {
    Unicode(&'static Emoji),
    Custom { shortcode: String, url: String },
}

/// Stable `m.room.image_pack` target for a custom pack section header's `[● all rooms]` toggle.
#[derive(Clone, PartialEq, Eq)]
pub struct EmojiPackTarget {
    pub room_id: String,
    pub state_key: String,
    pub is_enabled_globally: bool,
}

/// Hand-written: room ids and state keys stay out of logs.
impl std::fmt::Debug for EmojiPackTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmojiPackTarget")
            .field("is_enabled_globally", &self.is_enabled_globally)
            .finish_non_exhaustive()
    }
}

/// One titled section inside the emoji picker's continuous list.
#[derive(Clone, PartialEq, Eq)]
pub struct EmojiSection {
    pub category: emoji::EmojiCategory,
    /// Uppercase display header (e.g. `"RECENT"`, `"BLOBS"`, `"SMILEYS & EMOTION"`).
    pub title: String,
    /// Range into [`EmojiPicker::results`].
    pub range: std::ops::Range<usize>,
    /// `true` when items belong to a custom pack subsection.
    pub is_custom_pack: bool,
    /// Stable `m.room.image_pack` toggle target attached directly to this pack's header.
    pub pack_target: Option<EmojiPackTarget>,
}

/// Hand-written: custom pack names, room ids, and state keys stay out of logs.
impl std::fmt::Debug for EmojiSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmojiSection")
            .field("category", &self.category)
            .field("range", &self.range)
            .field("is_custom_pack", &self.is_custom_pack)
            .field("has_pack_target", &self.pack_target.is_some())
            .finish_non_exhaustive()
    }
}

/// One visual row inside the emoji picker grid (either a section header or a row of items).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridRowKind {
    /// Section header row indexing into [`EmojiPicker::sections`].
    Header(usize),
    /// Item row covering `start..end` inside [`EmojiPicker::results`].
    Items {
        start: usize,
        end: usize,
        cell: u16,
        section: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridRow {
    pub kind: GridRowKind,
    /// Terminal rows tall (1 for headers and desktop items; 2 for touch items).
    pub height: u16,
}

/// Floating standalone Quick-React Pill (`r` / `Action::React`).
/// Opens near the targeted message without dimming the chat, supports `1`–`7`, arrow/Tab
/// selection + `Enter`, and morphs directly into [`EmojiPicker`] on `+`, `Space`, or any
/// typed letter / `:`.
#[derive(Clone)]
pub struct QuickReactPopup {
    /// Identity of the targeted message (same follow lifecycle as `Menu`'s target).
    pub target: crate::menu::MessageRef,
    /// Skin-tone-applied quick-reaction slots (default 7).
    pub slots: Vec<&'static Emoji>,
    /// Selected index: `0..slots.len()` are emoji slots, `slots.len()` is `+`.
    pub selected: usize,
    /// Screen anchor near the targeted message.
    pub anchor: crate::menu::Anchor,
}

/// Hand-written: message ids, room ids, thread ids and emoji glyphs stay out of logs.
impl std::fmt::Debug for QuickReactPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuickReactPopup")
            .field("slot_count", &self.slots.len())
            .field("selected", &self.selected)
            .field("anchor", &self.anchor)
            .finish_non_exhaustive()
    }
}

impl QuickReactPopup {
    pub fn new(
        target: crate::menu::MessageRef,
        slots: Vec<&'static Emoji>,
        anchor: crate::menu::Anchor,
    ) -> Self {
        Self {
            target,
            slots,
            selected: 0,
            anchor,
        }
    }

    #[cfg(test)]
    pub fn more_index(&self) -> usize {
        self.slots.len()
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.slots.len() + 1;
        if count > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
        }
    }

    #[cfg(test)]
    pub fn selected_emoji(&self) -> Option<&'static Emoji> {
        self.slots.get(self.selected).copied()
    }
}

/// Maximum number of visible custom emoji result indices the browser picker may report
/// and request per frame (bounds downloads and memory even for huge packs).
pub const MAX_BROWSER_PICKER_EMOTE_REQUESTS: usize = 96;

#[derive(Clone)]
pub struct EmojiPicker {
    /// Index and id of the message to react to; `None` inserts into the draft.
    pub react_to: Option<(usize, String)>,
    pub query: LineEdit,
    /// Active category tab (updated by tab jumps and scroll-spy).
    pub category: emoji::EmojiCategory,
    /// Skin tone applied live to recent Unicode emoji, the grid, and search hits.
    skin_tone: emoji::SkinTone,
    /// Recently used emoji loaded from device storage when the picker opened.
    recent: Vec<emoji::RecentEntry>,
    /// Leading items in `results` that belong to the `RECENT` section (empty query).
    recent_len: usize,
    /// The custom emoji of the image packs, as they were when it was opened or since.
    pub custom: Vec<CustomEmoji>,
    /// Pre-lowercased search index parallel to `custom` (rebuilt only on open / `set_custom`).
    custom_index: Vec<emoji::CustomSearchEntry>,
    /// Parallel to `custom`: `(room_id, state_key, is_enabled_globally)` for custom emoji
    /// from stable `m.room.image_pack` packs, or `None` for legacy/personal packs.
    custom_targets: Vec<Option<(String, String, bool)>>,
    /// Reusable fuzzy matcher kept across keystrokes.
    matcher: nucleo_matcher::Matcher,
    /// Continuous sections when `query` is empty; empty during flat fuzzy search.
    sections: Vec<EmojiSection>,
    /// Category tabs currently offered (`Recent` when non-empty, `Custom` when packs exist,
    /// plus all 9 Unicode groups).
    available_categories: Vec<emoji::EmojiCategory>,
    pub results: Vec<Pick>,
    pub selected: usize,
    /// First visible row index into [`Self::grid_layout`].
    pub scroll: usize,
    /// Grid size as of the last draw; arrow keys need it. `columns` counts emoji,
    /// `custom_columns` custom emoji (wider cells on non-Kitty terminals).
    pub columns: usize,
    pub custom_columns: usize,
    pub rows: usize,
    /// Viewport height in terminal rows as of the last draw (for variable-height touch rows).
    pub grid_height: u16,
    /// Cell dimensions as of the last draw (larger on touch screens).
    pub emoji_cell: u16,
    pub custom_cell: u16,
    pub cell_height: u16,
    /// When `true`, custom emoji render as square 2×1 Kitty picture tiles matching Unicode
    /// cell width; when `false`, they fall back to compact `:shortcode:` text chips.
    pub kitty_custom_tiles: bool,
    /// Ask the next draw to bring the selection into view.
    pub reveal: bool,
    /// Ask the next draw to scroll this section's header row to the top of the viewport.
    pub reveal_header: Option<usize>,
    /// The grid column up and down aim for: where they started from, kept across
    /// shorter rows and rows of wider cells as a text editor keeps the cursor's column
    /// across shorter lines. Forgotten when the selection moves any other way.
    pub goal: Option<u16>,
    /// Monotonic revision bumped whenever visible picker contents, sections, query,
    /// skin tone, or pack global toggles change (used by the browser HTML overlay to skip
    /// DOM work on steady frames).
    rev: u64,
    /// How many emoji were put into the message since the window opened, while it stayed
    /// open. The browser's window answers each once, also the same emoji twice in a row.
    picks: u64,
    /// Result indices of custom emoji currently in or near the browser picker viewport
    /// (`None` until the browser DOM reports its first layout, requesting 0 emotes).
    pub(crate) browser_visible_emotes: Option<Vec<usize>>,
    /// Counts `refilter()` calls so tests can verify `open()` filters once.
    #[cfg(test)]
    refilter_count: usize,
}

/// Hand-written: the id of the message reacted to, what was typed, recently used emoji
/// and the custom emoji's names and addresses stay out of logs.
impl std::fmt::Debug for EmojiPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmojiPicker")
            .field("reaction", &self.react_to.is_some())
            .field("category", &self.category)
            .field(
                "skin_tone_set",
                &(self.skin_tone != emoji::SkinTone::Default),
            )
            .field("recent", &self.recent.len())
            .field("query_bytes", &self.query.len())
            .field("custom", &self.custom.len())
            .field("sections", &self.sections.len())
            .field("results", &self.results.len())
            .field("selected", &self.selected)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

impl Default for EmojiPicker {
    fn default() -> Self {
        Self::build(
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            emoji::SkinTone::Default,
        )
    }
}

impl EmojiPicker {
    fn build(
        react_to: Option<(usize, String)>,
        recent: Vec<emoji::RecentEntry>,
        custom: Vec<CustomEmoji>,
        custom_targets: Vec<Option<(String, String, bool)>>,
        skin_tone: emoji::SkinTone,
    ) -> Self {
        let custom_index = custom
            .iter()
            .map(emoji::CustomSearchEntry::from_emoji)
            .collect();
        let mut picker = Self {
            react_to,
            query: LineEdit::new(),
            category: emoji::EmojiCategory::SmileysAndEmotion,
            skin_tone,
            recent,
            recent_len: 0,
            custom,
            custom_index,
            custom_targets,
            matcher: emoji::new_matcher(),
            sections: Vec::new(),
            available_categories: emoji::EmojiCategory::UNICODE.to_vec(),
            results: Vec::new(),
            selected: 0,
            scroll: 0,
            columns: 12,
            custom_columns: 3,
            rows: 8,
            grid_height: 8,
            emoji_cell: EMOJI_CELL,
            custom_cell: CUSTOM_CELL,
            cell_height: 1,
            kitty_custom_tiles: false,
            reveal: true,
            reveal_header: None,
            goal: None,
            rev: 0,
            picks: 0,
            browser_visible_emotes: None,
            #[cfg(test)]
            refilter_count: 0,
        };
        picker.refilter();
        picker
    }

    /// Opens a picker for either composing (`react_to = None`) or reacting (`Some(...)`),
    /// loading recent history, custom packs, and skin tone up front so `refilter()` runs
    /// once on open.
    pub fn open(
        react_to: Option<(usize, String)>,
        recent: &[emoji::RecentEntry],
        catalog: &EmoteCatalog,
        skin_tone: emoji::SkinTone,
    ) -> Self {
        let items = catalog.emojis_with_targets();
        let custom: Vec<CustomEmoji> = items.iter().map(|(e, _)| (*e).clone()).collect();
        let custom_targets: Vec<Option<(String, String, bool)>> =
            items.into_iter().map(|(_, t)| t).collect();
        Self::build(react_to, recent.to_vec(), custom, custom_targets, skin_tone)
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn for_reaction(index: usize, message_id: String) -> Self {
        Self::open(
            Some((index, message_id)),
            &[],
            &EmoteCatalog::default(),
            emoji::SkinTone::Default,
        )
    }

    #[cfg(test)]
    pub fn refilter_count(&self) -> usize {
        self.refilter_count
    }

    /// Monotonic content revision for browser overlay diffing.
    pub fn browse_rev(&self) -> u64 {
        self.rev
    }

    /// Updates the search query and refilters results immediately (browser HTML overlay).
    pub fn set_query_text(&mut self, query: String) {
        if self.query.as_str() != query {
            self.query.set(query);
            self.refilter();
        }
    }

    /// Moves selection to `index` (clamped) without touching scroll position.
    pub fn set_selected_index(&mut self, index: usize) {
        if !self.results.is_empty() {
            self.selected = index.min(self.results.len() - 1);
            self.goal = None;
        }
    }

    /// Result `index` went into the message and the window stays open: the selection goes to
    /// it, and the grid stays where it is.
    pub fn note_pick(&mut self, index: usize) {
        self.set_selected_index(index);
        self.picks = self.picks.wrapping_add(1);
    }

    /// Counts up with each [`Self::note_pick`].
    pub fn picks(&self) -> u64 {
        self.picks
    }

    /// Updates the highlighted category tab from browser scroll-spy without scrolling.
    pub fn set_category_from_scroll(&mut self, category: emoji::EmojiCategory) {
        if !self.is_searching() && self.available_categories.contains(&category) {
            self.category = category;
        }
    }

    pub fn skin_tone(&self) -> emoji::SkinTone {
        self.skin_tone
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "accessor for browser emoji picker (Part 2)")
    )]
    pub fn set_skin_tone(&mut self, skin_tone: emoji::SkinTone) {
        if self.skin_tone != skin_tone {
            self.skin_tone = skin_tone;
            self.refilter();
        }
    }

    /// Read-only view of the continuous sections (empty during flat fuzzy search).
    pub fn sections(&self) -> &[EmojiSection] {
        &self.sections
    }

    /// Whether the picker is currently showing flat fuzzy-ranked search results.
    pub fn is_searching(&self) -> bool {
        !self.query.is_empty()
    }

    /// The section containing result `index`, if in continuous sectioned mode.
    pub fn section_of_result(&self, index: usize) -> Option<&EmojiSection> {
        self.sections.iter().find(|sec| sec.range.contains(&index))
    }

    /// Populates the picker's "recently used" history from `recent` and refreshes results.
    #[cfg(test)]
    pub fn set_recent(&mut self, recent: &[emoji::RecentEntry]) {
        self.recent = recent.to_vec();
        self.refilter();
    }

    /// Category tabs currently offered: `Recent` (when resolved recents exist), `Custom`
    /// (when custom packs exist), followed by all 9 Unicode groups.
    pub fn categories(&self) -> &[emoji::EmojiCategory] {
        &self.available_categories
    }

    /// Jumps to `category`'s section header (clearing any active search query first).
    /// Missing `Recent` / `Custom` falls back to the first available category.
    pub fn set_category(&mut self, category: emoji::EmojiCategory) {
        if !self.query.is_empty() {
            self.query.clear();
            self.refilter();
        }
        let target = if self.available_categories.contains(&category) {
            category
        } else {
            self.available_categories
                .first()
                .copied()
                .unwrap_or(emoji::EmojiCategory::SmileysAndEmotion)
        };
        let Some(sec_idx) = self.sections.iter().position(|sec| sec.category == target) else {
            self.category = target;
            return;
        };
        self.category = target;
        self.selected = self.sections[sec_idx].range.start;
        self.goal = None;
        self.reveal = false;
        self.reveal_header = Some(sec_idx);
        let layout = self.grid_layout();
        if let Some(header_row) = layout
            .iter()
            .position(|row| matches!(row.kind, GridRowKind::Header(idx) if idx == sec_idx))
        {
            let max_scroll = self.max_scroll_for_height(&layout, self.grid_height.max(1));
            self.scroll = header_row.min(max_scroll);
        }
    }

    /// Steps forward (`1`) or backward (`-1`) through the currently offered category tabs.
    pub fn step_category(&mut self, delta: isize) {
        let next = self.category.step_in(&self.available_categories, delta);
        self.set_category(next);
    }

    /// Whether result `index` sits in the `RECENT` section.
    pub fn is_recent(&self, index: usize) -> bool {
        self.recent_len > 0 && index < self.recent_len
    }

    /// Count of results in the `RECENT` section (empty query).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "read-only accessor for browser emoji picker (Part 2)"
        )
    )]
    pub fn recent_len(&self) -> usize {
        self.recent_len
    }

    /// Offers the custom emoji of `catalog` too. Only filters again when they changed
    /// (or a pack's `(room_id, state_key)` identity changed). Packs that arrive while the
    /// picker is open leave the selection on its emoji inside the same section where
    /// possible, keep the first visible row anchored by what it shows rather than its row
    /// number, and only keep `reveal` set when the selection was already in view.
    pub fn set_custom(&mut self, catalog: &EmoteCatalog) {
        let items = catalog.emojis_with_targets();
        let custom: Vec<CustomEmoji> = items.iter().map(|(e, _)| (*e).clone()).collect();
        let custom_targets: Vec<Option<(String, String, bool)>> =
            items.into_iter().map(|(_, t)| t).collect();
        if custom == self.custom {
            if custom_targets == self.custom_targets {
                return;
            }
            let same_identity = custom_targets.len() == self.custom_targets.len()
                && custom_targets
                    .iter()
                    .zip(&self.custom_targets)
                    .all(|(a, b)| match (a, b) {
                        (None, None) => true,
                        (Some((ra, sa, _)), Some((rb, sb, _))) => ra == rb && sa == sb,
                        _ => false,
                    });
            if same_identity {
                self.custom_targets = custom_targets;
                for sec in &mut self.sections {
                    if let Some(pack_target) = &mut sec.pack_target
                        && let Some(Pick::Custom(at)) = self.results.get(sec.range.start)
                        && let Some(Some((_, _, enabled))) = self.custom_targets.get(*at)
                    {
                        pack_target.is_enabled_globally = *enabled;
                    }
                }
                self.rev = self.rev.wrapping_add(1);
                return;
            }
        }

        enum ScrollAnchor {
            Header {
                category: emoji::EmojiCategory,
                is_custom_pack: bool,
                title: String,
            },
            Item {
                category: Option<emoji::EmojiCategory>,
                chosen: Chosen,
            },
        }

        let old_layout = self.grid_layout();
        let old_selected = self.selected;
        let old_scroll = self.scroll;
        let old_goal = self.goal;
        let old_reveal = self.reveal;
        let chosen_category = self.section_of_result(old_selected).map(|s| s.category);
        let chosen_item = self.selected().and_then(|pick| self.chosen(pick));
        let viewport_h = self.grid_height.max(1);
        let sel_row = old_layout.iter().position(|row| match row.kind {
            GridRowKind::Items { start, end, .. } => (start..end).contains(&old_selected),
            GridRowKind::Header(_) => false,
        });
        let was_in_view = sel_row.is_some_and(|target_row| {
            let mut used = 0u16;
            for (row_idx, row) in old_layout.iter().enumerate().skip(old_scroll) {
                if used >= viewport_h {
                    break;
                }
                if used.saturating_add(row.height) > viewport_h && used > 0 {
                    break;
                }
                if row_idx == target_row {
                    return true;
                }
                used = used.saturating_add(row.height);
            }
            false
        });
        let scroll_anchor = old_layout.get(old_scroll).and_then(|row| match row.kind {
            GridRowKind::Header(sec_idx) => {
                let sec = self.sections.get(sec_idx)?;
                Some(ScrollAnchor::Header {
                    category: sec.category,
                    is_custom_pack: sec.is_custom_pack,
                    title: sec.title.clone(),
                })
            }
            GridRowKind::Items { start, section, .. } => {
                let chosen = self.results.get(start).and_then(|&p| self.chosen(p))?;
                let category = section
                    .and_then(|idx| self.sections.get(idx))
                    .map(|sec| sec.category);
                Some(ScrollAnchor::Item { category, chosen })
            }
        });
        let reveal_header_anchor = self.reveal_header.and_then(|sec_idx| {
            let sec = self.sections.get(sec_idx)?;
            Some((sec.category, sec.title.clone()))
        });

        self.custom_index = custom
            .iter()
            .map(emoji::CustomSearchEntry::from_emoji)
            .collect();
        self.custom = custom;
        self.custom_targets = custom_targets;
        self.refilter();

        let found_in_section = chosen_item.as_ref().and_then(|chosen| {
            let cat = chosen_category?;
            self.sections
                .iter()
                .filter(|sec| sec.category == cat)
                .find_map(|sec| {
                    (sec.range.start..sec.range.end)
                        .find(|&idx| self.chosen(self.results[idx]).as_ref() == Some(chosen))
                })
        });
        let found = found_in_section.or_else(|| {
            let chosen = chosen_item.as_ref()?;
            self.results
                .iter()
                .position(|&pick| self.chosen(pick).as_ref() == Some(chosen))
        });
        // One that is gone leaves the selection where it was, as far as the results go.
        self.selected = found.unwrap_or(old_selected.min(self.results.len().saturating_sub(1)));

        let new_layout = self.grid_layout();
        let max_scroll = self.max_scroll_for_height(&new_layout, viewport_h);
        let restored_scroll = scroll_anchor.and_then(|anchor| match anchor {
            ScrollAnchor::Header {
                category,
                is_custom_pack,
                title,
            } => new_layout
                .iter()
                .position(|row| {
                    matches!(
                        row.kind,
                        GridRowKind::Header(sec_idx)
                            if self.sections.get(sec_idx).is_some_and(|sec| {
                                sec.category == category
                                    && sec.is_custom_pack == is_custom_pack
                                    && sec.title == title
                            })
                    )
                })
                .or_else(|| {
                    new_layout.iter().position(|row| {
                        matches!(
                            row.kind,
                            GridRowKind::Header(sec_idx)
                                if self
                                    .sections
                                    .get(sec_idx)
                                    .is_some_and(|sec| sec.category == category)
                        )
                    })
                }),
            ScrollAnchor::Item { category, chosen } => {
                let in_section = category.and_then(|cat| {
                    new_layout
                        .iter()
                        .position(|row| match row.kind {
                            GridRowKind::Items {
                                start,
                                section: Some(sec_idx),
                                ..
                            } => {
                                self.sections
                                    .get(sec_idx)
                                    .is_some_and(|sec| sec.category == cat)
                                    && self
                                        .results
                                        .get(start)
                                        .and_then(|&p| self.chosen(p))
                                        .as_ref()
                                        == Some(&chosen)
                            }
                            GridRowKind::Header(_) | GridRowKind::Items { section: None, .. } => {
                                false
                            }
                        })
                        .or_else(|| {
                            new_layout.iter().position(|row| match row.kind {
                                GridRowKind::Items {
                                    start,
                                    end,
                                    section: Some(sec_idx),
                                    ..
                                } => {
                                    self.sections
                                        .get(sec_idx)
                                        .is_some_and(|sec| sec.category == cat)
                                        && (start..end).any(|i| {
                                            self.chosen(self.results[i]).as_ref() == Some(&chosen)
                                        })
                                }
                                GridRowKind::Header(_)
                                | GridRowKind::Items { section: None, .. } => false,
                            })
                        })
                });
                in_section.or_else(|| {
                    new_layout
                        .iter()
                        .position(|row| match row.kind {
                            GridRowKind::Items { start, .. } => {
                                self.results
                                    .get(start)
                                    .and_then(|&p| self.chosen(p))
                                    .as_ref()
                                    == Some(&chosen)
                            }
                            GridRowKind::Header(_) => false,
                        })
                        .or_else(|| {
                            new_layout.iter().position(|row| match row.kind {
                                GridRowKind::Items { start, end, .. } => (start..end).any(|i| {
                                    self.chosen(self.results[i]).as_ref() == Some(&chosen)
                                }),
                                GridRowKind::Header(_) => false,
                            })
                        })
                })
            }
        });
        self.scroll = restored_scroll.unwrap_or(old_scroll).min(max_scroll);
        self.goal = old_goal;
        let keep_reveal = was_in_view || old_reveal;
        self.reveal = keep_reveal;
        self.reveal_header = reveal_header_anchor.and_then(|(cat, title)| {
            self.sections
                .iter()
                .position(|sec| sec.category == cat && sec.title == title)
                .or_else(|| self.sections.iter().position(|sec| sec.category == cat))
        });
        if keep_reveal {
            self.sync_category_from_selected();
        } else {
            self.sync_category_from_scroll(&new_layout);
        }
    }

    /// Global-toggle target `(room_id, state_key, is_enabled_globally)` for a custom
    /// emoji index into [`Self::custom`], if it belongs to a stable `m.room.image_pack`.
    pub fn pack_target_of(&self, custom_index: usize) -> Option<(&str, &str, bool)> {
        let (room_id, state_key, enabled) = self.custom_targets.get(custom_index)?.as_ref()?;
        Some((room_id.as_str(), state_key.as_str(), *enabled))
    }

    /// The `(room_id, state_key, is_enabled_globally)` of the selected custom emoji's stable
    /// `m.room.image_pack` pack, or `None` when a Unicode or legacy/personal emoji is selected.
    pub fn selected_global_target(&self) -> Option<(&str, &str, bool)> {
        let Pick::Custom(at) = self.selected()? else {
            return None;
        };
        self.pack_target_of(at)
    }

    /// The global-toggle target attached to the pack section header at `section_idx`.
    pub fn section_global_target(&self, section_idx: usize) -> Option<(&str, &str, bool)> {
        let target = self.sections.get(section_idx)?.pack_target.as_ref()?;
        Some((
            target.room_id.as_str(),
            target.state_key.as_str(),
            target.is_enabled_globally,
        ))
    }

    pub fn set_global_enabled(&mut self, room_id: &str, state_key: &str, enabled: bool) {
        for target in self.custom_targets.iter_mut().flatten() {
            if target.0 == room_id && target.1 == state_key {
                target.2 = enabled;
            }
        }
        for sec in &mut self.sections {
            if let Some(target) = &mut sec.pack_target
                && target.room_id == room_id
                && target.state_key == state_key
            {
                target.is_enabled_globally = enabled;
            }
        }
        self.rev = self.rev.wrapping_add(1);
    }

    /// A result as what it is rather than where: for finding it again among new
    /// results.
    fn chosen(&self, pick: Pick) -> Option<Chosen> {
        match pick {
            Pick::Unicode(emoji) => Some(Chosen::Unicode(emoji)),
            Pick::Custom(at) => self.custom.get(at).map(|custom| Chosen::Custom {
                shortcode: custom.shortcode.clone(),
                url: custom.url.clone(),
            }),
        }
    }

    #[cfg(test)]
    pub fn set_query(&mut self, query: String) {
        self.query.set(query);
        self.refilter();
    }

    fn resolve_recent_picks(&self) -> Vec<Pick> {
        let mut shown_unicode: Vec<&'static Emoji> = Vec::new();
        let mut shown_custom: Vec<usize> = Vec::new();
        let mut recent_picks: Vec<Pick> = Vec::new();
        for entry in &self.recent {
            if recent_picks.len() >= emoji::MAX_RECENT_ROW {
                break;
            }
            match entry {
                emoji::RecentEntry::Unicode { emoji } => {
                    if let Some(e) = emojis::get(emoji) {
                        let toned = emoji::apply_skin_tone(e, self.skin_tone);
                        if !shown_unicode.contains(&toned) {
                            shown_unicode.push(toned);
                            recent_picks.push(Pick::Unicode(toned));
                        }
                    }
                }
                emoji::RecentEntry::Custom { shortcode, url } => {
                    let matched = self
                        .custom
                        .iter()
                        .position(|c| c.url == *url && c.shortcode == *shortcode)
                        .or_else(|| self.custom.iter().position(|c| c.url == *url));
                    if let Some(idx) = matched
                        && !shown_custom.contains(&idx)
                    {
                        shown_custom.push(idx);
                        recent_picks.push(Pick::Custom(idx));
                    }
                }
            }
        }
        recent_picks
    }

    /// Rebuilds either the continuous sectioned list (empty query) or flat fuzzy-ranked
    /// results across custom + Unicode emoji (non-empty query), reusing `self.matcher` and
    /// `self.custom_index`.
    pub fn refilter(&mut self) {
        use emoji::EmojiCategory;

        #[cfg(test)]
        {
            self.refilter_count += 1;
        }
        self.recent_len = 0;
        self.sections.clear();
        self.available_categories.clear();

        let recent_picks = self.resolve_recent_picks();
        if !recent_picks.is_empty() {
            self.available_categories.push(EmojiCategory::Recent);
        }
        if !self.custom.is_empty() {
            self.available_categories.push(EmojiCategory::Custom);
        }
        self.available_categories.extend(EmojiCategory::UNICODE);

        let mut results = Vec::new();
        if self.query.is_empty() {
            // 1. RECENT (items still appear in their standard category sections below).
            if !recent_picks.is_empty() {
                let len = recent_picks.len();
                self.recent_len = len;
                results.extend(recent_picks);
                self.sections.push(EmojiSection {
                    category: EmojiCategory::Recent,
                    title: EmojiCategory::Recent.section_title().to_owned(),
                    range: 0..len,
                    is_custom_pack: false,
                    pack_target: None,
                });
            }

            // 2. CUSTOM grouped by pack in catalog order, with `[● all rooms]` on each
            //    stable `m.room.image_pack` pack header.
            if !self.custom.is_empty() {
                let mut at = 0usize;
                while at < self.custom.len() {
                    let pack_name = self.custom[at].pack_name.as_str();
                    let target_key = self
                        .custom_targets
                        .get(at)
                        .and_then(|t| t.as_ref())
                        .map(|(r, s, _)| (r.as_str(), s.as_str()));
                    let mut end = at + 1;
                    while end < self.custom.len() {
                        let same_name = self.custom[end].pack_name == pack_name;
                        let next_key = self
                            .custom_targets
                            .get(end)
                            .and_then(|t| t.as_ref())
                            .map(|(r, s, _)| (r.as_str(), s.as_str()));
                        if same_name && next_key == target_key {
                            end += 1;
                        } else {
                            break;
                        }
                    }
                    let start_res = results.len();
                    results.extend((at..end).map(Pick::Custom));
                    let clean_name = crate::text::sanitize_line(pack_name).trim().to_owned();
                    let title = if clean_name.is_empty() {
                        "CUSTOM".to_owned()
                    } else {
                        clean_name.to_uppercase()
                    };
                    let pack_target = self.custom_targets.get(at).and_then(|t| t.as_ref()).map(
                        |(room_id, state_key, enabled)| EmojiPackTarget {
                            room_id: room_id.clone(),
                            state_key: state_key.clone(),
                            is_enabled_globally: *enabled,
                        },
                    );
                    self.sections.push(EmojiSection {
                        category: EmojiCategory::Custom,
                        title,
                        range: start_res..results.len(),
                        is_custom_pack: true,
                        pack_target,
                    });
                    at = end;
                }
            }

            // 3. All 9 Unicode category sections with live skin tone applied.
            for cat in EmojiCategory::UNICODE {
                let Some(group) = cat.group() else {
                    continue;
                };
                let start_res = results.len();
                for e in group.emojis() {
                    results.push(Pick::Unicode(emoji::apply_skin_tone(e, self.skin_tone)));
                }
                if results.len() > start_res {
                    self.sections.push(EmojiSection {
                        category: cat,
                        title: cat.section_title().to_owned(),
                        range: start_res..results.len(),
                        is_custom_pack: false,
                        pack_target: None,
                    });
                }
            }

            self.category = self
                .available_categories
                .first()
                .copied()
                .unwrap_or(EmojiCategory::SmileysAndEmotion);
        } else {
            // Flat fuzzy-ranked results across custom + Unicode emoji.
            let custom = emoji::search_custom_indexed(&self.query, &self.custom_index);
            let unicode = emoji::search_with_matcher(&self.query, &mut self.matcher);
            results.reserve(custom.len() + unicode.len());
            results.extend(custom.into_iter().map(Pick::Custom));
            results.extend(
                unicode
                    .into_iter()
                    .map(|e| Pick::Unicode(emoji::apply_skin_tone(e, self.skin_tone))),
            );
        }

        self.results = results;
        self.selected = 0;
        self.scroll = 0;
        self.goal = None;
        self.reveal_header = None;
        self.browser_visible_emotes = None;
        self.rev = self.rev.wrapping_add(1);
    }

    pub fn selected(&self) -> Option<Pick> {
        self.results.get(self.selected).copied()
    }

    /// The custom emoji a result stands for, if it is one.
    pub fn custom_at(&self, index: usize) -> Option<&CustomEmoji> {
        match self.results.get(index)? {
            Pick::Custom(at) => self.custom.get(*at),
            Pick::Unicode(_) => None,
        }
    }

    fn effective_cells(&self) -> (u16, u16, usize, usize, u16) {
        let emoji_cell = self.emoji_cell.max(EMOJI_CELL);
        let emoji_cols = self.columns.max(1);
        let (custom_cell, custom_cols) = if self.kitty_custom_tiles {
            (emoji_cell, emoji_cols)
        } else {
            (
                self.custom_cell.max(CUSTOM_CELL),
                self.custom_columns.max(1),
            )
        };
        let item_h = self.cell_height.max(1);
        (emoji_cell, custom_cell, emoji_cols, custom_cols, item_h)
    }

    fn push_item_rows(
        &self,
        out: &mut Vec<GridRow>,
        range: std::ops::Range<usize>,
        section: Option<usize>,
    ) {
        let (emoji_cell, custom_cell, emoji_cols, custom_cols, item_h) = self.effective_cells();
        let mut at = range.start;
        while at < range.end {
            let is_custom = matches!(self.results.get(at), Some(Pick::Custom(_)));
            let (cell, cols) = if is_custom {
                (custom_cell, custom_cols)
            } else {
                (emoji_cell, emoji_cols)
            };
            let mut run_end = at + 1;
            while run_end < range.end {
                let next_custom = matches!(self.results.get(run_end), Some(Pick::Custom(_)));
                let next_cell = if next_custom { custom_cell } else { emoji_cell };
                if next_cell == cell {
                    run_end += 1;
                } else {
                    break;
                }
            }
            let mut row_start = at;
            while row_start < run_end {
                let row_end = (row_start + cols).min(run_end);
                out.push(GridRow {
                    kind: GridRowKind::Items {
                        start: row_start,
                        end: row_end,
                        cell,
                        section,
                    },
                    height: item_h,
                });
                row_start = row_end;
            }
            at = run_end;
        }
    }

    /// Computes every visual row (section headers + item rows) in the current grid layout.
    pub fn grid_layout(&self) -> Vec<GridRow> {
        let mut out = Vec::new();
        if self.sections.is_empty() {
            self.push_item_rows(&mut out, 0..self.results.len(), None);
        } else {
            for (sec_idx, sec) in self.sections.iter().enumerate() {
                out.push(GridRow {
                    kind: GridRowKind::Header(sec_idx),
                    height: 1,
                });
                self.push_item_rows(&mut out, sec.range.clone(), Some(sec_idx));
            }
        }
        out
    }

    /// Largest valid `scroll` row index so the bottom of `layout` fills `grid_height`.
    pub fn max_scroll_for_height(&self, layout: &[GridRow], grid_height: u16) -> usize {
        if layout.is_empty() || grid_height == 0 {
            return 0;
        }
        let mut used = 0u16;
        let mut idx = layout.len();
        while idx > 0 {
            let next_h = layout[idx - 1].height;
            if used > 0 && used.saturating_add(next_h) > grid_height {
                break;
            }
            used = used.saturating_add(next_h);
            idx -= 1;
        }
        idx
    }

    fn sync_category_from_scroll(&mut self, layout: &[GridRow]) {
        if self.sections.is_empty() {
            return;
        }
        let Some(row) = layout.get(self.scroll) else {
            return;
        };
        let sec_idx = match row.kind {
            GridRowKind::Header(idx) => Some(idx),
            GridRowKind::Items { section, .. } => section,
        };
        if let Some(idx) = sec_idx
            && let Some(sec) = self.sections.get(idx)
        {
            self.category = sec.category;
        }
    }

    fn sync_category_from_selected(&mut self) {
        if self.sections.is_empty() {
            return;
        }
        if let Some(sec) = self.section_of_result(self.selected) {
            self.category = sec.category;
        }
    }

    /// Moves the selection, staying inside the results and updating scroll-spy category.
    pub fn step(&mut self, delta: isize) {
        if self.results.is_empty() {
            return;
        }
        let last = self.results.len() as isize - 1;
        let target = self.selected as isize + delta;
        // Moving a whole row past either end stays put instead of jumping to the corner.
        if (0..=last).contains(&target) {
            self.selected = target as usize;
        } else if delta.unsigned_abs() == 1 {
            self.selected = target.clamp(0, last) as usize;
        }
        self.reveal = true;
        self.reveal_header = None;
        self.goal = None;
        self.sync_category_from_selected();
    }

    /// Moves the selection `delta` item rows up or down (skipping section headers), aiming
    /// for the column it started from ([`Self::goal`]).
    pub fn step_rows(&mut self, delta: isize) {
        let layout = self.grid_layout();
        let item_rows: Vec<(usize, usize, u16)> = layout
            .iter()
            .filter_map(|row| match row.kind {
                GridRowKind::Items {
                    start, end, cell, ..
                } => Some((start, end, cell)),
                GridRowKind::Header(_) => None,
            })
            .collect();
        let Some(at_pos) = item_rows
            .iter()
            .position(|(start, end, _)| (*start..*end).contains(&self.selected))
        else {
            return;
        };
        let (cur_start, _, cur_cell) = item_rows[at_pos];
        let x = ((self.selected - cur_start) as u16).saturating_mul(cur_cell);
        let goal = *self.goal.get_or_insert(x);
        let target_pos = (at_pos as isize + delta).clamp(0, item_rows.len() as isize - 1) as usize;
        let (start, end, cell) = item_rows[target_pos];
        let under = (start..end).find(|&idx| {
            let left = ((idx - start) as u16).saturating_mul(cell);
            goal < left.saturating_add(cell)
        });
        if let Some(index) = under.or_else(|| end.checked_sub(1)) {
            self.selected = index;
            self.reveal = true;
            self.reveal_header = None;
            self.sync_category_from_selected();
        }
    }

    pub fn scroll_by(&mut self, rows: isize) {
        let layout = self.grid_layout();
        let max = self.max_scroll_for_height(&layout, self.grid_height.max(1)) as isize;
        self.scroll = (self.scroll as isize + rows).clamp(0, max) as usize;
        self.reveal = false;
        self.reveal_header = None;
        self.sync_category_from_scroll(&layout);
    }

    /// How many visual rows (headers + item rows) the grid has.
    #[cfg(test)]
    pub fn grid_rows(&self) -> usize {
        self.grid_layout().len()
    }

    /// Visual row index, first column, and width of a result's cell in the grid.
    #[cfg(test)]
    pub fn cell_of(&self, index: usize) -> Option<(usize, u16, u16)> {
        let layout = self.grid_layout();
        for (row_idx, row) in layout.iter().enumerate() {
            if let GridRowKind::Items {
                start, end, cell, ..
            } = row.kind
                && (start..end).contains(&index)
            {
                let col = (index - start) as u16;
                return Some((row_idx, col.saturating_mul(cell), cell));
            }
        }
        None
    }

    /// The results on visual rows `rows` of the grid, with their row, column and width.
    #[cfg(test)]
    pub fn cells(&self, rows: std::ops::Range<usize>) -> Vec<(usize, usize, u16, u16)> {
        let layout = self.grid_layout();
        let mut cells = Vec::new();
        for (row_idx, row) in layout.iter().enumerate().take(rows.end).skip(rows.start) {
            if let GridRowKind::Items {
                start, end, cell, ..
            } = row.kind
            {
                for index in start..end {
                    let col = (index - start) as u16;
                    cells.push((index, row_idx, col.saturating_mul(cell), cell));
                }
            }
        }
        cells
    }
}

/// Makes [`Setting`] and [`Setting::ALL`] from one list: no setting can be left out of it.
macro_rules! settings {
    ($($(#[$doc:meta])* $setting:ident,)*) => {
        /// The rows of the settings menu, in display order.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Setting {
            $($(#[$doc])* $setting,)*
        }

        impl Setting {
            pub const ALL: [Setting; [$(Setting::$setting),*].len()] = [$(Setting::$setting),*];
        }
    };
}

settings! {
    Theme,
    /// Whether separate dark and light theme slots are enabled and shown.
    ThemePairing,
    /// Theme used when the terminal is dark.
    ThemeDark,
    /// Theme used when the terminal is light.
    ThemeLight,
    SidebarWidth,
    /// Font size in pixels in the browser (10 to 24). Offered only in the browser.
    TextSize,
    RoomPreviews,
    /// The line above the chat while the room list is out of sight (`rooms_bar`).
    RoomsBar,
    /// Previews of the first link of a message, asked of the homeserver.
    LinkPreviews,
    /// How the date beside the time of a message from an earlier day is written
    /// (`date_style`; see `crate::dates`).
    DateStyle,
    /// Skin tone applied live to quick reactions, recent emoji, and the picker grid.
    SkinTone,
    /// Messages of one to five emoji and nothing else are drawn big (`ui::jumbo`).
    BigEmoji,
    /// Which pictures that move play (`images::animation`).
    AnimatedImages,
    Mouse,
    /// Whether `Esc` in the composer, with nothing left to cancel, closes the chat.
    EscClosesChat,
    /// What Enter does on a phone's own keyboard in the browser's message box (new
    /// line or send). Offered only in the browser.
    PhoneEnter,
    TypingNotices,
    ReadReceipts,
    /// Whether the messages say who has read them (shown next to `ReadReceipts`).
    ReadMarkers,
    /// Whether the pictures that are sent lose their metadata (`crate::picture_metadata`).
    RemovePictureMetadata,
    /// Whether three months of every room's history are fetched for search.
    SearchHistory,
    Notifications,
    /// Browser-only: notifications through Web Push while the app is closed, for an
    /// account whose server offers them (off by default, kept on each device).
    PushWhenClosed,
    /// No notifications for now.
    DoNotDisturb,
    /// The unread count in the terminal's window title (`window_title`).
    WindowTitle,
    /// Words that make a message notify like a mention (push rules on the server).
    Keywords,
    DownloadDir,
    /// What plays voice and audio messages (text, like the download folder).
    AudioPlayer,
    /// Voice and audio playback speed (`1×`, `1.25×`, `1.5×`, `2×`).
    PlaybackSpeed,
    /// What records voice messages (text, like the audio player).
    AudioRecorder,
    /// Browser-only switch enabling voice message recording (off by default).
    RecordVoice,
    /// What transcribes voice and audio messages (text): `auto`, or a command.
    TranscribeCommand,
    /// The model file `whisper-cli` is given (text).
    TranscribeModel,
    /// What translates a message (text): a command; empty for none.
    TranslateCommand,
    /// The language translated into (text).
    TranslateLanguage,
    /// Whether transcripts and translations are kept in a file across restarts.
    KeepNotes,
    /// The user's command that summarises unread messages (text, like the audio
    /// player); empty for none.
    SummaryCommand,
    Keys,
    /// What the app found where it runs (`Action::Doctor`).
    Doctor,
    /// Current homeserver sync state (browser-only, read-only).
    Connection,
    Profile,
    Encryption,
    /// The account's sessions (devices): rename, verify, sign out.
    Sessions,
    /// Key backup and recovery, and message keys to and from a file.
    KeyBackup,
    /// Manage users whose messages, previews and invitations are hidden.
    IgnoredUsers,
    Logout,
}

/// What kind of row a setting is: how it is drawn, and what Enter, Space, a click and
/// ◂ ▸ do on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    /// On or off, behind a dot. Every key and a click switch it.
    Switch,
    /// One of several values, between ◂ and ▸.
    Choice,
    /// Words of the user's, typed into the row after Enter.
    Text(TextSetting),
    /// Enter opens a window of its own. The row has nothing to say but that.
    Page,
    /// Says how something stands. Enter opens what there is to do about it.
    State,
}

/// The settings that are typed ([`SettingKind::Text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSetting {
    DownloadDir,
    AudioPlayer,
    AudioRecorder,
    TranscribeCommand,
    TranscribeModel,
    TranslateCommand,
    TranslateLanguage,
    SummaryCommand,
}

impl Setting {
    /// The group this row belongs to, for headings in the settings menu.
    pub fn group(self) -> &'static str {
        match self {
            Setting::Theme
            | Setting::ThemePairing
            | Setting::ThemeDark
            | Setting::ThemeLight
            | Setting::SidebarWidth
            | Setting::TextSize
            | Setting::RoomPreviews
            | Setting::RoomsBar
            | Setting::LinkPreviews
            | Setting::DateStyle
            | Setting::SkinTone
            | Setting::BigEmoji
            | Setting::AnimatedImages => "Appearance",
            Setting::Mouse
            | Setting::EscClosesChat
            | Setting::PhoneEnter
            | Setting::TypingNotices
            | Setting::ReadReceipts
            | Setting::ReadMarkers
            | Setting::RemovePictureMetadata
            | Setting::SearchHistory
            | Setting::Notifications
            | Setting::PushWhenClosed
            | Setting::DoNotDisturb
            | Setting::WindowTitle
            | Setting::Keywords
            | Setting::DownloadDir
            | Setting::AudioPlayer
            | Setting::PlaybackSpeed
            | Setting::AudioRecorder
            | Setting::RecordVoice
            | Setting::TranscribeCommand
            | Setting::TranscribeModel
            | Setting::TranslateCommand
            | Setting::TranslateLanguage
            | Setting::KeepNotes
            | Setting::SummaryCommand => "Behaviour",
            Setting::Keys | Setting::Doctor => "Help",
            Setting::Connection
            | Setting::Profile
            | Setting::Encryption
            | Setting::Sessions
            | Setting::KeyBackup
            | Setting::IgnoredUsers
            | Setting::Logout => "Account",
        }
    }

    /// What kind of row it is. What asks only for that asks here.
    pub fn kind(self) -> SettingKind {
        match self {
            Setting::ThemePairing
            | Setting::RoomPreviews
            | Setting::RoomsBar
            | Setting::BigEmoji
            | Setting::Mouse
            | Setting::EscClosesChat
            | Setting::TypingNotices
            | Setting::ReadReceipts
            | Setting::ReadMarkers
            | Setting::RemovePictureMetadata
            | Setting::SearchHistory
            | Setting::Notifications
            | Setting::PushWhenClosed
            | Setting::DoNotDisturb
            | Setting::WindowTitle
            | Setting::RecordVoice
            | Setting::KeepNotes => SettingKind::Switch,
            Setting::Theme
            | Setting::ThemeDark
            | Setting::ThemeLight
            | Setting::SidebarWidth
            | Setting::TextSize
            | Setting::LinkPreviews
            | Setting::DateStyle
            | Setting::SkinTone
            | Setting::AnimatedImages
            | Setting::PhoneEnter
            | Setting::PlaybackSpeed => SettingKind::Choice,
            Setting::DownloadDir => SettingKind::Text(TextSetting::DownloadDir),
            Setting::AudioPlayer => SettingKind::Text(TextSetting::AudioPlayer),
            Setting::AudioRecorder => SettingKind::Text(TextSetting::AudioRecorder),
            Setting::TranscribeCommand => SettingKind::Text(TextSetting::TranscribeCommand),
            Setting::TranscribeModel => SettingKind::Text(TextSetting::TranscribeModel),
            Setting::TranslateCommand => SettingKind::Text(TextSetting::TranslateCommand),
            Setting::TranslateLanguage => SettingKind::Text(TextSetting::TranslateLanguage),
            Setting::SummaryCommand => SettingKind::Text(TextSetting::SummaryCommand),
            Setting::Keywords | Setting::Doctor | Setting::Sessions => SettingKind::Page,
            Setting::Keys
            | Setting::Connection
            | Setting::Profile
            | Setting::Encryption
            | Setting::KeyBackup
            | Setting::IgnoredUsers
            | Setting::Logout => SettingKind::State,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Setting::Theme => "Theme",
            Setting::ThemePairing => "Follow dark/light",
            Setting::ThemeDark => "Dark theme",
            Setting::ThemeLight => "Light theme",
            Setting::SidebarWidth => "Room list width",
            Setting::TextSize => "Text size",
            Setting::RoomPreviews => "Room previews",
            Setting::LinkPreviews => "Link previews",
            Setting::DateStyle => "Date style",
            Setting::SkinTone => "Skin tone",
            Setting::BigEmoji => "Big emoji",
            Setting::AnimatedImages => "Animated pictures",
            Setting::Mouse => "Mouse",
            Setting::EscClosesChat => "Esc closes the chat",
            Setting::PhoneEnter => "Enter on phones",
            Setting::RoomsBar => "Rooms bar",
            Setting::TypingNotices => "Typing notices",
            Setting::ReadReceipts => "Read receipts",
            Setting::ReadMarkers => "Read markers",
            Setting::RemovePictureMetadata => "Remove picture metadata",
            Setting::SearchHistory => "Search history",
            Setting::Notifications => "Notifications",
            Setting::PushWhenClosed => "Notifications when closed",
            Setting::DoNotDisturb => "Do not disturb",
            Setting::Keywords => "Notification keywords",
            Setting::DownloadDir => "Download folder",
            Setting::AudioPlayer => "Audio player",
            Setting::PlaybackSpeed => "Playback speed",
            Setting::AudioRecorder => "Voice recorder",
            Setting::RecordVoice => "Record voice messages",
            Setting::TranscribeCommand => "Transcribe with",
            Setting::TranscribeModel => "Whisper model",
            Setting::TranslateCommand => "Translate with",
            Setting::TranslateLanguage => "Translate into",
            Setting::KeepNotes => "Keep transcripts",
            Setting::SummaryCommand => "Summary command",
            Setting::Keys => "Key bindings",
            Setting::Connection => "Connection",
            Setting::Profile => "Profile",
            Setting::Encryption => "Encryption",
            Setting::Sessions => "Sessions",
            Setting::KeyBackup => "Key backup",
            Setting::IgnoredUsers => "Ignored users",
            Setting::Logout => "Log out",
            Setting::WindowTitle => "Unread count in title",
            Setting::Doctor => "What the app found",
        }
    }

    #[cfg(test)]
    pub fn hint(self) -> &'static str {
        self.hint_for(crate::platform::Platform::Terminal)
    }

    /// What it does, and the keys for that as they are bound.
    pub fn hint_with(
        self,
        platform: crate::platform::Platform,
        keys: &Keymap,
    ) -> Cow<'static, str> {
        /// `{key}` is the one that does this.
        const NAMING_A_KEY: [(Setting, Action, &str); 5] = [
            (
                Setting::Theme,
                Action::CycleTheme,
                "{key} cycles this, or the active dark/light slot when paired; themes/ files reload live.",
            ),
            (
                Setting::SearchHistory,
                Action::SearchEverywhere,
                "Fetch three months of every room's messages in the background, so {key} finds them. Costs data and disk.",
            ),
            (
                Setting::DownloadDir,
                Action::Save,
                "Where {key} saves files and pictures. Enter to change; empty for the default.",
            ),
            (
                Setting::AudioPlayer,
                Action::PlayAudio,
                "What {key} plays voice and audio with: auto, or a command (the file is added). Enter to change.",
            ),
            (
                Setting::Keys,
                Action::ToggleHelp,
                "Edit key bindings or switch presets ({key} still opens the key overview).",
            ),
        ];
        let alt_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        if self == Setting::PhoneEnter
            && keys.lookup(Context::Composer, alt_enter) == Some(Action::Newline)
        {
            return "For the phone keyboard's Enter and the key bar's ↵. Line break: Alt then Enter, or Line break in the palette (☰).".into();
        }
        NAMING_A_KEY
            .iter()
            .find(|(setting, ..)| *setting == self)
            .and_then(|(_, action, text)| Some(text.replace("{key}", keys.label_for(*action)?)))
            .map_or_else(|| self.hint_for(platform).into(), Cow::Owned)
    }

    /// The same where no key is bound to it.
    pub fn hint_for(self, platform: crate::platform::Platform) -> &'static str {
        if !platform.has_key_files() && self == Setting::KeyBackup {
            return "Whether your message keys are backed up; set up recovery, or enter your recovery key.";
        }
        if platform.is_browser() {
            match self {
                Setting::Notifications => {
                    return "Needs this page open, and Android may pause a background tab. For a closed app: the row below.";
                }
                Setting::WindowTitle => {
                    return "The tab's title shows how many messages wait: matrix-rat (3). Off: the tab's title is left alone.";
                }
                Setting::Doctor => {
                    return "Grid size, notifications, storage, keys and config as the app found them, to copy into a bug report.";
                }
                Setting::Connection => {
                    return "Sync state with your homeserver. Offline or errors also show at the bottom.";
                }
                Setting::BigEmoji => {
                    return "A message of one to five emoji and nothing else is shown bigger.";
                }
                Setting::PlaybackSpeed => {
                    return "1×, 1.25×, 1.5× or 2× for voice and audio messages (pitch kept).";
                }
                Setting::Theme
                | Setting::ThemePairing
                | Setting::ThemeDark
                | Setting::ThemeLight
                | Setting::SidebarWidth
                | Setting::TextSize
                | Setting::RoomPreviews
                | Setting::LinkPreviews
                | Setting::DateStyle
                | Setting::SkinTone
                | Setting::AnimatedImages
                | Setting::Mouse
                | Setting::EscClosesChat
                | Setting::PhoneEnter
                | Setting::RoomsBar
                | Setting::TypingNotices
                | Setting::ReadReceipts
                | Setting::ReadMarkers
                | Setting::RemovePictureMetadata
                | Setting::SearchHistory
                | Setting::DoNotDisturb
                | Setting::Keywords
                | Setting::DownloadDir
                | Setting::AudioPlayer
                | Setting::AudioRecorder
                | Setting::RecordVoice
                | Setting::PushWhenClosed
                | Setting::TranscribeCommand
                | Setting::TranscribeModel
                | Setting::TranslateCommand
                | Setting::TranslateLanguage
                | Setting::KeepNotes
                | Setting::SummaryCommand
                | Setting::Keys
                | Setting::Profile
                | Setting::Encryption
                | Setting::Sessions
                | Setting::KeyBackup
                | Setting::IgnoredUsers
                | Setting::Logout => {}
            }
        }
        match self {
            Setting::Theme => {
                "Used unless dark or light mode has a theme of its own; themes/ files reload live."
            }
            Setting::ThemePairing => "Use separate themes for dark and light desktop appearance.",
            Setting::ThemeDark => "Used when dark mode is active; (unset) follows Theme.",
            Setting::ThemeLight => "Used when light mode is active; (unset) follows Theme.",
            Setting::SidebarWidth => "You can also drag the line next to the room list.",
            Setting::TextSize => {
                "Font size in pixels (10 to 24). You can also pinch over the chat to resize."
            }
            Setting::RoomPreviews => {
                "Show the latest message under each room (and larger room pictures)."
            }
            Setting::LinkPreviews => {
                "Previews a first link. Your homeserver fetches the link, so it learns it; in encrypted rooms only with \"all rooms\"."
            }
            Setting::DateStyle => {
                "The date beside the time on messages from earlier days; today's show the time. Off: the time only."
            }
            Setting::SkinTone => {
                "Skin tone applied to quick reactions, recent emoji, and the emoji picker grid."
            }
            Setting::BigEmoji => {
                "A message of one to five emoji and nothing else is shown bigger, in terminals that can (kitty)."
            }
            Setting::AnimatedImages => {
                "GIFs and animated stickers: play while they are on screen, or once clicked, in terminals that can (kitty, Ghostty 1.4)."
            }
            Setting::Mouse => "Off: the terminal's own text selection works instead of clicking.",
            Setting::EscClosesChat => {
                "Esc in the composer, with nothing left to cancel, goes to the room list. Off: Esc stops at the composer."
            }
            Setting::PhoneEnter => {
                "For the phone keyboard's Enter and the key bar's ↵. The palette (☰) has a Line break, too."
            }
            Setting::RoomsBar => {
                "Room list hidden: a line above the chat. Rooms opens the list; a click opens a room with new notifications."
            }
            Setting::TypingNotices => "Show others when you are typing.",
            Setting::ReadReceipts => "Show others how far you have read.",
            Setting::ReadMarkers => "Show under messages who has read up to there.",
            Setting::RemovePictureMetadata => {
                "Pictures go without place, date and camera. HEIC, TIFF, SVG and raw ones are then not sent. Videos keep theirs."
            }
            Setting::SearchHistory => {
                "Fetch three months of every room's messages in the background, so the search of all rooms finds them. Costs data and disk."
            }
            Setting::Notifications => {
                "Tell you about new messages while you are in another room or window."
            }
            Setting::DoNotDisturb => {
                "No notifications for now. Unread marks and counts go on; the status line shows that it is on."
            }
            Setting::Keywords => {
                "Words that make a message notify you like a mention. Your server keeps them, so your other clients use them too."
            }
            Setting::DownloadDir => {
                "Where files and pictures are saved. Enter to change; empty for the default."
            }
            Setting::AudioPlayer => {
                "What plays voice and audio: auto, or a command (the file is added). Enter to change."
            }
            Setting::PlaybackSpeed => {
                "1×, 1.25×, 1.5× or 2× for voice and audio. mpv changes it while playing; ffplay from the next play."
            }
            Setting::AudioRecorder => {
                "What records voice messages: auto, or a command that writes raw sound (16-bit, mono, 48 kHz) to its output."
            }
            Setting::RecordVoice => {
                "Off by default; asks for the microphone only on your first recording. Stops at 10 minutes without sending."
            }
            Setting::PushWhenClosed => {
                "Through your server's push gateway, on this device: room and sender, never the text. Off by default."
            }
            Setting::TranscribeCommand => {
                "Audio to text on this machine: auto (whisper-cli, model below), or a command: given the file, it prints the text."
            }
            Setting::TranscribeModel => {
                "whisper-cli's model file, such as ~/models/ggml-base.bin. Without one, auto does not offer transcribing."
            }
            Setting::TranslateCommand => {
                "Reads a message, prints it in {lang} (set below). With a service, the text of encrypted rooms leaves this machine."
            }
            Setting::TranslateLanguage => {
                "The language messages are translated into, as your command wants it (en, German). Enter to change."
            }
            Setting::KeepNotes => {
                "On: transcripts and translations survive restarts, unencrypted in a file. Off: until you quit; the file goes."
            }
            Setting::SummaryCommand => {
                "Your Catch up command: summarises unread text or the last N (/catchup N). An online service gets encrypted text too."
            }
            Setting::Keys => "Edit key bindings or switch presets.",
            Setting::Connection => {
                "Sync state with your homeserver. Offline or errors also show at the bottom."
            }
            Setting::Profile => "Change your display name and profile picture.",
            Setting::Encryption => {
                "Verify this device with another of your devices, or see its status."
            }
            Setting::Sessions => {
                "Where your account is logged in: rename, verify or sign out a session."
            }
            Setting::KeyBackup => {
                "Whether your message keys are backed up; set up recovery or enter its key; keys to or from a file."
            }
            Setting::IgnoredUsers => {
                "View or unignore users whose messages and invitations are hidden."
            }
            Setting::Logout => {
                "Ends this session. Encrypted history needs your recovery key again."
            }
            Setting::WindowTitle => {
                "The terminal's title shows how many messages wait: matrix-rat (3). Off: the title is left alone."
            }
            Setting::Doctor => {
                "Terminal, pictures, clipboard, notifications, keys and config as the app found them, to copy into a bug report."
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsMenu {
    /// Index into `Setting::ALL`.
    pub selected: usize,
    /// Log out was chosen once; choosing it again does it.
    pub confirm_logout: bool,
    /// The worker was asked, for that question, whether messages are caught after a
    /// logout: its request.
    pub logout_asked: Option<u64>,
    /// It said that they are. Until then, and where it does not, the question says nothing
    /// of it.
    pub logout_caught: bool,
    /// The download folder, the audio player or the summary command while it is
    /// being typed.
    pub editing: Option<LineEdit>,
    /// Whether `ThemeDark` and `ThemeLight` slot rows are shown.
    pub show_theme_pair: bool,
    /// Where the app runs; determines which rows are shown.
    pub platform: crate::platform::Platform,
    /// How it was drawn last: the row that asks before a logout stays where it was.
    pub drawn: Option<crate::scroll::Drawn>,
    /// First visual line drawn when the settings list scrolls.
    pub scroll: usize,
    /// How many settings were on the screen as of the last draw: a page.
    pub page: usize,
    /// Whether the next draw should scroll the selected setting into view.
    pub reveal: bool,
    /// Whether the selected setting was on screen in the last draw (defaults to `true`
    /// so non-drawing tests act on the selected setting immediately).
    pub selected_visible: bool,
    /// The settings whose label was on the screen in the last draw (indices into
    /// `Setting::ALL`).
    pub seen: Vec<usize>,
}

impl Default for SettingsMenu {
    fn default() -> Self {
        Self {
            selected: 0,
            confirm_logout: false,
            logout_asked: None,
            logout_caught: false,
            editing: None,
            show_theme_pair: false,
            platform: crate::platform::Platform::default(),
            drawn: None,
            scroll: 0,
            page: 0,
            reveal: false,
            selected_visible: true,
            seen: Vec::new(),
        }
    }
}

impl SettingsMenu {
    pub fn for_platform(paired: bool, platform: crate::platform::Platform) -> Self {
        Self {
            show_theme_pair: paired,
            platform,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn select(setting: Setting, show_theme_pair: bool) -> Self {
        Self::select_on(
            setting,
            show_theme_pair,
            crate::platform::Platform::Terminal,
        )
    }

    pub fn select_on(
        setting: Setting,
        show_theme_pair: bool,
        platform: crate::platform::Platform,
    ) -> Self {
        let selected = Setting::ALL.iter().position(|s| *s == setting).unwrap_or(0);
        Self {
            selected,
            show_theme_pair,
            platform,
            reveal: true,
            ..Self::default()
        }
    }

    pub fn shows(&self, setting: Setting) -> bool {
        setting.available_on(self.platform)
            && (self.show_theme_pair
                || !matches!(setting, Setting::ThemeDark | Setting::ThemeLight))
    }

    pub fn current(&self) -> Setting {
        let current = Setting::ALL[self.selected.min(Setting::ALL.len() - 1)];
        if self.shows(current) {
            current
        } else {
            Setting::Theme
        }
    }

    /// A key moves through the settings shown, round at the ends.
    pub fn go(&mut self, to: Move) {
        let mut shown: Vec<usize> = (0..Setting::ALL.len()).collect();
        shown.retain(|&index| self.shows(Setting::ALL[index]));
        let at = shown.iter().position(|&index| index == self.selected);
        let to = to.round_from(at.unwrap_or(0), self.page, shown.len());
        self.selected = shown.get(to).copied().unwrap_or(0);
        self.reveal = true;
        self.stay_logged_in();
        self.editing = None;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.reveal = false;
        self.stay_logged_in();
        self.drawn = None;
    }

    /// Asks before a logout; `request` asks the worker what goes with the question.
    pub fn ask_logout(&mut self, request: u64) {
        self.confirm_logout = true;
        self.logout_asked = Some(request);
        if let Some(drawn) = &mut self.drawn {
            drawn.asked = None;
        }
    }

    /// Withdraws the question of a logout, with what was asked for it.
    pub fn stay_logged_in(&mut self) {
        self.confirm_logout = false;
        self.logout_asked = None;
        self.logout_caught = false;
    }
}

/// Pop-up showing the account's `m.ignored_user_list` with search and unignore.
#[derive(Clone)]
pub struct IgnoredUsersPopup {
    pub filter: LineEdit,
    pub all: Vec<String>,
    pub filtered: Vec<usize>,
    /// In `filtered`. Whether its highlighted row counts, `guard` says: see
    /// `Self::selected_user`.
    pub place: Place,
    pub guard: RowGuard,
}

impl std::fmt::Debug for IgnoredUsersPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IgnoredUsersPopup")
            .field("count", &self.all.len())
            .field("shown", &self.filtered.len())
            .field("selected", &self.place.selected)
            .finish()
    }
}

impl IgnoredUsersPopup {
    pub fn new<'a>(users: impl IntoIterator<Item = &'a String>) -> Self {
        let mut all: Vec<String> = users.into_iter().cloned().collect();
        all.sort();
        all.dedup();
        let filtered: Vec<usize> = (0..all.len()).collect();
        Self {
            filter: LineEdit::new().with_max_bytes(256),
            all,
            filtered,
            place: Place::default(),
            guard: RowGuard::default(),
        }
    }

    /// The list as it is now: the highlight stays with its user, or goes with them.
    pub fn sync_users<'a>(&mut self, users: impl IntoIterator<Item = &'a String>) {
        let before = self.shown_users();
        let mut all: Vec<String> = users.into_iter().cloned().collect();
        all.sort();
        all.dedup();
        self.all = all;
        self.filtered = self.matching();
        let now = self.shown_users();
        let selected = self.guard.changed(&before, &now, self.place.selected);
        self.place.select(selected);
    }

    /// The filter was typed: the highlight stays with its user while they match.
    pub fn refilter(&mut self) {
        let keep = self.selected_user().map(str::to_owned);
        self.filtered = self.matching();
        let kept = keep.and_then(|user| self.shown_users().iter().position(|u| *u == user));
        let last = self.filtered.len().saturating_sub(1);
        self.place
            .select(kept.unwrap_or(self.place.selected.min(last)));
        self.guard.narrowed();
    }

    /// Who is listed, from the top.
    fn shown_users(&self) -> Vec<String> {
        let users = self
            .filtered
            .iter()
            .filter_map(|&index| self.all.get(index));
        users.cloned().collect()
    }

    /// The places in `all` of those the filter matches.
    fn matching(&self) -> Vec<usize> {
        let query = self.filter.as_str().trim().to_lowercase();
        if query.is_empty() {
            (0..self.all.len()).collect()
        } else {
            self.all
                .iter()
                .enumerate()
                .filter(|(_, user)| user.to_lowercase().contains(&query))
                .map(|(index, _)| index)
                .collect()
        }
    }

    pub fn selected_user(&self) -> Option<&str> {
        self.user_at(self.guard.highlighted(self.place.selected)?)
    }

    pub fn user_at(&self, row: usize) -> Option<&str> {
        let index = *self.filtered.get(row)?;
        self.all.get(index).map(String::as_str)
    }

    /// The user in this row is highlighted.
    pub fn point_at(&mut self, row: usize) {
        if row < self.filtered.len() {
            self.place.selected = row;
            self.guard.chosen(row);
        }
    }
}

/// Pop-up for reporting an offending message to the homeserver.
#[derive(Clone)]
pub struct ReportForm {
    pub room_id: String,
    pub event_id: String,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub reason: LineEdit,
    pub can_ignore: bool,
    pub also_ignore: bool,
    pub focus: usize,
    pub error: Option<String>,
}

/// Hand-written: room, event and user ids, names, and reasons stay out of logs.
impl std::fmt::Debug for ReportForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReportForm")
            .field("can_ignore", &self.can_ignore)
            .field("also_ignore", &self.also_ignore)
            .field("focus", &self.focus)
            .field("reason_bytes", &self.reason.as_str().len())
            .finish()
    }
}

impl ReportForm {
    pub const REASON: usize = 0;
    pub const REASON_MAX_BYTES: usize = 512;

    pub fn new(
        room_id: String,
        event_id: String,
        sender_id: Option<String>,
        sender_name: String,
        already_ignored: bool,
    ) -> Self {
        let can_ignore = sender_id.is_some() && !already_ignored;
        Self {
            room_id,
            event_id,
            sender_id,
            sender_name,
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            can_ignore,
            also_ignore: false,
            focus: 0,
            error: None,
        }
    }

    pub fn slots(&self) -> usize {
        if self.can_ignore { 3 } else { 2 }
    }

    pub fn toggle_slot(&self) -> Option<usize> {
        self.can_ignore.then_some(1)
    }

    pub fn submit_slot(&self) -> usize {
        if self.can_ignore { 2 } else { 1 }
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.slots() as isize;
        self.focus = (self.focus as isize + delta).rem_euclid(count) as usize;
    }

    pub fn flip_ignore(&mut self) {
        if self.can_ignore {
            self.also_ignore = !self.also_ignore;
        }
    }
}

/// Pop-up listing a room's pinned messages (`m.room.pinned_events`).
#[derive(Clone)]
pub struct PinnedPopup {
    pub room_id: String,
    pub room_name: String,
    pub items: Vec<crate::model::PinnedMessage>,
    pub loading: bool,
    pub error: Option<String>,
    pub can_pin: bool,
    /// Whether its highlighted row counts, `guard` says: see `Self::selected_item`.
    pub place: Place,
    pub guard: RowGuard,
}

/// Hand-written: which room, its name and the pinned messages stay out of logs.
impl std::fmt::Debug for PinnedPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedPopup")
            .field("items", &self.items.len())
            .field("loading", &self.loading)
            .field("can_pin", &self.can_pin)
            .finish()
    }
}

impl PinnedPopup {
    pub fn open(room_id: String, room_name: String, can_pin: bool) -> Self {
        Self {
            room_id,
            room_name,
            items: Vec::new(),
            loading: true,
            error: None,
            can_pin,
            place: Place::default(),
            guard: RowGuard::default(),
        }
    }

    /// The list as it is now: the highlight stays with its message, or goes with it.
    pub fn set_items(&mut self, items: Vec<crate::model::PinnedMessage>, error: Option<String>) {
        let ids = |items: &[crate::model::PinnedMessage]| -> Vec<String> {
            items.iter().map(|item| item.event_id.clone()).collect()
        };
        let (before, now) = (ids(&self.items), ids(&items));
        self.items = items;
        self.error = error;
        let selected = self.guard.changed(&before, &now, self.place.selected);
        self.place.select(selected);
        if std::mem::take(&mut self.loading) {
            self.guard.loaded();
        }
    }

    pub fn selected_item(&self) -> Option<&crate::model::PinnedMessage> {
        self.items.get(self.guard.highlighted(self.place.selected)?)
    }

    pub fn remove_event(&mut self, event_id: &str) {
        let mut items = self.items.clone();
        items.retain(|item| item.event_id != event_id);
        self.set_items(items, None);
    }

    /// The message in this row is highlighted.
    pub fn point_at(&mut self, row: usize) {
        if row < self.items.len() {
            self.place.selected = row;
            self.guard.chosen(row);
        }
    }
}

/// How far the server's list of a room's threads has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadsLoad {
    /// A page is on its way.
    Loading,
    /// There is more; `next` says where it continues.
    More,
    /// All of it is here.
    Done,
    /// The server has no such list or could not give it: only the threads in the
    /// room's loaded messages are known.
    Failed,
}

/// Pop-up listing the threads of a room, newest activity first.
#[derive(Clone)]
pub struct ThreadsPopup {
    pub room_id: String,
    pub room_name: String,
    /// Tags the requests of this listing; answers to an earlier one are dropped.
    pub generation: u64,
    pub filter: LineEdit,
    /// Only threads the user started or answered in.
    pub mine: bool,
    /// From the server, in its order, each thread once.
    pub listed: Vec<crate::model::ThreadInfo>,
    /// Known from the room's loaded messages, newest first.
    pub local: Vec<crate::model::ThreadInfo>,
    /// Where the server's list continues.
    pub next: Option<String>,
    /// Where the page on its way was asked from: a server that answers with the same
    /// place again has no more.
    pub asked: Option<String>,
    pub load: ThreadsLoad,
    /// What the list shows: what passes the filter.
    pub shown: Vec<crate::model::ThreadInfo>,
    /// The row after the threads is the one that loads more.
    pub place: Place,
}

/// Hand-written: the room, names, text and the server's token stay out of logs.
impl std::fmt::Debug for ThreadsPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadsPopup")
            .field("generation", &self.generation)
            .field("mine", &self.mine)
            .field("listed", &self.listed.len())
            .field("local", &self.local.len())
            .field("shown", &self.shown.len())
            .field("load", &self.load)
            .field("selected", &self.place.selected)
            .finish_non_exhaustive()
    }
}

impl ThreadsPopup {
    /// The most threads one listing holds, however many pages the server offers.
    pub const MAX_THREADS: usize = 500;
    pub const FILTER_MAX_BYTES: usize = 256;

    /// `loading`: the server's list is asked for; without, the threads of the
    /// loaded messages are all there is (the demo).
    pub fn new(
        room_id: String,
        room_name: String,
        generation: u64,
        local: Vec<crate::model::ThreadInfo>,
        loading: bool,
    ) -> Self {
        let mut popup = Self {
            room_id,
            room_name,
            generation,
            filter: LineEdit::new().with_max_bytes(Self::FILTER_MAX_BYTES),
            mine: false,
            listed: Vec::new(),
            local,
            next: None,
            asked: None,
            load: if loading {
                ThreadsLoad::Loading
            } else {
                ThreadsLoad::Done
            },
            shown: Vec::new(),
            place: Place::default(),
        };
        popup.refresh();
        popup
    }

    /// Starts the listing over (for "only mine" switched on or off), as `generation`.
    pub fn restart(&mut self, generation: u64, loading: bool) {
        self.generation = generation;
        self.listed.clear();
        self.next = None;
        self.asked = None;
        self.load = if loading {
            ThreadsLoad::Loading
        } else {
            ThreadsLoad::Done
        };
        self.place.restart();
        self.refresh();
    }

    /// Whether a row after the threads loads more of them (or says that more is
    /// on its way).
    pub fn more_row(&self) -> bool {
        match self.load {
            ThreadsLoad::More => true,
            ThreadsLoad::Loading => !self.listed.is_empty(),
            ThreadsLoad::Done | ThreadsLoad::Failed => false,
        }
    }

    pub fn rows(&self) -> usize {
        self.shown.len() + usize::from(self.more_row())
    }

    pub fn thread_at(&self, row: usize) -> Option<&crate::model::ThreadInfo> {
        self.shown.get(row)
    }

    /// Takes the next page of the server's list. Threads it has listed already are
    /// not listed twice.
    pub fn add_page(&mut self, threads: Vec<crate::model::ThreadInfo>, next: Option<String>) {
        for mut thread in threads {
            if self.listed.len() >= Self::MAX_THREADS {
                break;
            }
            if self.listed.iter().any(|known| known.root == thread.root) {
                continue;
            }
            // The room's loaded messages follow the thread as it changes.
            if let Some(known) = self.local.iter().find(|known| known.root == thread.root) {
                thread.unread = known.unread;
            }
            self.listed.push(thread);
        }
        let again = next.is_some() && next == self.asked;
        self.next = next.filter(|_| !again && self.listed.len() < Self::MAX_THREADS);
        self.asked = None;
        self.load = if self.next.is_some() {
            ThreadsLoad::More
        } else {
            ThreadsLoad::Done
        };
        self.refresh();
    }

    pub fn failed(&mut self) {
        self.next = None;
        self.asked = None;
        self.load = ThreadsLoad::Failed;
        self.refresh();
    }

    /// Works out what the list shows, keeping the selection on its thread. Threads
    /// of the loaded messages that the server did not list are added once its list
    /// is complete, or when it has none.
    pub fn refresh(&mut self) {
        let keep = self.thread_at(self.place.selected).map(|t| t.root.clone());
        let words: Vec<String> = self
            .filter
            .as_str()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let matches = |thread: &crate::model::ThreadInfo| {
            let hay = format!("{} {}", thread.sender, thread.text).to_lowercase();
            words.iter().all(|word| hay.contains(word.as_str()))
        };
        let complete = matches!(self.load, ThreadsLoad::Done | ThreadsLoad::Failed);
        let extra = self.local.iter().filter(|thread| {
            complete
                && (!self.mine || thread.mine)
                && !self.listed.iter().any(|known| known.root == thread.root)
        });
        self.shown = self
            .listed
            .iter()
            .chain(extra)
            .filter(|thread| matches(thread))
            .cloned()
            .collect();
        // On the row that loads more, the selection lands on the first new thread.
        let kept = keep.and_then(|root| self.shown.iter().position(|t| t.root == root));
        let last = self.rows().saturating_sub(1);
        self.place
            .select(kept.unwrap_or(self.place.selected.min(last)));
    }

    /// The selection has come near the end of what is loaded, and the server has more.
    pub fn wants_more(&self) -> bool {
        self.load == ThreadsLoad::More && self.place.selected + 3 >= self.rows()
    }

    /// The end of what is loaded is on screen, and the server has more.
    pub fn shows_end(&self) -> bool {
        self.load == ThreadsLoad::More
            && self.place.scroll + self.place.page.max(1) >= self.shown.len()
    }
}

/// Moderation confirmation prompt with an optional reason field.
#[derive(Clone, PartialEq, Eq)]
pub enum ReasonConfirmKind {
    Redact {
        room_id: String,
        item: crate::model::ItemRef,
        sender_name: String,
        preview: String,
    },
    Ban {
        room_id: String,
        user_id: String,
        user_name: String,
    },
    /// Remove a member from the room (the `/kick` command).
    Kick {
        room_id: String,
        user_id: String,
        user_name: String,
    },
    /// Let a banned user back in (the `/unban` command).
    Unban {
        room_id: String,
        user_id: String,
        user_name: String,
    },
}

/// Hand-written: which room, which message and whom stay out of logs.
impl std::fmt::Debug for ReasonConfirmKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Redact { .. } => "ReasonConfirmKind::Redact",
            Self::Ban { .. } => "ReasonConfirmKind::Ban",
            Self::Kick { .. } => "ReasonConfirmKind::Kick",
            Self::Unban { .. } => "ReasonConfirmKind::Unban",
        })
    }
}

#[derive(Clone)]
pub struct ReasonConfirmPopup {
    pub kind: ReasonConfirmKind,
    pub reason: LineEdit,
    /// Focus slot: `0` = reason input, `1` = confirm button, `2` = cancel button.
    pub focus: usize,
}

impl std::fmt::Debug for ReasonConfirmPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReasonConfirmPopup")
            .field("kind", &self.kind)
            .field("reason_bytes", &self.reason.as_str().len())
            .field("focus", &self.focus)
            .finish()
    }
}

impl ReasonConfirmPopup {
    pub const REASON: usize = 0;
    pub const CONFIRM: usize = 1;
    pub const CANCEL: usize = 2;
    pub const SLOTS: usize = 3;
    pub const REASON_MAX_BYTES: usize = 256;

    pub fn redact(
        room_id: String,
        item: crate::model::ItemRef,
        sender_name: String,
        preview: String,
    ) -> Self {
        Self {
            kind: ReasonConfirmKind::Redact {
                room_id,
                item,
                sender_name,
                preview,
            },
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            focus: Self::REASON,
        }
    }

    pub fn ban(room_id: String, user_id: String, user_name: String) -> Self {
        Self {
            kind: ReasonConfirmKind::Ban {
                room_id,
                user_id,
                user_name,
            },
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            focus: Self::REASON,
        }
    }

    pub fn kick(room_id: String, user_id: String, user_name: String) -> Self {
        Self {
            kind: ReasonConfirmKind::Kick {
                room_id,
                user_id,
                user_name,
            },
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            focus: Self::REASON,
        }
    }

    pub fn unban(room_id: String, user_id: String, user_name: String) -> Self {
        Self {
            kind: ReasonConfirmKind::Unban {
                room_id,
                user_id,
                user_name,
            },
            reason: LineEdit::new().with_max_bytes(Self::REASON_MAX_BYTES),
            focus: Self::REASON,
        }
    }

    /// The same question with `reason` already filled in (typed after a command).
    pub fn with_reason(mut self, reason: &str) -> Self {
        self.reason.set(reason);
        self
    }

    pub fn step(&mut self, delta: isize) {
        self.focus = (self.focus as isize + delta).rem_euclid(Self::SLOTS as isize) as usize;
    }

    pub fn on_reason(&self) -> bool {
        self.focus == Self::REASON
    }

    pub fn on_submit(&self) -> bool {
        self.focus == Self::CONFIRM
    }

    pub fn on_cancel(&self) -> bool {
        self.focus == Self::CANCEL
    }

    pub fn focus_reason(&mut self) {
        self.focus = Self::REASON;
    }

    pub fn flip_button(&mut self) {
        self.focus = if self.focus == Self::CONFIRM {
            Self::CANCEL
        } else {
            Self::CONFIRM
        };
    }
}

pub const MAX_POLL_ANSWERS: usize = 20;
pub const MIN_POLL_ANSWERS: usize = 2;
/// A question or an answer may be this long; a paste is cut there.
pub const POLL_TEXT_MAX_BYTES: usize = 500;

fn poll_field() -> LineEdit {
    LineEdit::new().with_max_bytes(POLL_TEXT_MAX_BYTES)
}

/// A poll form's question, answers, whether votes are shown while it is open, and
/// how many answers each voter may pick.
pub type ValidPoll = (String, Vec<String>, bool, u32);

/// Logical slots inside [`PollFormPopup`], matching Tab order top-to-bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollFormSlot {
    Question,
    Answer(usize),
    AddAnswer,
    Kind,
    MaxSelections,
    Submit,
    Cancel,
}

/// Modal form for creating a new Matrix poll or editing an unvoted poll of ours.
#[derive(Clone)]
pub struct PollFormPopup {
    pub room_id: String,
    pub editing: Option<crate::model::ItemRef>,
    pub question: LineEdit,
    pub answers: Vec<LineEdit>,
    pub disclosed: bool,
    pub max_selections: usize,
    pub focus: usize,
    pub scroll: usize,
    pub error: Option<String>,
}

impl std::fmt::Debug for PollFormPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollFormPopup")
            .field("editing", &self.editing.is_some())
            .field("answers", &self.answers.len())
            .field("disclosed", &self.disclosed)
            .field("max_selections", &self.max_selections)
            .field("focus", &self.focus)
            .finish_non_exhaustive()
    }
}

impl PollFormPopup {
    pub fn create(room_id: String, initial_question: &str) -> Self {
        let mut question = poll_field();
        let initial = crate::text::sanitize_line(initial_question.trim());
        let focus = if initial.is_empty() { 0 } else { 1 };
        question.set(initial);
        Self {
            room_id,
            editing: None,
            question,
            answers: vec![poll_field(), poll_field()],
            disclosed: true,
            max_selections: 1,
            focus,
            scroll: 0,
            error: None,
        }
    }

    pub fn edit(
        room_id: String,
        target: crate::model::ItemRef,
        poll: &crate::model::PollInfo,
    ) -> Self {
        let mut question = poll_field();
        question.set(poll.question.clone());
        let mut answers: Vec<LineEdit> = poll
            .answers
            .iter()
            .take(MAX_POLL_ANSWERS)
            .map(|a| {
                let mut edit = poll_field();
                edit.set(a.text.clone());
                edit
            })
            .collect();
        while answers.len() < MIN_POLL_ANSWERS {
            answers.push(poll_field());
        }
        let max_selections = usize::try_from(poll.max_selections)
            .unwrap_or(1)
            .clamp(1, answers.len());
        Self {
            room_id,
            editing: Some(target),
            question,
            answers,
            disclosed: poll.disclosed,
            max_selections,
            focus: 0,
            scroll: 0,
            error: None,
        }
    }

    pub fn slots(&self) -> Vec<PollFormSlot> {
        let mut out = Vec::with_capacity(self.answers.len() + 6);
        out.push(PollFormSlot::Question);
        for i in 0..self.answers.len() {
            out.push(PollFormSlot::Answer(i));
        }
        if self.answers.len() < MAX_POLL_ANSWERS {
            out.push(PollFormSlot::AddAnswer);
        }
        out.push(PollFormSlot::Kind);
        out.push(PollFormSlot::MaxSelections);
        out.push(PollFormSlot::Submit);
        out.push(PollFormSlot::Cancel);
        out
    }

    pub fn current_slot(&self) -> PollFormSlot {
        let slots = self.slots();
        slots
            .get(self.focus.min(slots.len().saturating_sub(1)))
            .copied()
            .unwrap_or(PollFormSlot::Question)
    }

    pub fn step(&mut self, delta: isize) {
        let len = self.slots().len();
        if len == 0 {
            return;
        }
        self.focus = (self.focus as isize + delta).rem_euclid(len as isize) as usize;
    }

    pub fn add_answer(&mut self) -> bool {
        if self.answers.len() >= MAX_POLL_ANSWERS {
            return false;
        }
        let new_idx = self.answers.len();
        self.answers.push(poll_field());
        self.focus = 1 + new_idx;
        self.error = None;
        true
    }

    pub fn remove_answer(&mut self, index: usize) -> bool {
        if self.answers.len() <= MIN_POLL_ANSWERS || index >= self.answers.len() {
            return false;
        }
        self.answers.remove(index);
        self.max_selections = self.max_selections.clamp(1, self.answers.len());
        let max_slot = self.slots().len().saturating_sub(1);
        self.focus = self.focus.min(max_slot);
        self.error = None;
        true
    }

    pub fn flip_kind(&mut self) {
        self.disclosed = !self.disclosed;
        self.error = None;
    }

    pub fn step_max(&mut self, delta: i8) {
        let limit = self.answers.len().max(1);
        if delta < 0 {
            self.max_selections = self.max_selections.saturating_sub(1).max(1);
        } else if delta > 0 {
            self.max_selections = (self.max_selections + 1).min(limit);
        }
        self.error = None;
    }

    pub fn active_input_mut(&mut self) -> Option<&mut LineEdit> {
        match self.current_slot() {
            PollFormSlot::Question => Some(&mut self.question),
            PollFormSlot::Answer(i) => self.answers.get_mut(i),
            PollFormSlot::AddAnswer
            | PollFormSlot::Kind
            | PollFormSlot::MaxSelections
            | PollFormSlot::Submit
            | PollFormSlot::Cancel => None,
        }
    }

    pub fn validated(&self) -> Result<ValidPoll, (usize, String)> {
        let question = crate::text::sanitize_line(self.question.trim());
        if question.is_empty() {
            return Err((0, "Enter a poll question".to_owned()));
        }
        let mut answers = Vec::new();
        let mut first_empty = None;
        for (i, field) in self.answers.iter().enumerate() {
            let clean = crate::text::sanitize_line(field.trim());
            if clean.is_empty() {
                first_empty.get_or_insert(i);
            } else {
                answers.push(clean);
            }
        }
        if answers.len() < MIN_POLL_ANSWERS {
            let slot = first_empty.map_or(1, |i| 1 + i);
            return Err((slot, "Enter at least two answers".to_owned()));
        }
        let max_sel = (self.max_selections.clamp(1, answers.len())) as u32;
        Ok((question, answers, self.disclosed, max_sel))
    }
}

/// Modal chooser for voting or changing your vote in a Matrix poll.
#[derive(Clone)]
pub struct PollVotePopup {
    pub room_id: String,
    pub poll_event_id: String,
    pub question: String,
    pub disclosed: bool,
    pub max_selections: u64,
    pub answers: Vec<crate::model::PollAnswer>,
    pub selected_ids: Vec<String>,
    pub cursor: usize,
    pub total_voters: u32,
    pub ended: bool,
    pub scroll: usize,
    pub error: Option<String>,
}

impl std::fmt::Debug for PollVotePopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollVotePopup")
            .field("disclosed", &self.disclosed)
            .field("max_selections", &self.max_selections)
            .field("answers", &self.answers.len())
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl PollVotePopup {
    pub fn from_poll(
        room_id: String,
        poll_event_id: String,
        poll: &crate::model::PollInfo,
    ) -> Self {
        let selected_ids = poll.own_selection_ids();
        let cursor = poll.answers.iter().position(|a| a.own).unwrap_or(0);
        Self {
            room_id,
            poll_event_id,
            question: poll.question.clone(),
            disclosed: poll.disclosed,
            max_selections: poll.max_selections,
            answers: poll.answers.clone(),
            selected_ids,
            cursor,
            total_voters: poll.total_voters,
            ended: poll.ended,
            scroll: 0,
            error: None,
        }
    }

    pub fn shows_counts(&self) -> bool {
        self.disclosed || self.ended
    }

    pub fn is_multi(&self) -> bool {
        self.max_selections > 1
    }

    pub fn effective_max(&self) -> usize {
        if self.answers.is_empty() {
            return 0;
        }
        usize::try_from(self.max_selections)
            .unwrap_or(self.answers.len())
            .clamp(1, self.answers.len())
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selected_ids.iter().any(|s| s == id)
    }

    pub fn step(&mut self, delta: isize) {
        if self.answers.is_empty() {
            return;
        }
        let max = self.answers.len() - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, max as isize) as usize;
        self.error = None;
    }

    pub fn toggle_at(&mut self, index: usize) {
        let Some(answer) = self.answers.get(index) else {
            return;
        };
        let id = answer.id.clone();
        self.error = None;
        if !self.is_multi() {
            if self.is_selected(&id) {
                self.selected_ids.clear();
            } else {
                self.selected_ids = vec![id];
            }
            return;
        }
        if let Some(pos) = self.selected_ids.iter().position(|s| s == &id) {
            self.selected_ids.remove(pos);
            return;
        }
        let cap = self.effective_max();
        if self.selected_ids.len() >= cap {
            self.error = Some(format!("Choose at most {cap} answers"));
            return;
        }
        self.selected_ids.push(id);
    }

    pub fn ordered_selection(&self) -> Vec<String> {
        self.answers
            .iter()
            .filter(|a| self.is_selected(&a.id))
            .map(|a| a.id.clone())
            .collect()
    }
}

/// Pop-up listing the stickers of the account's and the room's image packs by name.
#[derive(Clone)]
pub struct StickerPicker {
    pub room_id: String,
    pub filter: LineEdit,
    pub all: Vec<StickerItem>,
    /// Parallel to `all`: `(room_id, state_key, is_enabled_globally)` for stickers from
    /// stable `m.room.image_pack` packs, or `None` for legacy/personal packs.
    pack_targets: Vec<Option<(String, String, bool)>>,
    /// Indices into `all` that match the filter.
    pub filtered: Vec<usize>,
    pub place: Place,
    /// The packs have not arrived yet.
    pub loading: bool,
}

/// Hand-written: the room id, sticker names and addresses stay out of logs.
impl std::fmt::Debug for StickerPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StickerPicker")
            .field("count", &self.all.len())
            .field("shown", &self.filtered.len())
            .field("selected", &self.place.selected)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl StickerPicker {
    pub fn new(room_id: String, filter: &str, catalog: &EmoteCatalog, loading: bool) -> Self {
        let mut picker = Self {
            room_id,
            filter: LineEdit::new().with_max_bytes(256),
            all: Vec::new(),
            pack_targets: Vec::new(),
            filtered: Vec::new(),
            place: Place::default(),
            loading,
        };
        picker.filter.set(filter.to_owned());
        picker.set_catalog(catalog, loading);
        picker
    }

    /// Takes newly arrived packs, keeping the selected sticker where it still exists.
    pub fn set_catalog(&mut self, catalog: &EmoteCatalog, loading: bool) {
        let keep = self.selected_sticker().map(|s| s.url.clone());
        let items = catalog.stickers_with_targets();
        self.all = items.iter().map(|(s, _)| (*s).clone()).collect();
        self.pack_targets = items.into_iter().map(|(_, t)| t).collect();
        self.loading = loading;
        self.refilter_keeping(keep.as_deref());
    }

    /// The `(room_id, state_key, is_enabled_globally)` of the selected sticker's stable
    /// `m.room.image_pack` pack, or `None` for legacy/personal packs or no selection.
    pub fn selected_global_target(&self) -> Option<(&str, &str, bool)> {
        let all_idx = *self.filtered.get(self.place.selected)?;
        let (room_id, state_key, enabled) = self.pack_targets.get(all_idx)?.as_ref()?;
        Some((room_id.as_str(), state_key.as_str(), *enabled))
    }

    pub fn set_global_enabled(&mut self, room_id: &str, state_key: &str, enabled: bool) {
        for target in self.pack_targets.iter_mut().flatten() {
            if target.0 == room_id && target.1 == state_key {
                target.2 = enabled;
            }
        }
    }

    pub fn refilter(&mut self) {
        self.refilter_keeping(None);
        self.place.scroll = 0;
    }

    /// A sticker matches when every word of the filter is in its name, shortcode or
    /// pack name.
    fn refilter_keeping(&mut self, keep: Option<&str>) {
        let words: Vec<String> = self
            .filter
            .as_str()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.filtered = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, sticker)| {
                let hay = format!(
                    "{} {} {}",
                    sticker.name.to_lowercase(),
                    sticker.shortcode.to_lowercase(),
                    sticker.pack_name.to_lowercase()
                );
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .map(|(index, _)| index)
            .collect();
        let kept = keep.and_then(|url| {
            self.filtered
                .iter()
                .position(|&i| self.all.get(i).is_some_and(|s| s.url == url))
        });
        self.place.select(kept.unwrap_or(0));
    }

    pub fn selected_sticker(&self) -> Option<&StickerItem> {
        self.sticker_at(self.place.selected)
    }

    /// The sticker on row `index` of the filtered list.
    pub fn sticker_at(&self, index: usize) -> Option<&StickerItem> {
        self.filtered.get(index).and_then(|&i| self.all.get(i))
    }
}

#[derive(Clone)]
pub enum Modal {
    Login(LoginForm),
    Recovery(RecoveryForm),
    Emoji(EmojiPicker),
    /// Standalone floating Quick-React Pill opened near a message (`r` / `Action::React`).
    QuickReact(QuickReactPopup),
    Settings(SettingsMenu),
    Verify(crate::verify::VerifyPopup),
    Search(crate::app::search::SearchBar),
    Palette(crate::palette::Palette),
    /// Global full-text search across loaded rooms.
    GlobalSearch(crate::app::global_search::GlobalSearch),
    /// Join a room, start a direct chat, create a room, or invite someone.
    New(Box<crate::manage::NewPopup>),
    RoomInfo(Box<crate::manage::InfoPopup>),
    /// Profile details, shared rooms, and actions for a user.
    UserInfo(Box<crate::people::UserInfoPopup>),
    /// Account display name and avatar editor.
    OwnProfile(crate::people::OwnProfilePopup),
    /// The context menu of a message, a room, a link or the composer.
    Menu(crate::menu::Menu),
    /// Configure key bindings and preset.
    Keybinds(crate::keymap::Editor),
    /// Manage the account's ignored users list.
    IgnoredUsers(IgnoredUsersPopup),
    /// Report an offending message to the homeserver.
    Report(ReportForm),
    /// Pinned messages of the open room.
    Pinned(PinnedPopup),
    /// Moderation action confirmation with optional reason (redact other's message or ban user).
    ReasonConfirm(ReasonConfirmPopup),
    /// The account's sessions (devices).
    Sessions(Box<crate::devices::SessionsPopup>),
    /// Key backup and recovery; message keys to and from a file.
    Keys(Box<crate::devices::KeysPopup>),
    /// Create or edit a poll (`org.matrix.msc3381.poll.start`).
    PollForm(PollFormPopup),
    /// Vote or change vote in a poll (`org.matrix.msc3381.poll.response`).
    PollVote(PollVotePopup),
    /// Pick a sticker from the image packs and send it.
    Stickers(StickerPicker),
    /// Who sent a message and when, its event ID, encryption, delivery, readers and
    /// source.
    Details(Box<crate::details::DetailsPopup>),
    /// The threads of a room.
    Threads(ThreadsPopup),
    /// The account's notification keywords.
    Keywords(crate::keywords::KeywordsPopup),
    /// The people in the open room whose encryption identity changed.
    Identities(crate::identity::IdentitiesPopup),
    /// What the app found where it runs, for a bug report.
    Doctor(Box<crate::doctor::Popup>),
    /// Sanitized local crash note saved from a previous run (`Action::ShowCrashNote`).
    CrashNote(CrashNotePopup),
    /// The messages saved for later, of all rooms, and the form that sets a reminder.
    Saved(crate::saved::SavedPopup),
    /// An archive of a room being asked for and written, or a summary of what is
    /// unread being made and shown.
    Collect(crate::app::collect::Popup),
    /// A room's pictures, videos and files.
    Gallery(Box<crate::gallery::GalleryPopup>),
    /// Full text of a status-line toast that did not fit on one phone row.
    Toast(ToastPopup),
}

/// Scrollable local crash note from a previous run (`Action::ShowCrashNote`).
#[derive(Clone, PartialEq, Eq)]
pub struct CrashNotePopup {
    pub note: crate::crash::CrashNote,
    pub lines: crate::scroll::Text,
}

impl CrashNotePopup {
    pub fn new(note: crate::crash::CrashNote) -> Self {
        Self {
            note,
            lines: crate::scroll::Text::default(),
        }
    }
}

/// Hand-written: keeps popup debug logs minimal and structural.
impl std::fmt::Debug for CrashNotePopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrashNotePopup")
            .field("platform", &self.note.platform)
            .field("part", &self.note.part)
            .field("scroll", &self.lines.scroll)
            .finish_non_exhaustive()
    }
}

/// Text in a window of its own, until it is closed: the whole of a status-line toast that was
/// cut off, opened by tapping it, or something that must not pass by unread, which opens by
/// itself.
#[derive(Clone, PartialEq, Eq)]
pub struct ToastPopup {
    pub text: String,
    /// When it opened, if it did so by itself: it closes only [`GUARD`] after that, so that a
    /// key meant for what was there before does not close it unread. And never by a key that
    /// somebody presses who goes on writing.
    unasked: Option<Instant>,
    pub lines: crate::scroll::Text,
}

impl ToastPopup {
    /// Opened by the user.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            unasked: None,
            lines: crate::scroll::Text::default(),
        }
    }

    /// Opened by itself.
    pub fn unasked(text: impl Into<String>) -> Self {
        Self {
            unasked: Some(Instant::now()),
            ..Self::new(text)
        }
    }

    /// The user did not ask for it.
    pub fn is_unasked(&self) -> bool {
        self.unasked.is_some()
    }

    /// Nobody can have read it yet.
    pub fn just_opened(&self) -> bool {
        self.unasked.is_some_and(|since| since.elapsed() < GUARD)
    }

    /// The guard time is over.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.unasked = self.unasked.and_then(|since| since.checked_sub(GUARD));
    }
}

/// Hand-written: toast text stays out of debug logs.
impl std::fmt::Debug for ToastPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastPopup")
            .field("text_bytes", &self.text.len())
            .finish()
    }
}

/// Hand-written, so that a new kind of popup is added here by hand: each one holds
/// something private (what was typed, names, ids, messages), and its own `Debug` must
/// keep that out of logs before it can be shown here.
impl std::fmt::Debug for Modal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, popup): (&str, &dyn std::fmt::Debug) = match self {
            Self::Login(popup) => ("Login", popup),
            Self::Recovery(popup) => ("Recovery", popup),
            Self::Emoji(popup) => ("Emoji", popup),
            Self::QuickReact(popup) => ("QuickReact", popup),
            Self::Settings(popup) => ("Settings", popup),
            Self::Verify(popup) => ("Verify", popup),
            Self::Search(popup) => ("Search", popup),
            Self::Palette(popup) => ("Palette", popup),
            Self::GlobalSearch(popup) => ("GlobalSearch", popup),
            Self::New(popup) => ("New", popup),
            Self::RoomInfo(popup) => ("RoomInfo", popup),
            Self::UserInfo(popup) => ("UserInfo", popup),
            Self::OwnProfile(popup) => ("OwnProfile", popup),
            Self::Menu(popup) => ("Menu", popup),
            Self::Keybinds(popup) => ("Keybinds", popup),
            Self::IgnoredUsers(popup) => ("IgnoredUsers", popup),
            Self::Report(popup) => ("Report", popup),
            Self::Pinned(popup) => ("Pinned", popup),
            Self::ReasonConfirm(popup) => ("ReasonConfirm", popup),
            Self::Sessions(popup) => ("Sessions", popup),
            Self::Keys(popup) => ("Keys", popup),
            Self::PollForm(popup) => ("PollForm", popup),
            Self::PollVote(popup) => ("PollVote", popup),
            Self::Stickers(popup) => ("Stickers", popup),
            Self::Details(popup) => ("Details", popup),
            Self::Threads(popup) => ("Threads", popup),
            Self::Keywords(popup) => ("Keywords", popup),
            // Its rows are the app's list of people: it holds no name itself.
            Self::Identities(popup) => ("Identities", popup),
            Self::Doctor(popup) => ("Doctor", popup),
            Self::CrashNote(popup) => ("CrashNote", popup),
            Self::Saved(popup) => ("Saved", popup),
            Self::Collect(popup) => ("Collect", popup),
            Self::Gallery(popup) => ("Gallery", popup),
            Self::Toast(popup) => ("Toast", popup),
        };
        f.debug_tuple(name).field(popup).finish()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn login_focus_cycles() {
        let mut form = LoginForm::new(None);
        assert_eq!(form.homeserver, "matrix.org");
        form.previous();
        assert_eq!(form.focus, LoginForm::CODE_BUTTON);
        assert!(form.field_mut().is_none());
        form.next();
        form.next();
        form.field_mut().unwrap().insert("a");
        assert_eq!(form.username, "a");
    }

    #[test]
    fn a_setting_names_the_key_that_is_bound_and_none_where_there_is_none() {
        let platform = crate::platform::Platform::Terminal;
        let keys = |set: &str| {
            let config = crate::config::Config::parse(set).unwrap();
            Keymap::from_config(&config).0
        };
        // (The help has a key of its own for the messages and for the room list.)
        let help = ["global", "timeline", "sidebar"];
        for (setting, name, contexts, preset, before, after) in [
            (
                Setting::Theme,
                "cycle_theme",
                &["global"][..],
                "F3",
                "",
                " cycles this",
            ),
            (
                Setting::SearchHistory,
                "search_all",
                &["global"],
                "Ctrl-G",
                "so ",
                " finds them",
            ),
            (
                Setting::DownloadDir,
                "save",
                &["timeline"],
                "s",
                "Where ",
                " saves files",
            ),
            (
                Setting::AudioPlayer,
                "play_audio",
                &["timeline"],
                "x",
                "What ",
                " plays voice",
            ),
            (
                Setting::Keys,
                "help",
                &help,
                "F1",
                "(",
                " still opens the key overview)",
            ),
        ] {
            let hint = |key: &str| {
                let set = contexts
                    .iter()
                    .map(|context| format!("[keys.{context}]\n{name} = \"{key}\"\n"));
                setting.hint_with(platform, &keys(&set.collect::<String>()))
            };
            let hint_of_preset = setting.hint_with(platform, &keys(""));
            assert!(hint_of_preset.contains(&format!("{before}{preset}{after}")));
            assert!(hint("f9").contains(&format!("{before}F9{after}")));
            assert_eq!(hint("none"), setting.hint(), "{setting:?}");
        }
        let hint = |keys| Setting::PhoneEnter.hint_with(platform, &keys);
        assert!(hint(keys("")).contains("Alt then Enter"));
        let other = "[keys.composer]\nnewline = \"shift-enter\"";
        assert!(!hint(keys(other)).contains("Alt"));
    }

    #[test]
    fn reauth_form_keeps_identity_fixed_and_redacts_secrets() {
        let pw_target = ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        };
        let mut pw = LoginForm::reauth(pw_target, "Session expired".into());
        assert!(pw.is_reauth());
        assert!(pw.allows_password());
        assert!(!pw.allows_browser());
        assert_eq!(pw.focus, 2);
        // Fixed slots (Homeserver = 0, Account = 1) and Browser button = 4 cannot be focused.
        pw.focus_slot(0);
        assert_eq!(pw.focus, 2);
        pw.focus_slot(1);
        assert_eq!(pw.focus, 2);
        pw.focus_slot(LoginForm::BROWSER_BUTTON);
        assert_eq!(pw.focus, 2);
        // Typing edits only password; Tab cycles Password, Log in and Log out.
        pw.field_mut().unwrap().insert("secret_pw");
        assert!(!format!("{pw:?}").contains("secret_pw"));
        pw.next();
        assert_eq!(pw.focus, LoginForm::PASSWORD_BUTTON);
        assert!(pw.field_mut().is_none());
        pw.previous();
        assert_eq!(pw.focus, 2);
        assert_eq!(pw.homeserver, "https://example.org");
        assert_eq!(pw.username, "@alice:example.org");

        let browser_target = ReauthTarget {
            homeserver: "https://sso.example.org".into(),
            user_id: "@alice:sso.example.org".into(),
            device_id: "DEV2".into(),
            kind: ReauthKind::Browser,
            client_id: Some("cid-1".into()),
        };
        let mut br = LoginForm::reauth(browser_target, "Session expired".into());
        assert!(br.is_reauth());
        assert!(br.allows_browser());
        assert!(!br.allows_password());
        assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
        assert!(br.field_mut().is_none());
        br.focus_slot(2);
        assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
        // Its two buttons: the login, and "Log out".
        br.next();
        assert_eq!(br.focus, LoginForm::LOGOUT_BUTTON);
        br.next();
        assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
        br.previous();
        assert_eq!(br.focus, LoginForm::LOGOUT_BUTTON);
        br.previous();
        assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    }

    #[test]
    fn debug_output_hides_secrets() {
        let mut form = LoginForm::new(None);
        form.password.set("hunter2");
        assert!(!format!("{form:?}").contains("hunter2"));
        assert!(!format!("{:?}", form.password).contains("hunter2"));
        let mut recovery = RecoveryForm::default();
        recovery.key.set("EsTc secret");
        assert!(!format!("{:?}", recovery.key).contains("secret"));
        assert!(!format!("{:?}", Modal::Recovery(recovery)).contains("secret"));
        let command = crate::matrix::MatrixCmd::LoginPassword {
            homeserver: "example.org".into(),
            username: "alice".into(),
            password: String::from("hunter2").into(),
        };
        assert!(!format!("{command:?}").contains("hunter2"));
    }

    /// Every kind of popup, each holding recognisable private things (typed text, ids,
    /// names, paths, messages): none of them shows in `Debug`.
    /// Strings the popups of [`every_popup`] hold that no `Debug` output may show.
    const PRIVATE: &[&str] = &[
        "secret", "Secret", "alice", "Alice", "hunter2", "DEVHUSH", "/home/", "mxc:", "🐙",
    ];

    /// One popup of every kind, each holding what it would hold in use (names, ids,
    /// typed text, paths: see [`PRIVATE`]); for the privacy test and the test that
    /// draws every popup at every small size (`ui::tests`).
    pub(crate) fn every_popup() -> Vec<Modal> {
        use std::path::Path;

        use crate::model::{Message, PollAnswer, PollInfo, RoomKind, ThreadInfo};

        let typed = |text: &str| LineEdit::from(text);
        let secret = |text: &str| {
            let mut field = LineEdit::secret();
            field.set(text);
            field
        };

        let mut login = LoginForm::reauth(
            ReauthTarget {
                homeserver: "https://secret.example.org".into(),
                user_id: "@alice:secret.example.org".into(),
                device_id: "DEVHUSH".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            "The session of @alice:secret.example.org expired".into(),
        );
        login.password = secret("hunter2");
        login.error = Some("secret.example.org said no to @alice".into());
        login.browser_url = Some("https://secret.example.org/sso?alice".into());

        let recovery = RecoveryForm {
            key: secret("EsTc secret key"),
            error: Some("the key of alice is wrong".into()),
            ..RecoveryForm::default()
        };

        let mut emoji = EmojiPicker::for_reaction(0, "$secret-event:example.org".into());
        emoji.set_recent(&[
            crate::emoji::RecentEntry::Unicode {
                emoji: "🐙".into()
            },
            crate::emoji::RecentEntry::Custom {
                shortcode: "secretcat".into(),
                url: "mxc://secret.example.org/secretcat".into(),
            },
        ]);
        emoji.set_query("secret query".into());

        let settings = SettingsMenu {
            editing: Some(typed("/home/alice/secret-downloads")),
            ..SettingsMenu::default()
        };

        let mut verify = crate::verify::VerifyPopup::set_up();
        verify.password = Some(secret("hunter2"));

        let mut search = crate::app::search::SearchBar::default();
        search.query = typed("secret words");

        let mut palette = crate::palette::Palette::open_pick(
            &[crate::palette::PickItem {
                id: "!secret-room:example.org".into(),
                name: "Secret Room".into(),
                hint: Some("alice's".into()),
                category: crate::palette::Category::Room,
            }],
            crate::palette::Pick::IntoSpace {
                space_id: "!secret-space:example.org".into(),
                space_name: "Secret Space".into(),
                back: None,
            },
        );
        palette.query = typed("secret");

        let mut global = crate::app::global_search::GlobalSearch::new(1);
        global.query = typed("secret words");
        global.active_query = "secret words".into();
        global.note = Some("nothing for secret words".into());

        let mut new = crate::manage::NewPopup::new(crate::manage::Stage::Invite);
        new.user = typed("@alice:secret.example.org");
        new.dir_query = typed("#secret:example.org");
        new.room = Some(("!secret-room:example.org".into(), "Secret Room".into()));
        new.error = Some("secret.example.org refused".into());

        let info = crate::manage::InfoPopup::new(
            "!secret-room:example.org",
            "Secret Room",
            RoomKind::Room,
        );

        let user = crate::people::UserInfoPopup::new(
            "@alice:secret.example.org".into(),
            Some("!secret-room:example.org".into()),
            Some("Alice Secret".into()),
            None,
            false,
            0,
            1,
            1,
            true,
        );

        let profile = crate::matrix::OwnProfile {
            display_name: Some("Alice Secret".into()),
            avatar: Some("mxc://secret.example.org/face".into()),
            room_names: [("!secret-room:example.org".into(), Some("Alice".into()))].into(),
        };
        let own = crate::people::OwnProfilePopup::new(
            Some("@alice:secret.example.org".into()),
            Some(&profile),
        );

        let menu = crate::menu::Menu::new(
            crate::menu::Target::Room {
                id: "!secret-room:example.org".into(),
                kind: RoomKind::Room,
            },
            "Secret Room",
            vec![crate::menu::Item {
                label: "Alice Secret".into(),
                hint: "12:00".into(),
                run: None,
                confirm: None,
            }],
            crate::menu::Anchor::at(0, 0),
        )
        .unwrap();

        let mut keybinds = crate::keymap::Editor::new(&crate::keymap::Keymap::default());
        keybinds.feedback = Some((
            "Could not save /home/alice-secret/.config/matrix-rat/config.toml".into(),
            true,
        ));

        let ignored = IgnoredUsersPopup::new(&["@alice:secret.example.org".to_owned()]);

        let mut report = ReportForm::new(
            "!secret-room:example.org".into(),
            "$secret-event:example.org".into(),
            Some("@alice:secret.example.org".into()),
            "Alice Secret".into(),
            false,
        );
        report.reason.set("a secret reason");

        let pinned = PinnedPopup::open(
            "!secret-room:example.org".into(),
            "Secret Room".into(),
            true,
        );

        let mut ban = ReasonConfirmPopup::ban(
            "!secret-room:example.org".into(),
            "@alice:secret.example.org".into(),
            "Alice Secret".into(),
        );
        ban.reason.set("a secret reason");

        let sessions = crate::devices::SessionsPopup {
            stage: crate::devices::SessionStage::Rename(crate::devices::Rename {
                device_id: "DEVHUSH".into(),
                name: typed("alice's secret laptop"),
                request: None,
                error: Some("secret.example.org said no".into()),
            }),
            selected: Some("DEVHUSH".into()),
            ..crate::devices::SessionsPopup::default()
        };

        let mut export = crate::devices::ExportForm::new(Path::new("/home/alice/secret-keys.txt"));
        export.passphrase = secret("hunter2");
        let keys = crate::devices::KeysPopup {
            stage: crate::devices::KeysStage::Export(export),
            focus: None,
        };

        let poll_form =
            PollFormPopup::create("!secret-room:example.org".into(), "Secret question?");

        let poll = PollInfo {
            question: "Secret question?".into(),
            max_selections: 1,
            answers: vec![PollAnswer {
                id: "secret-answer".into(),
                text: "Secret answer".into(),
                votes: 1,
                own: true,
            }],
            ..PollInfo::default()
        };
        let poll_vote = PollVotePopup::from_poll(
            "!secret-room:example.org".into(),
            "$secret-poll:example.org".into(),
            &poll,
        );

        let catalog = EmoteCatalog {
            packs: vec![crate::matrix::EmotePack {
                id: "!secret-room:example.org".into(),
                name: "Secret Pack".into(),
                emojis: Vec::new(),
                stickers: vec![StickerItem {
                    shortcode: "secretcat".into(),
                    name: "Secret Cat".into(),
                    url: "mxc://secret.example.org/cat".into(),
                    pack_name: "Secret Pack".into(),
                    dimensions: None,
                    size: None,
                    mime: None,
                }],
                ..crate::matrix::EmotePack::default()
            }],
        };
        let stickers =
            StickerPicker::new("!secret-room:example.org".into(), "secret", &catalog, false);

        let message = Message {
            id: "secret-id".into(),
            item: Some(crate::model::ItemRef::Event(
                "$secret-event:example.org".into(),
            )),
            sender: "Alice Secret".into(),
            sender_id: Some("@alice:secret.example.org".into()),
            body: "the secret plans".into(),
            ..Message::default()
        };
        let details = crate::details::DetailsPopup::new(&message, true, true, 1);

        let threads = ThreadsPopup::new(
            "!secret-room:example.org".into(),
            "Secret Room".into(),
            1,
            vec![ThreadInfo {
                root: "$secret-root:example.org".into(),
                sender: "Alice Secret".into(),
                text: "a secret thread".into(),
                replies: 2,
                latest_sender: Some("Alice".into()),
                latest_when: Some("12:00".into()),
                unread: true,
                mine: false,
            }],
            false,
        );

        let mut keywords =
            crate::keywords::KeywordsPopup::new(Some((vec!["secretword".into()], 1)));
        keywords.input.set("another secret");

        let mut saved = crate::saved::SavedPopup::form(crate::saved::RemindForm::new(
            "!secret-room:example.org".into(),
            "$secret-event:example.org".into(),
            true,
        ));
        if let crate::saved::Stage::Remind(form) = &mut saved.stage {
            form.input.set("secret typing");
        }
        saved.put_details(crate::saved::SavedDetails {
            room_id: "!secret-room:example.org".into(),
            event_id: "$secret-event:example.org".into(),
            sender: "Alice Secret".into(),
            sender_id: Some("@alice:example.org".into()),
            snippet: "a secret text".into(),
            text: crate::saved::SavedText::Text,
        });

        let quick_react = QuickReactPopup::new(
            crate::menu::MessageRef {
                room_id: "!secret-room:example.org".into(),
                thread: None,
                id: "$secret-event:example.org".into(),
                index: 0,
                state: crate::model::SendState::Sent,
                kind: crate::model::MsgKind::Text,
                on_server: true,
                pinned: false,
            },
            crate::emoji::resolve_quick_reactions(None, crate::emoji::SkinTone::Default),
            crate::menu::Anchor::at(4, 4),
        );

        let popups = [
            Modal::Saved(saved),
            Modal::Login(login),
            Modal::Recovery(recovery),
            Modal::Emoji(emoji),
            Modal::QuickReact(quick_react),
            Modal::Settings(settings),
            Modal::Verify(verify),
            Modal::Search(search),
            Modal::Palette(palette),
            Modal::GlobalSearch(global),
            Modal::New(Box::new(new)),
            Modal::RoomInfo(Box::new(info)),
            Modal::UserInfo(Box::new(user)),
            Modal::OwnProfile(own),
            Modal::Menu(menu),
            Modal::Keybinds(keybinds),
            Modal::IgnoredUsers(ignored),
            Modal::Report(report),
            Modal::Pinned(pinned),
            Modal::ReasonConfirm(ban),
            Modal::Sessions(Box::new(sessions)),
            Modal::Keys(Box::new(keys)),
            Modal::PollForm(poll_form),
            Modal::PollVote(poll_vote),
            Modal::Stickers(stickers),
            Modal::Details(Box::new(details)),
            Modal::Threads(threads),
            Modal::Keywords(keywords),
            Modal::Identities(crate::identity::IdentitiesPopup::default()),
            Modal::Doctor(Box::new(
                crate::doctor::Popup::new(&crate::doctor::sample()),
            )),
            Modal::Collect(crate::app::collect::Popup::Archive(
                crate::app::collect::ArchivePopup {
                    room_id: "!secret-room:example.org".into(),
                    room_name: "Secret Room".into(),
                    held: Some(12),
                    selected: 0,
                    dir: "/home/alice/secret-archives".into(),
                    file_name: "Secret Room 2026-12-16.md".into(),
                    stage: crate::app::collect::ArchiveStage::Asking,
                },
            )),
            Modal::Collect(crate::app::collect::Popup::CatchUp(
                crate::app::collect::CatchUpPopup {
                    room_name: "Secret Room".into(),
                    program: "secret-summariser".into(),
                    last: None,
                    stage: crate::app::collect::CatchUpStage::Done {
                        summary: "Alice told the secret plans.\nThen nothing.".into(),
                        messages: 2,
                        cut: false,
                        of: crate::app::collect::Of::Unread,
                    },
                    lines: crate::scroll::Text::default(),
                },
            )),
            Modal::Gallery(Box::new(crate::gallery::GalleryPopup::new(
                "!secret-room:example.org".into(),
                "Secret Room".into(),
                [
                    ("$secret-picture:example.org", crate::gallery::Kind::Picture),
                    ("$secret-file:example.org", crate::gallery::Kind::File),
                ]
                .into_iter()
                .enumerate()
                .map(|(at, (id, kind))| crate::gallery::Item {
                    id: id.into(),
                    kind,
                    name: "the secret plans.png".into(),
                    size: Some(123_456),
                    sender: "Alice Secret".into(),
                    sent_at: Some(1_800_000_000_000 + at as u64),
                    time: "12:00".into(),
                    date: Some(jiff::civil::date(2027, 1, 15)),
                    day: "Yesterday".into(),
                    image: None,
                    file: None,
                })
                .collect(),
                crate::gallery::Walk::Start,
            ))),
            Modal::Toast(ToastPopup::unasked(
                "alice said a secret thing that did not fit on one row",
            )),
            Modal::CrashNote(CrashNotePopup::new(
                crate::crash::CrashNote::parse(&crate::crash::format_note(
                    crate::platform::Platform::Terminal,
                    crate::crash::CrashPart::Ui,
                    Some("717c556 (release)"),
                    Some("x86_64-unknown-linux-gnu"),
                    Some("engine/src/ui/timeline.rs"),
                    Some(412),
                    Some(1_797_430_925),
                ))
                .expect("valid crash note fixture"),
            )),
        ];
        // A new kind of popup is added above: the names here are all there are.
        let kinds: std::collections::BTreeSet<&str> = popups.iter().map(kind).collect();
        assert_eq!(kinds.len(), KINDS, "a kind of popup is missing");
        popups.into()
    }

    /// How many kinds of popup [`kind`] names.
    const KINDS: usize = 34;

    /// The kind of `modal`, matched without a wildcard: a new kind breaks the build here
    /// until [`every_popup`] has one of it (and [`KINDS`] counts it).
    fn kind(modal: &Modal) -> &'static str {
        match modal {
            Modal::Login(_) => "Login",
            Modal::Recovery(_) => "Recovery",
            Modal::Emoji(_) => "Emoji",
            Modal::QuickReact(_) => "QuickReact",
            Modal::Settings(_) => "Settings",
            Modal::Verify(_) => "Verify",
            Modal::Search(_) => "Search",
            Modal::Palette(_) => "Palette",
            Modal::GlobalSearch(_) => "GlobalSearch",
            Modal::New(_) => "New",
            Modal::RoomInfo(_) => "RoomInfo",
            Modal::UserInfo(_) => "UserInfo",
            Modal::OwnProfile(_) => "OwnProfile",
            Modal::Menu(_) => "Menu",
            Modal::Keybinds(_) => "Keybinds",
            Modal::IgnoredUsers(_) => "IgnoredUsers",
            Modal::Report(_) => "Report",
            Modal::Pinned(_) => "Pinned",
            Modal::ReasonConfirm(_) => "ReasonConfirm",
            Modal::Sessions(_) => "Sessions",
            Modal::Keys(_) => "Keys",
            Modal::PollForm(_) => "PollForm",
            Modal::PollVote(_) => "PollVote",
            Modal::Stickers(_) => "Stickers",
            Modal::Details(_) => "Details",
            Modal::Threads(_) => "Threads",
            Modal::Keywords(_) => "Keywords",
            Modal::Identities(_) => "Identities",
            Modal::Doctor(_) => "Doctor",
            Modal::Saved(_) => "Saved",
            Modal::Collect(_) => "Collect",
            Modal::Gallery(_) => "Gallery",
            Modal::Toast(_) => "Toast",
            Modal::CrashNote(_) => "CrashNote",
        }
    }

    #[test]
    fn no_popup_shows_what_it_holds_in_debug() {
        for popup in &every_popup() {
            let shown = format!("{popup:?}");
            for private in PRIVATE {
                assert!(!shown.contains(private), "{private} in {shown}");
            }
        }
    }

    #[test]
    fn picker_navigation_stays_in_bounds() {
        let mut picker = EmojiPicker::default();
        picker.step(-1);
        assert_eq!(picker.selected, 0);
        picker.step(-(picker.columns as isize));
        assert_eq!(picker.selected, 0);
        picker.step(picker.columns as isize);
        assert_eq!(picker.selected, picker.columns);
        picker.set_query("rat".into());
        assert_eq!(picker.selected, 0);
        assert!(picker.is_searching());
        assert!(picker.sections().is_empty());
        assert_eq!(
            picker.selected(),
            Some(Pick::Unicode(emojis::get("🐀").unwrap()))
        );
        picker.step(1_000_000);
        assert_eq!(picker.selected, 0);
        picker.set_query("zzzzqqqq".into());
        picker.step(1);
        assert!(picker.selected().is_none());
        picker.scroll_by(5);
        assert_eq!(picker.scroll, 0);
    }

    #[test]
    fn the_picker_offers_custom_emoji_grouped_by_pack_with_section_headers() {
        let emoji = |code: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: None,
            pack_name: "Blobs".into(),
        };
        let catalog = EmoteCatalog {
            packs: vec![crate::matrix::EmotePack {
                id: "user".into(),
                name: "Blobs".into(),
                room_id: Some("!r:example.org".into()),
                state_key: Some("blobs_key".into()),
                is_enabled_globally: true,
                emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                    .map(emoji)
                    .to_vec(),
                stickers: Vec::new(),
            }],
        };
        let mut picker = EmojiPicker::for_reaction(0, "$m".into());
        picker.set_custom(&catalog);
        // Pack section header comes first, then 4 custom emoji, then SMILEYS & EMOTION header.
        let sec0 = &picker.sections()[0];
        assert_eq!(sec0.category, crate::emoji::EmojiCategory::Custom);
        assert_eq!(sec0.title, "BLOBS");
        assert!(sec0.is_custom_pack);
        assert_eq!(sec0.range, 0..4);
        assert_eq!(
            picker.section_global_target(0),
            Some(("!r:example.org", "blobs_key", true))
        );
        let custom: Vec<&str> = (0..4)
            .map(|at| picker.custom_at(at).unwrap().shortcode.as_str())
            .collect();
        assert_eq!(custom, ["blob", "blobcat", "partyblob", "blobwave"]);
        assert!(matches!(picker.results[4], Pick::Unicode(_)));
        assert_eq!(
            picker.sections()[1].category,
            crate::emoji::EmojiCategory::SmileysAndEmotion
        );
        assert_eq!(picker.sections()[1].title, "SMILEYS & EMOTION");

        // Row 0 = BLOBS header, rows 1-2 = 3 custom + 1 custom, row 3 = SMILEYS header, row 4 = Unicode.
        assert_eq!(picker.cell_of(0), Some((1, 0, CUSTOM_CELL)));
        assert_eq!(picker.cell_of(2), Some((1, 28, CUSTOM_CELL)));
        assert_eq!(picker.cell_of(3), Some((2, 0, CUSTOM_CELL)));
        assert_eq!(picker.cell_of(4), Some((4, 0, EMOJI_CELL)));
        let cells = picker.cells(1..3);
        assert_eq!(cells.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 1, 2, 3]);

        // Down/Up skip section header rows cleanly while keeping the column goal (`2 * 14 = 28`).
        picker.selected = 2;
        picker.step_rows(1);
        assert_eq!(picker.selected, 3);
        picker.step_rows(1);
        assert_eq!(picker.selected, 13);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 3);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 2);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 2);

        // Typed: flat fuzzy-ranked search with custom emoji first.
        picker.set_query("blob".into());
        assert!(picker.is_searching());
        assert!(picker.sections().is_empty());
        let found: Vec<&str> = (0..4)
            .map(|at| picker.custom_at(at).unwrap().shortcode.as_str())
            .collect();
        assert_eq!(found, ["blob", "blobcat", "blobwave", "partyblob"]);
        // Clearing search returns cleanly to the continuous sectioned list.
        picker.set_query(String::new());
        assert!(!picker.is_searching());
        assert!(!picker.sections().is_empty());
        // The same packs again change nothing; toggling global updates both targets and headers.
        picker.selected = 2;
        picker.set_global_enabled("!r:example.org", "blobs_key", false);
        assert_eq!(
            picker.section_global_target(0),
            Some(("!r:example.org", "blobs_key", false))
        );
        picker.set_custom(&catalog);
        assert_eq!(picker.selected, 2);
        // Debug never leaks IDs, pack names, shortcodes, queries, or skin tone variants.
        picker.set_skin_tone(crate::emoji::SkinTone::MediumDark);
        picker.set_query("partyb".into());
        let debug = format!("{picker:?} {:?}", Modal::Emoji(picker.clone()));
        for secret in [
            "example.org",
            "blob",
            "Blobs",
            "blobs_key",
            "$m",
            "partyb",
            "MediumDark",
        ] {
            assert!(!debug.contains(secret), "{secret} leaked in {debug}");
        }
        assert!(debug.contains("skin_tone_set: true"), "{debug}");
        picker.set_custom(&EmoteCatalog::default());
        assert!(picker.custom.is_empty());
        assert!(picker.results.iter().all(|p| matches!(p, Pick::Unicode(_))));
    }

    #[test]
    fn packs_arriving_while_the_picker_is_open_leave_the_selection_on_its_emoji() {
        let emoji = |code: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: None,
            pack_name: "Blobs".into(),
        };
        let pack = |id: &str, name: &str, codes: &[&str]| crate::matrix::EmotePack {
            id: id.into(),
            name: name.into(),
            emojis: codes
                .iter()
                .map(|code| CustomEmoji {
                    pack_name: name.into(),
                    ..emoji(code)
                })
                .collect(),
            stickers: Vec::new(),
            ..crate::matrix::EmotePack::default()
        };
        let mut picker = EmojiPicker::default();
        picker.step_rows(5);
        picker.step(3);
        picker.scroll = 4;
        let before = picker.selected();
        let top_before = match picker.grid_layout()[picker.scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected item row"),
        };
        picker.set_custom(&EmoteCatalog {
            packs: vec![pack(
                "p1",
                "Blobs",
                &["blob", "blobcat", "partyblob", "blobwave"],
            )],
        });
        assert_eq!(picker.selected(), before);
        // Blobs inserts 3 rows above SMILEYS (header + 3 custom + 1 custom), so scroll
        // shifts from 4 to 7 to keep the exact same top visible emoji row.
        assert_eq!(picker.scroll, 7);
        let top_after = match picker.grid_layout()[picker.scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected item row"),
        };
        assert_eq!(top_after, top_before);

        // A custom emoji stays selected as another pack comes in before it.
        // Simulate a frame having drawn (clearing the pending `reveal` from `step_rows(5)`),
        // then move selection off-screen while scrolled at row 7.
        picker.reveal = false;
        picker.selected = 1;
        let blobcat = picker.custom_at(1).unwrap().clone();
        picker.set_custom(&EmoteCatalog {
            packs: vec![
                pack("p0", "Rats", &["ratwave", "ratparty"]),
                pack("p1", "Blobs", &["blob", "blobcat", "partyblob", "blobwave"]),
            ],
        });
        assert_eq!(picker.custom_at(picker.selected), Some(&blobcat));
        // Rats inserts 2 rows (header + 2 custom) above Blobs and SMILEYS.
        assert_eq!(picker.scroll, 9);
        assert!(!picker.reveal);
        // One that is gone leaves the selection where it was.
        picker.set_custom(&EmoteCatalog {
            packs: vec![pack("p0", "Rats", &["ratwave", "ratparty", "blob"])],
        });
        assert_eq!(picker.selected, 3);
    }

    #[test]
    fn set_custom_preserves_section_scroll_reveal_and_target_headers() {
        use crate::emoji::{EmojiCategory, RecentEntry};
        let emoji = |code: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: None,
            pack_name: "Blobs".into(),
        };
        let catalog = EmoteCatalog {
            packs: vec![crate::matrix::EmotePack {
                id: "p1".into(),
                name: "Blobs".into(),
                emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                    .map(emoji)
                    .to_vec(),
                stickers: Vec::new(),
                ..crate::matrix::EmotePack::default()
            }],
        };

        // 1. Selecting a recent emoji inside PEOPLE & BODY keeps selection, tab, and
        //    scroll inside PEOPLE & BODY (never jumping back to RECENT) when packs arrive.
        let mut picker = EmojiPicker::open(
            None,
            &[RecentEntry::Unicode {
                emoji: "👋".into()
            }],
            &EmoteCatalog::default(),
            crate::emoji::SkinTone::Default,
        );
        let people_sec = picker
            .sections()
            .iter()
            .position(|s| s.category == EmojiCategory::PeopleAndBody)
            .unwrap();
        let wave = emojis::get("👋").unwrap();
        let wave_in_people = picker.sections()[people_sec]
            .range
            .clone()
            .find(|&idx| picker.results[idx] == Pick::Unicode(wave))
            .expect("👋 in PEOPLE & BODY");
        picker.set_category(EmojiCategory::PeopleAndBody);
        picker.selected = wave_in_people;
        picker.reveal = true;
        let layout_before = picker.grid_layout();
        let wave_row = layout_before
            .iter()
            .position(|row| match row.kind {
                GridRowKind::Items { start, end, .. } => (start..end).contains(&wave_in_people),
                GridRowKind::Header(_) => false,
            })
            .unwrap();
        picker.scroll = wave_row;
        let top_before = match layout_before[picker.scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected item row"),
        };

        picker.set_custom(&catalog);
        assert_eq!(picker.selected(), Some(Pick::Unicode(wave)));
        assert!(!picker.is_recent(picker.selected));
        assert_eq!(
            picker.section_of_result(picker.selected).unwrap().category,
            EmojiCategory::PeopleAndBody
        );
        assert_eq!(picker.category, EmojiCategory::PeopleAndBody);
        assert_eq!(picker.scroll, wave_row + 3);
        let top_after = match picker.grid_layout()[picker.scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected item row"),
        };
        assert_eq!(top_after, top_before);

        // 2. After wheel-scrolling away while selection stays at index 0, arriving packs
        //    do NOT set `reveal = true` or snap back to row 0.
        let mut picker = EmojiPicker::default();
        assert_eq!(picker.selected, 0);
        picker.scroll_by(6);
        assert!(!picker.reveal);
        let old_scroll = picker.scroll;
        let top_before = match picker.grid_layout()[old_scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected item row"),
        };
        picker.set_custom(&catalog);
        assert!(!picker.reveal, "wheel-scrolled view must not snap back");
        assert_eq!(picker.scroll, old_scroll + 3);
        let top_after = match picker.grid_layout()[picker.scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected item row"),
        };
        assert_eq!(top_after, top_before);

        // 2b. Arrow key (setting `reveal = true` while selection is off-screen) + arriving
        //     pack in the same frame preserves `reveal == true` and syncs category from
        //     selection instead of scroll.
        let mut picker = EmojiPicker::default();
        let initial_cat = picker.category;
        picker.scroll_by(40);
        assert_ne!(picker.category, initial_cat);
        // Simulate arrow key marking reveal pending while selection stays at index 0.
        picker.reveal = true;
        picker.set_custom(&catalog);
        assert!(
            picker.reveal,
            "pending reveal from arrow key must survive arriving packs"
        );
        assert_eq!(
            picker.category, initial_cat,
            "category must sync from selection when reveal is pending"
        );

        // 3. When CUSTOM rows are inserted above SMILEYS, scroll advances by the exact
        //    height of the inserted rows so the same top emoji stays at row 0 of viewport.
        let mut picker = EmojiPicker::default();
        picker.scroll_by(3);
        let old_scroll = picker.scroll;
        let smiley_top = match picker.grid_layout()[old_scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected SMILEYS item row"),
        };
        picker.set_custom(&catalog);
        assert_eq!(picker.scroll, old_scroll + 3);
        let new_top = match picker.grid_layout()[picker.scroll].kind {
            GridRowKind::Items { start, .. } => picker.results[start],
            GridRowKind::Header(_) => panic!("expected SMILEYS item row"),
        };
        assert_eq!(new_top, smiley_top);

        // 4. When custom emojis are identical except a legacy pack becomes a stable
        //    `m.room.image_pack`, headers refresh so `[○ all rooms]` appears; flipping
        //    only `is_enabled_globally` updates in place without refiltering.
        let mut picker = EmojiPicker::open(None, &[], &catalog, crate::emoji::SkinTone::Default);
        assert_eq!(picker.section_global_target(0), None);
        let stable = EmoteCatalog {
            packs: vec![crate::matrix::EmotePack {
                id: "p1".into(),
                name: "Blobs".into(),
                room_id: Some("!r:example.org".into()),
                state_key: Some("blobs_key".into()),
                is_enabled_globally: false,
                emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                    .map(emoji)
                    .to_vec(),
                stickers: Vec::new(),
            }],
        };
        let count_before = picker.refilter_count();
        picker.set_custom(&stable);
        assert_eq!(
            picker.section_global_target(0),
            Some(("!r:example.org", "blobs_key", false))
        );
        assert_eq!(picker.refilter_count(), count_before + 1);

        let mut enabled = stable.clone();
        enabled.packs[0].is_enabled_globally = true;
        picker.set_custom(&enabled);
        assert_eq!(
            picker.section_global_target(0),
            Some(("!r:example.org", "blobs_key", true))
        );
        assert_eq!(picker.refilter_count(), count_before + 1);
    }

    #[test]
    fn up_and_down_keep_their_column_across_short_and_wide_rows_and_pages_stop_at_the_ends() {
        let emoji = |code: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: None,
            pack_name: "Blobs".into(),
        };
        let catalog = EmoteCatalog {
            packs: vec![crate::matrix::EmotePack {
                id: "user".into(),
                name: "Blobs".into(),
                emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                    .map(emoji)
                    .to_vec(),
                stickers: Vec::new(),
                ..crate::matrix::EmotePack::default()
            }],
        };
        let mut picker = EmojiPicker::for_reaction(0, "$m".into());
        picker.set_custom(&catalog);
        let row_of = |picker: &EmojiPicker| picker.cell_of(picker.selected).unwrap().0;

        // From column 2 of the first custom row down through the 1-item row into Unicode.
        picker.selected = 2;
        picker.step_rows(1);
        assert_eq!(picker.selected, 3);
        picker.step_rows(1);
        // Column x = 2 * CUSTOM_CELL = 28 -> Unicode cell at index 9 (x = 27..30).
        assert_eq!(picker.selected, 4 + 9);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 3);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 2);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 2);

        // From narrow cell into wide cell and back keeps column goal.
        picker.selected = 4 + 2;
        picker.goal = None;
        picker.step_rows(-1);
        assert_eq!(picker.selected, 3);
        picker.step_rows(1);
        assert_eq!(picker.selected, 4 + 2);

        // After sideways step, goal resets.
        picker.step(1);
        picker.step_rows(-1);
        assert_eq!(picker.selected, 3);
        picker.step_rows(1);
        assert_eq!(picker.selected, 4 + 3);

        // Clamping at first and last item rows.
        picker.step_rows(-1_000);
        assert_eq!(picker.selected, 0);
        picker.step_rows(1_000);
        assert_eq!(row_of(&picker), picker.grid_rows() - 1);
    }

    #[test]
    fn continuous_sections_scroll_spy_skin_tone_and_pack_subsections() {
        use crate::emoji::{EmojiCategory, RecentEntry, SkinTone};

        let recent = vec![
            RecentEntry::Unicode {
                emoji: "👍".to_owned(),
            },
            RecentEntry::Unicode {
                // Same base emoji with a different tone deduplicates under active SkinTone.
                emoji: "👍🏽".to_owned(),
            },
            RecentEntry::Unicode {
                emoji: "🚀".to_owned(),
            },
            RecentEntry::Custom {
                shortcode: "partyblob".to_owned(),
                url: "mxc://example.org/partyblob".to_owned(),
            },
            RecentEntry::Custom {
                shortcode: "gone".to_owned(),
                url: "mxc://example.org/gone".to_owned(),
            },
        ];
        let custom_emoji = |code: &str, pack: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: None,
            pack_name: pack.into(),
        };
        let catalog = EmoteCatalog {
            packs: vec![
                crate::matrix::EmotePack {
                    id: "p1".into(),
                    name: "Blobs".into(),
                    room_id: Some("!r1:example.org".into()),
                    state_key: Some("k1".into()),
                    is_enabled_globally: true,
                    emojis: vec![
                        custom_emoji("blob", "Blobs"),
                        custom_emoji("partyblob", "Blobs"),
                    ],
                    stickers: Vec::new(),
                },
                crate::matrix::EmotePack {
                    id: "p2".into(),
                    name: "Cats".into(),
                    emojis: vec![custom_emoji("catjam", "Cats")],
                    stickers: Vec::new(),
                    ..crate::matrix::EmotePack::default()
                },
            ],
        };

        // Without custom or recent, tabs are only the 9 Unicode groups (no "All").
        let mut plain = EmojiPicker::default();
        assert_eq!(plain.categories(), &EmojiCategory::UNICODE);
        assert!(!plain.categories().contains(&EmojiCategory::Recent));
        assert!(!plain.categories().contains(&EmojiCategory::Custom));
        plain.set_category(EmojiCategory::Flags);
        plain.step_category(1);
        assert_eq!(plain.category, EmojiCategory::SmileysAndEmotion);
        plain.set_category(EmojiCategory::Custom);
        assert_eq!(plain.category, EmojiCategory::SmileysAndEmotion);

        // With recent + 2 custom packs + Medium skin tone:
        let mut picker = EmojiPicker::open(None, &recent, &catalog, SkinTone::Medium);
        assert_eq!(picker.categories()[0], EmojiCategory::Recent);
        assert_eq!(picker.categories()[1], EmojiCategory::Custom);
        // 👍 and 👍🏽 collapse into one 👍🏽 in RECENT, followed by 🚀 and :partyblob:.
        assert_eq!(picker.recent_len(), 3);
        assert_eq!(picker.results[0], Pick::Unicode(emojis::get("👍🏽").unwrap()));
        assert_eq!(picker.results[1], Pick::Unicode(emojis::get("🚀").unwrap()));
        assert_eq!(picker.custom_at(2).unwrap().shortcode, "partyblob");
        assert!(picker.is_recent(2));
        // Custom packs appear as separate subsections in catalog order.
        assert_eq!(picker.sections()[0].title, "RECENT");
        assert_eq!(picker.sections()[1].title, "BLOBS");
        assert!(picker.sections()[1].pack_target.is_some());
        assert_eq!(picker.sections()[2].title, "CATS");
        assert!(picker.sections()[2].pack_target.is_none());
        // Recent items still appear in their standard category sections below.
        let partyblob_count = (0..picker.results.len())
            .filter(|&i| {
                picker
                    .custom_at(i)
                    .is_some_and(|c| c.shortcode == "partyblob")
            })
            .count();
        assert_eq!(partyblob_count, 2);
        let thumbs_count = picker
            .results
            .iter()
            .filter(|&&p| p == Pick::Unicode(emojis::get("👍🏽").unwrap()))
            .count();
        assert_eq!(thumbs_count, 2);

        // Tab jump selects the section's first item and scrolls its header to the top;
        // clearing a search restores continuous sections.
        picker.set_query("cat".into());
        assert!(picker.is_searching());
        picker.set_category(EmojiCategory::AnimalsAndNature);
        assert!(!picker.is_searching());
        assert_eq!(picker.category, EmojiCategory::AnimalsAndNature);
        assert!(matches!(
            picker.selected(),
            Some(Pick::Unicode(e)) if e.group() == emojis::Group::AnimalsAndNature
        ));
        // Scrolling down updates active tab via scroll-spy.
        picker.scroll_by(40);
        assert_ne!(picker.category, EmojiCategory::Recent);
        // Switching skin tone live updates Unicode results everywhere.
        picker.set_skin_tone(SkinTone::Dark);
        assert_eq!(picker.results[0], Pick::Unicode(emojis::get("👍🏿").unwrap()));
        // If custom packs disappear, Custom tab vanishes cleanly.
        picker.set_custom(&EmoteCatalog::default());
        assert!(!picker.categories().contains(&EmojiCategory::Custom));
    }

    #[test]
    fn moderation_modals_redact_debug_and_navigate_cleanly() {
        let mut pinned =
            PinnedPopup::open("!room123:example.org".into(), "Secret Room".into(), true);
        pinned.set_items(
            vec![
                crate::model::PinnedMessage {
                    event_id: "$ev1:example.org".into(),
                    sender: "Alice".into(),
                    sender_id: Some("@alice:example.org".into()),
                    day: "Today".into(),
                    date: None,
                    time: "12:00".into(),
                    snippet: "classified launch codes".into(),
                    redacted: false,
                    undecryptable: false,
                    ignored: false,
                },
                crate::model::PinnedMessage {
                    event_id: "$ev2:example.org".into(),
                    sender: "Bob".into(),
                    sender_id: Some("@bob:example.org".into()),
                    day: "Today".into(),
                    date: None,
                    time: "12:05".into(),
                    snippet: "secret follow-up".into(),
                    redacted: true,
                    undecryptable: false,
                    ignored: false,
                },
            ],
            None,
        );
        assert_eq!(pinned.selected_item().unwrap().event_id, "$ev1:example.org");
        pinned.point_at(1);
        assert_eq!(pinned.selected_item().unwrap().event_id, "$ev2:example.org");
        pinned.point_at(0);
        pinned.remove_event("$ev1:example.org");
        assert_eq!(pinned.items.len(), 1);
        assert!(pinned.selected_item().is_none());
        let (place, guard) = (&mut pinned.place, &mut pinned.guard);
        place.go(Move::Down, pinned.items.len(), Some(guard));
        assert_eq!(pinned.selected_item().unwrap().event_id, "$ev2:example.org");

        let mut redact = ReasonConfirmPopup::redact(
            "!room123:example.org".into(),
            crate::model::ItemRef::Event("$ev1:example.org".into()),
            "Alice".into(),
            "classified launch codes".into(),
        );
        redact.reason.set("top secret reason");
        assert!(redact.on_reason());
        redact.step(1);
        assert!(redact.on_submit());
        redact.flip_button();
        assert!(redact.on_cancel());
        redact.focus_reason();
        assert!(redact.on_reason());

        let mut ban = ReasonConfirmPopup::ban(
            "!room123:example.org".into(),
            "@bob:example.org".into(),
            "Bob".into(),
        );
        ban.reason.set("private ban reason");
        let kick = ReasonConfirmPopup::kick(
            "!room123:example.org".into(),
            "@bob:example.org".into(),
            "Bob".into(),
        )
        .with_reason("private kick reason");
        let unban = ReasonConfirmPopup::unban(
            "!room123:example.org".into(),
            "@bob:example.org".into(),
            "Bob".into(),
        );

        let debug = format!(
            "{pinned:?} {:?} {redact:?} {ban:?} {kick:?} {unban:?}",
            pinned.items[0]
        );
        for secret in [
            "Secret",
            "$ev1",
            "$ev2",
            "Alice",
            "alice",
            "Bob",
            "bob",
            "classified",
            "launch",
            "follow-up",
            "top secret",
            "private ban",
            "private kick",
        ] {
            assert!(!debug.contains(secret), "{secret} leaked in {debug}");
        }
    }

    #[test]
    fn emoji_picker_open_populates_once_for_compose_and_reaction() {
        use crate::emoji::RecentEntry;
        use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};

        let catalog = EmoteCatalog {
            packs: vec![EmotePack {
                id: "p".into(),
                name: "Pack".into(),
                emojis: vec![CustomEmoji {
                    shortcode: "blobcat".into(),
                    url: "mxc://example.org/blobcat".into(),
                    body: None,
                    pack_name: "Pack".into(),
                }],
                stickers: Vec::new(),
                ..EmotePack::default()
            }],
        };
        let recent = vec![
            RecentEntry::Unicode {
                emoji: "🚀".to_owned(),
            },
            RecentEntry::Custom {
                shortcode: "blobcat".to_owned(),
                url: "mxc://example.org/blobcat".to_owned(),
            },
        ];

        let react = EmojiPicker::open(
            Some((0, "$ev".into())),
            &recent,
            &catalog,
            crate::emoji::SkinTone::Default,
        );
        assert_eq!(react.refilter_count(), 1);
        assert_eq!(react.recent_len(), 2);
        assert_eq!(react.custom.len(), 1);
        assert_eq!(react.selected, 0);

        let compose = EmojiPicker::open(None, &recent, &catalog, crate::emoji::SkinTone::Default);
        assert_eq!(compose.refilter_count(), 1);
        assert_eq!(compose.recent_len(), 2);
        assert_eq!(compose.custom.len(), 1);
        assert_eq!(compose.selected, 0);
        assert_eq!(
            compose.results[0],
            Pick::Unicode(emojis::get("🚀").unwrap())
        );
        assert_eq!(compose.results[1], Pick::Custom(0));
    }

    #[test]
    fn quick_react_popup_steps_wraps_and_redacts_debug() {
        let mut qr = QuickReactPopup::new(
            crate::menu::MessageRef {
                room_id: "!secret-room:example.org".into(),
                thread: None,
                id: "$secret-msg:example.org".into(),
                index: 0,
                state: crate::model::SendState::Sent,
                kind: crate::model::MsgKind::Text,
                on_server: true,
                pinned: false,
            },
            crate::emoji::resolve_quick_reactions(None, crate::emoji::SkinTone::Default),
            crate::menu::Anchor::at(4, 4),
        );
        assert_eq!(qr.more_index(), 7);
        assert_eq!(qr.selected_emoji().map(Emoji::as_str), Some("👍"));
        qr.step(-1);
        assert_eq!(qr.selected, 7);
        assert!(qr.selected_emoji().is_none());
        qr.step(1);
        assert_eq!(qr.selected, 0);
        let dbg = format!("{qr:?}");
        for secret in ["!secret-room", "$secret-msg", "👍", "❤️"] {
            assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
        }
    }
}
