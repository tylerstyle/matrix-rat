//! The host environment the engine runs in: a terminal, or a browser.
//!
//! Natively the platform is always [`Platform::Terminal`]. The browser shell sets
//! [`Platform::Browser`] at start (`App::set_platform`), which hides actions and
//! settings the browser cannot carry out and adjusts the wording of those it handles
//! differently.
//!
//! The lists of hidden actions and settings live in this one module so the palette,
//! the help, the menus, the key-bindings editor, the settings menu and the inventory
//! tests all share a single source of truth.

use crate::action::Action;
use crate::modal::Setting;

/// Where the app runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Platform {
    /// Native terminal application (default).
    #[default]
    Terminal,
    /// Web application running in a browser tab or installed app.
    Browser,
}

impl Platform {
    /// True when running in a browser.
    pub fn is_browser(self) -> bool {
        matches!(self, Self::Browser)
    }

    /// Whether room key export/import to and from local files is available on this
    /// platform (`docs/developers/WEB-PHASE-2.md` §4). False on [`Platform::Browser`], where the
    /// SDK has no file export/import and keys come from key backup.
    pub fn has_key_files(self) -> bool {
        !self.is_browser()
    }

    /// Whether a key that is held down is always told from one that is pressed again
    /// ([`crate::input::KeyEventKind::Repeat`]). The browser says so of each `keydown`. Most
    /// terminals say it of none, and the others only if they are asked for more than the app
    /// asks for (`KeyboardEnhancementFlags` in `shell/terminal/modes.rs`).
    pub fn tells_held_keys(self) -> bool {
        self.is_browser()
    }
}

/// Why room key export and import are greyed out in the browser
/// (`docs/developers/WEB-PHASE-2.md` §4).
pub const BROWSER_KEYS_UNAVAILABLE: &str =
    "Not available in the browser: use the terminal app or another client";

/// The 13 actions hidden on [`Platform::Browser`] (`docs/developers/WEB-PHASE-2.md` §3; since
/// 1.4 the page plays voice and audio messages itself, so playing, pausing and seeking
/// are offered there). Kept in one place so the palette, the help, the menus, the
/// key-bindings editor and the inventory tests cannot drift apart.
pub(crate) const BROWSER_HIDDEN_ACTIONS: [Action; 13] = [
    Action::Quit,
    Action::Suspend,
    Action::ComposeInEditor,
    Action::PastePicture,
    Action::RecordVoice,
    Action::PlayVoiceNote,
    Action::Transcribe,
    Action::TranscribeAgain,
    Action::Translate,
    Action::TranslateAgain,
    Action::CatchUp,
    Action::SearchEverywhere,
    Action::OpenExternal,
];

/// The 11 settings rows hidden on [`Platform::Browser`] (`docs/developers/WEB-PHASE-2.md` §3).
/// Kept in one place so the settings menu, the command palette and the tests share
/// the same list.
pub(crate) const BROWSER_HIDDEN_SETTINGS: [Setting; 11] = [
    Setting::Mouse,
    Setting::SearchHistory,
    Setting::DownloadDir,
    Setting::AudioPlayer,
    Setting::AudioRecorder,
    Setting::TranscribeCommand,
    Setting::TranscribeModel,
    Setting::TranslateCommand,
    Setting::TranslateLanguage,
    Setting::KeepNotes,
    Setting::SummaryCommand,
];

/// The settings rows only the browser offers (`docs/developers/WEB-PHASE-3.md`, "Enter on phones",
/// "Text size by pinching", "Record voice messages", `Connection`, "Notifications when
/// closed"): absent from the terminal's settings menu, palette and help; a value of one
/// in a native configuration file is read and ignored there.
pub(crate) const BROWSER_ONLY_SETTINGS: [Setting; 5] = [
    Setting::PhoneEnter,
    Setting::TextSize,
    Setting::RecordVoice,
    Setting::Connection,
    Setting::PushWhenClosed,
];

/// The 1 action offered only on [`Platform::Browser`] (service worker update reload).
pub(crate) const BROWSER_ONLY_ACTIONS: [Action; 1] = [Action::ApplyUpdate];

/// What `action` is called on `platform`: in the browser its own words where they
/// differ ([`browser_description`]), else `description` (the key map's). The help, the
/// key-bindings editor and the doctor all say it so.
pub(crate) fn action_description(
    platform: Platform,
    action: Action,
    description: &'static str,
) -> &'static str {
    platform
        .is_browser()
        .then(|| browser_description(action))
        .flatten()
        .unwrap_or(description)
}

/// What `action` is called in the browser, where its words differ: the page's own
/// player pauses and seeks, no mpv is needed.
fn browser_description(action: Action) -> Option<&'static str> {
    use crate::action::Dir;
    [
        (Action::PauseAudio, "Pause or resume audio"),
        (Action::SeekAudio(Dir::Left), "Audio back 5 s"),
        (Action::SeekAudio(Dir::Right), "Audio forward 5 s"),
    ]
    .into_iter()
    .find_map(|(which, words)| (which == action).then_some(words))
}

