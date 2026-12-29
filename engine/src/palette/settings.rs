//! The palette's entries for the settings: each is called as its row in the settings, says what the
//! row says, and is found by a few more words.

use super::context::PaletteContext;
use super::{Category, Entry, Target, push_entry};
use crate::action::Action;
use crate::modal::{Setting, SettingKind};

pub(super) fn collect_settings(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    struct SettingItem {
        target: Target,
        title: &'static str,
        hint: Option<String>,
        aliases: &'static [&'static str],
        enabled: bool,
    }

    // The entry of a setting: named as its row in the settings, and saying what it says.
    let row = |setting: Setting, aliases: &'static [&'static str]| SettingItem {
        target: Target::Action(Action::Setting(setting)),
        title: setting.label(),
        hint: match setting.kind() {
            // "Enter to view" is for the row.
            SettingKind::Page => None,
            SettingKind::Switch
            | SettingKind::Choice
            | SettingKind::Text(_)
            | SettingKind::State => ctx.setting_value(setting),
        },
        aliases,
        enabled: true,
    };

    let items = [
        row(Setting::Mouse, &["toggle mouse", "setting"]),
        row(
            Setting::EscClosesChat,
            &["escape", "close chat", "no chat open", "setting"],
        ),
        row(
            Setting::TextSize,
            &["font size", "zoom", "pinch", "bigger", "smaller", "setting"],
        ),
        row(
            Setting::PhoneEnter,
            &[
                "phone enter",
                "return key",
                "line break",
                "send on enter",
                "setting",
            ],
        ),
        row(
            Setting::RecordVoice,
            &["voice", "record", "microphone", "mic", "audio", "setting"],
        ),
        SettingItem {
            // Why it cannot be switched, in fewer words than the row has.
            hint: Some(ctx.push_when_closed.to_owned()),
            enabled: ctx.push_switchable,
            ..row(
                Setting::PushWhenClosed,
                &[
                    "web push",
                    "push notifications",
                    "background notifications",
                    "closed app",
                    "setting",
                ],
            )
        },
        row(
            Setting::RoomsBar,
            &["rooms bar", "active rooms", "room list hidden", "setting"],
        ),
        row(
            Setting::TypingNotices,
            &["toggle typing notices", "setting"],
        ),
        row(
            Setting::DoNotDisturb,
            &["dnd", "mute notifications", "quiet", "setting"],
        ),
        row(
            Setting::WindowTitle,
            if ctx.platform.is_browser() {
                &["tab title", "window title", "unread count", "setting"]
            } else {
                &["window title", "terminal title", "unread count", "setting"]
            },
        ),
        row(
            Setting::Keywords,
            &[
                "keywords",
                "highlight words",
                "mention words",
                "push rules",
                "setting",
            ],
        ),
        row(Setting::ReadReceipts, &["toggle read receipts", "setting"]),
        row(
            Setting::ReadMarkers,
            &["toggle read markers", "seen by", "who has read", "setting"],
        ),
        row(
            Setting::RemovePictureMetadata,
            &[
                "toggle picture metadata",
                "exif",
                "photo location",
                "gps",
                "privacy",
                "setting",
            ],
        ),
        row(
            Setting::RoomPreviews,
            &["toggle room previews", "latest message", "setting"],
        ),
        row(
            Setting::LinkPreviews,
            &["link preview", "url preview", "website preview", "setting"],
        ),
        row(
            Setting::DateStyle,
            &[
                "date format",
                "day",
                "timestamp",
                "iso",
                "american",
                "setting",
            ],
        ),
        row(
            Setting::SkinTone,
            &["emoji skin tone", "emoji tone", "hand", "setting"],
        ),
        row(
            Setting::BigEmoji,
            &["toggle big emoji", "jumbo emoji", "large emoji", "setting"],
        ),
        row(
            Setting::AnimatedImages,
            &["gif", "animated gifs", "autoplay", "animation", "setting"],
        ),
        row(
            Setting::Notifications,
            if ctx.platform.is_browser() {
                &[
                    "toggle notifications",
                    "alerts",
                    "browser notifications",
                    "allow notifications",
                    "setting",
                ]
            } else {
                &[
                    "toggle notifications",
                    "alerts",
                    "desktop notifications",
                    "setting",
                ]
            },
        ),
        row(
            Setting::DownloadDir,
            &["download directory", "save folder", "setting"],
        ),
        row(
            Setting::AudioPlayer,
            &["voice messages", "sound", "mpv", "setting"],
        ),
        SettingItem {
            enabled: ctx.audio.speed_refused.is_none(),
            ..row(
                Setting::PlaybackSpeed,
                &[
                    "audio speed",
                    "speed",
                    "voice messages",
                    "faster",
                    "1.25x",
                    "1.5x",
                    "2x",
                    "setting",
                ],
            )
        },
        row(
            Setting::AudioRecorder,
            &["voice messages", "microphone", "record", "setting"],
        ),
        row(
            Setting::TranscribeCommand,
            &["speech to text", "whisper", "transcript", "setting"],
        ),
        SettingItem {
            // The path of a file: read in the row.
            hint: None,
            ..row(
                Setting::TranscribeModel,
                &["speech to text", "transcribe", "ggml", "setting"],
            )
        },
        row(
            Setting::TranslateCommand,
            &["translation", "translator", "setting"],
        ),
        row(
            Setting::TranslateLanguage,
            &["translation", "language", "setting"],
        ),
        row(
            Setting::KeepNotes,
            &["keep translations", "notes file", "transcript", "setting"],
        ),
        row(
            Setting::SummaryCommand,
            &["catch up", "summarise", "summarize", "llm", "setting"],
        ),
        row(
            Setting::Keys,
            &["shortcuts", "key bindings", "vim", "preset", "setting"],
        ),
        SettingItem {
            // The state alone: the row says what is wrong as well.
            hint: Some(ctx.connection.to_owned()),
            ..row(
                Setting::Connection,
                &["sync", "status", "offline", "homeserver", "setting"],
            )
        },
        SettingItem {
            // The name alone: the row says as well whether there is a picture.
            hint: ctx.own_display_name.clone(),
            ..row(
                Setting::Profile,
                &[
                    "own profile",
                    "display name",
                    "avatar",
                    "picture",
                    "account",
                    "setting",
                ],
            )
        },
        SettingItem {
            target: Target::Action(Action::StartVerification),
            title: "Encryption / Verify device",
            hint: ctx.setting_value(Setting::Encryption),
            aliases: &["cross-signing", "verification", "security", "setting"],
            enabled: true,
        },
        SettingItem {
            title: "Sessions (devices)",
            enabled: ctx.connected,
            ..row(
                Setting::Sessions,
                &[
                    "devices",
                    "logins",
                    "sign out session",
                    "rename session",
                    "verify session",
                    "security",
                    "setting",
                ],
            )
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::AddDevice)),
            title: "Add a device with a QR code…",
            hint: ctx.add_device_refused.map(str::to_owned),
            aliases: &[
                "log in a phone",
                "link a device",
                "new session",
                "qr login",
                "sessions",
            ],
            enabled: ctx.connected && ctx.add_device_refused.is_none(),
        },
        SettingItem {
            title: "Key backup and recovery",
            enabled: ctx.connected,
            ..row(
                Setting::KeyBackup,
                &[
                    "recovery key",
                    "key storage",
                    "secure backup",
                    "encryption",
                    "security",
                    "setting",
                ],
            )
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::SetUpRecovery)),
            title: "Set up key backup and recovery…",
            hint: ctx.recovery_set_up_refused.map(str::to_owned),
            aliases: &[
                "recovery key",
                "secure backup",
                "key storage",
                "enable backup",
                "encryption",
            ],
            enabled: ctx.connected && ctx.recovery_set_up_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::ResetRecoveryKey)),
            title: "Reset recovery key…",
            hint: ctx.recovery_reset_refused.map(str::to_owned),
            aliases: &[
                "new recovery key",
                "change recovery key",
                "lost recovery key",
                "encryption",
            ],
            enabled: ctx.connected && ctx.recovery_reset_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::Catch)),
            title: "Catch messages while logged out…",
            hint: ctx.catch_refused.map(str::to_owned),
            aliases: &[
                "dehydrated device",
                "missed messages",
                "offline messages",
                "logged out",
                "encryption",
            ],
            enabled: ctx.connected && ctx.catch_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::Export)),
            title: "Export message keys to a file…",
            hint: (!ctx.platform.has_key_files())
                .then(|| "not available in the browser".to_owned()),
            aliases: &["export room keys", "e2e keys", "key file", "encryption"],
            enabled: ctx.connected && ctx.platform.has_key_files(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::Import)),
            title: "Import message keys from a file…",
            hint: (!ctx.platform.has_key_files())
                .then(|| "not available in the browser".to_owned()),
            aliases: &["import room keys", "e2e keys", "key file", "encryption"],
            enabled: ctx.connected && ctx.platform.has_key_files(),
        },
        SettingItem {
            // "none", as the entries around it write.
            hint: ctx
                .setting_value(Setting::IgnoredUsers)
                .map(|value| value.to_lowercase()),
            enabled: ctx.connected,
            ..row(
                Setting::IgnoredUsers,
                &["blocked users", "mute", "safety", "setting"],
            )
        },
        SettingItem {
            enabled: ctx.connected,
            ..row(
                Setting::Logout,
                &["logout", "sign out", "account", "setting"],
            )
        },
    ];

    for item in items {
        push_entry(
            out,
            item.target,
            Category::Settings,
            item.title,
            item.hint,
            item.title,
            item.aliases,
            item.enabled,
            3,
        );
    }
}