impl Action {
    /// Whether this action is offered on `platform`.
    pub fn available_on(self, platform: Platform) -> bool {
        if let Action::Setting(setting) = self {
            return setting.available_on(platform);
        }
        // (No key can be bound to it, so it is not among those listed below.) The browser
        // app would have to log in on an IndexedDB store from the start.
        if self == Action::LoginQr {
            return !platform.is_browser();
        }
        match platform {
            Platform::Terminal => !BROWSER_ONLY_ACTIONS.contains(&self),
            Platform::Browser => !BROWSER_HIDDEN_ACTIONS.contains(&self),
        }
    }

    /// Like [`Self::available_on`], also exposing [`Action::RecordVoice`] and
    /// [`Action::PlayVoiceNote`] on [`Platform::Browser`] when the opt-in
    /// `"Record voice messages"` setting is on and supported by the browser.
    pub fn available_with_voice(self, platform: Platform, browser_voice: bool) -> bool {
        if browser_voice
            && platform.is_browser()
            && matches!(self, Action::RecordVoice | Action::PlayVoiceNote)
        {
            return true;
        }
        self.available_on(platform)
    }
}

impl Setting {
    /// Whether this setting row is offered on `platform`.
    pub fn available_on(self, platform: Platform) -> bool {
        match platform {
            Platform::Terminal => !BROWSER_ONLY_SETTINGS.contains(&self),
            Platform::Browser => !BROWSER_HIDDEN_SETTINGS.contains(&self),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Dir;
    use crate::keymap::ACTIONS;

    #[test]
    fn hidden_lists_are_unique_and_known() {
        assert_eq!(BROWSER_HIDDEN_ACTIONS.len(), 13);
        // The page plays voice and audio messages (since 1.4).
        for action in [
            Action::PlayAudio,
            Action::PauseAudio,
            Action::SeekAudio(Dir::Left),
            Action::SeekAudio(Dir::Right),
        ] {
            assert!(action.available_on(Platform::Browser), "{action:?}");
        }
        // Their words there name no mpv.
        for action in [
            Action::PauseAudio,
            Action::SeekAudio(Dir::Left),
            Action::SeekAudio(Dir::Right),
        ] {
            let words = browser_description(action).unwrap();
            assert!(!words.contains("mpv"), "{words}");
        }
        assert_eq!(browser_description(Action::PlayAudio), None);
        assert_eq!(
            action_description(Platform::Browser, Action::PauseAudio, "Pause (mpv)"),
            "Pause or resume audio"
        );
        assert_eq!(
            action_description(Platform::Terminal, Action::PauseAudio, "Pause (mpv)"),
            "Pause (mpv)"
        );
        assert_eq!(
            action_description(Platform::Browser, Action::PlayAudio, "Play"),
            "Play"
        );
        for (i, action) in BROWSER_HIDDEN_ACTIONS.iter().enumerate() {
            assert!(
                !BROWSER_HIDDEN_ACTIONS[..i].contains(action),
                "duplicate hidden action: {action:?}"
            );
            assert!(
                ACTIONS.iter().any(|spec| spec.action == *action),
                "hidden action missing from keymap::ACTIONS: {action:?}"
            );
            assert!(action.available_on(Platform::Terminal));
            assert!(!action.available_on(Platform::Browser));
        }

        assert_eq!(BROWSER_HIDDEN_SETTINGS.len(), 11);
        for (i, setting) in BROWSER_HIDDEN_SETTINGS.iter().enumerate() {
            assert!(
                !BROWSER_HIDDEN_SETTINGS[..i].contains(setting),
                "duplicate hidden setting: {setting:?}"
            );
            assert!(
                Setting::ALL.contains(setting),
                "hidden setting missing from Setting::ALL: {setting:?}"
            );
            assert!(setting.available_on(Platform::Terminal));
            assert!(!setting.available_on(Platform::Browser));
            assert!(Action::Setting(*setting).available_on(Platform::Terminal));
            assert!(!Action::Setting(*setting).available_on(Platform::Browser));
        }

        assert_eq!(BROWSER_ONLY_SETTINGS.len(), 5);
        for (i, setting) in BROWSER_ONLY_SETTINGS.iter().enumerate() {
            assert!(
                !BROWSER_ONLY_SETTINGS[..i].contains(setting),
                "duplicate browser-only setting: {setting:?}"
            );
            assert!(
                Setting::ALL.contains(setting),
                "browser-only setting missing from Setting::ALL: {setting:?}"
            );
            assert!(
                !BROWSER_HIDDEN_SETTINGS.contains(setting),
                "browser-only and hidden lists overlap: {setting:?}"
            );
            assert!(!setting.available_on(Platform::Terminal));
            assert!(setting.available_on(Platform::Browser));
            assert!(!Action::Setting(*setting).available_on(Platform::Terminal));
            assert!(Action::Setting(*setting).available_on(Platform::Browser));
        }

        assert_eq!(BROWSER_ONLY_ACTIONS.len(), 1);
        for (i, action) in BROWSER_ONLY_ACTIONS.iter().enumerate() {
            assert!(
                !BROWSER_ONLY_ACTIONS[..i].contains(action),
                "duplicate browser-only action: {action:?}"
            );
            assert!(
                !BROWSER_HIDDEN_ACTIONS.contains(action),
                "browser-only and hidden actions overlap: {action:?}"
            );
            assert!(!action.available_on(Platform::Terminal));
            assert!(action.available_on(Platform::Browser));
        }
    }
}
