//! How the values of the settings look in their window: switches, choices, states, buttons.

use ratatui::layout::{Position, Rect};
use ratatui::text::Span;

use crate::app::App;
use crate::modal::{Setting, SettingKind};
use crate::notify::NotificationPermission;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;

/// The settings' label column: room for the labels that fit beside their values
/// ("Notification keywords") and a space.
pub(super) const SETTING_LABEL: u16 = 22;

#[derive(Clone, Copy)]
pub(super) struct SettingWidths {
    pub(super) inline_room: usize,
    pub(super) wrap_w: usize,
}

pub(super) enum SettingVisual {
    Heading(&'static str),
    Blank,
    Inline {
        index: usize,
        setting: Setting,
    },
    WrappedLabel {
        index: usize,
        setting: Setting,
    },
    WrappedCycle {
        index: usize,
        value: String,
    },
    WrappedNotify {
        index: usize,
        text: String,
        role: Role,
        allow_btn: Option<(usize, &'static str)>,
    },
    WrappedText {
        index: usize,
        text: String,
        role: Role,
    },
    WrappedConnection {
        index: usize,
        dot: &'static str,
        dot_role: Role,
        text: String,
        text_role: Role,
    },
}

pub(super) fn connection_visual_parts(app: &App) -> (&'static str, Role, String, Role) {
    let (dot, dot_role, _) = crate::ui::status::sync_status_label(app.sync.as_ref());
    let text = app.connection_text();
    let text_role = match app.sync.as_ref() {
        Some(
            crate::matrix::SyncStatus::NoAnswer
            | crate::matrix::SyncStatus::Offline
            | crate::matrix::SyncStatus::Error(_),
        ) => Role::Error,
        Some(crate::matrix::SyncStatus::Connecting | crate::matrix::SyncStatus::Stopped) => {
            Role::Muted
        }
        None | Some(crate::matrix::SyncStatus::Synced) => Role::Text,
    };
    (dot, dot_role, text, text_role)
}

pub(super) fn connection_spans(
    theme: &Theme,
    dot: &'static str,
    dot_role: Role,
    text: &str,
    text_role: Role,
    max_w: usize,
) -> Vec<Span<'static>> {
    let dot_prefix = format!("{dot} ");
    let dot_w = width(&dot_prefix);
    if max_w <= dot_w {
        return vec![Span::styled(truncate(dot, max_w), theme.style(dot_role))];
    }
    vec![
        Span::styled(dot_prefix, theme.style(dot_role)),
        Span::styled(truncate(text, max_w - dot_w), theme.style(text_role)),
    ]
}

pub(super) fn toggle_dot_role(
    app: &App,
    setting: Setting,
    value: &str,
) -> (&'static str, Role, bool) {
    let browser_notify = setting == Setting::Notifications && app.platform.is_browser();
    let permission = app.notification_permission;
    let (dot, role) = if browser_notify {
        let asked = app.notify_mode != crate::notify::NotifyMode::Off;
        match permission {
            NotificationPermission::Granted if asked => ("● ", Role::StatusOk),
            NotificationPermission::Denied if asked => ("○ ", Role::Error),
            NotificationPermission::Granted
            | NotificationPermission::Denied
            | NotificationPermission::Default
            | NotificationPermission::Unavailable => ("○ ", Role::Muted),
        }
    } else if setting == Setting::RecordVoice && !app.browser_voice_supported() {
        ("○ ", Role::Muted)
    } else if setting == Setting::PushWhenClosed {
        let shown = app.push_shown();
        if shown.on {
            ("● ", Role::StatusOk)
        } else if matches!(shown.value, "blocked" | "not working") {
            ("○ ", Role::Error)
        } else {
            ("○ ", Role::Muted)
        }
    } else if value != "off" {
        ("● ", Role::StatusOk)
    } else {
        ("○ ", Role::Muted)
    };
    let wants_allow = browser_notify && permission == NotificationPermission::Default;
    (dot, role, wants_allow)
}

pub(super) fn allow_button_fit(state_w: usize, avail: usize) -> Option<(usize, &'static str)> {
    [
        (2usize, " Allow notifications "),
        (2, " Allow "),
        (1, " Allow "),
        (1, "Allow"),
    ]
    .into_iter()
    .find(|(gap, label)| state_w + gap + width(label) <= avail)
}

/// The colour of the value of a row that says how something stands ([`SettingKind::State`]).
pub(super) fn state_role(app: &App, setting: Setting, value: &str) -> Role {
    // Red only for what needs doing; in progress or unknown is not that.
    let security = app.verify.security;
    let warns = (setting == Setting::Encryption
        && crate::verify::setting(security).1 == crate::devices::Tone::Warn)
        || (setting == Setting::KeyBackup
            && crate::devices::backup_setting(security).1 == crate::devices::Tone::Warn);
    // Who the user is, and that somebody is ignored.
    let named = setting == Setting::Profile
        || (setting == Setting::IgnoredUsers && !value.eq_ignore_ascii_case("none"));
    if setting == Setting::Keys {
        Role::StatusKey
    } else if warns {
        Role::Error
    } else if named {
        Role::Text
    } else {
        Role::Muted
    }
}

pub(super) fn push_setting_visuals(
    app: &App,
    index: usize,
    setting: Setting,
    widths: SettingWidths,
    out: &mut Vec<SettingVisual>,
) {
    let value = app.setting_value(setting);
    // A longer label ("Notifications when closed") would run into its value: the value
    // goes on the next line.
    let label_fits = width(setting.label()) < usize::from(SETTING_LABEL);
    match setting.kind() {
        // Its widest value counts, and where it is refused it says why.
        SettingKind::Choice if setting == Setting::PlaybackSpeed => {
            let refused = app.audio_speed_refused().is_some();
            if refused {
                if width(&value) < widths.inline_room {
                    out.push(SettingVisual::Inline { index, setting });
                } else {
                    out.push(SettingVisual::WrappedLabel { index, setting });
                    for part in crate::text::wrap_at_spaces(&value, widths.wrap_w) {
                        out.push(SettingVisual::WrappedText {
                            index,
                            text: part,
                            role: Role::Muted,
                        });
                    }
                }
            } else if 4 + width(crate::audio::PlaybackSpeed::X1_25.label()) < widths.inline_room {
                // Leave 1 column for ▲/▼ scroll markers and size for the widest speed
                // ("1.25×") so stepping speeds never bounces between 1-line and 2-line rows.
                out.push(SettingVisual::Inline { index, setting });
            } else {
                out.push(SettingVisual::WrappedLabel { index, setting });
                out.push(SettingVisual::WrappedCycle { index, value });
            }
        }
        SettingKind::Choice => {
            if label_fits && 4 + width(&value) <= widths.inline_room {
                out.push(SettingVisual::Inline { index, setting });
            } else {
                out.push(SettingVisual::WrappedLabel { index, setting });
                out.push(SettingVisual::WrappedCycle { index, value });
            }
        }
        SettingKind::Switch => {
            let (dot, role, wants_allow) = toggle_dot_role(app, setting, &value);
            let state = format!("{dot}{value}");
            let state_w = width(&state);
            let inline_fits = label_fits
                && state_w <= widths.inline_room
                && (!wants_allow || allow_button_fit(state_w, widths.inline_room).is_some());
            if inline_fits {
                out.push(SettingVisual::Inline { index, setting });
            } else {
                out.push(SettingVisual::WrappedLabel { index, setting });
                if wants_allow {
                    if let Some(btn) = allow_button_fit(state_w, widths.wrap_w) {
                        out.push(SettingVisual::WrappedNotify {
                            index,
                            text: state,
                            role,
                            allow_btn: Some(btn),
                        });
                    } else {
                        for part in crate::text::wrap_at_spaces(&state, widths.wrap_w) {
                            out.push(SettingVisual::WrappedText {
                                index,
                                text: part,
                                role,
                            });
                        }
                        out.push(SettingVisual::WrappedNotify {
                            index,
                            text: String::new(),
                            role,
                            allow_btn: Some((0, " Allow ")),
                        });
                    }
                } else if state_w <= widths.wrap_w {
                    out.push(SettingVisual::WrappedNotify {
                        index,
                        text: state,
                        role,
                        allow_btn: None,
                    });
                } else {
                    for part in crate::text::wrap_at_spaces(&state, widths.wrap_w) {
                        out.push(SettingVisual::WrappedText {
                            index,
                            text: part,
                            role,
                        });
                    }
                }
            }
        }
        SettingKind::Text(_) | SettingKind::Page => {
            // Inline action hints ("Enter to view") are dropped at narrow widths when
            // they do not fit. Editable terminal-only settings never wrap so toggling
            // edit mode never changes the popup height or re-centres it.
            out.push(SettingVisual::Inline { index, setting });
        }
        SettingKind::State if setting == Setting::Connection => {
            let (dot, dot_role, text, text_role) = connection_visual_parts(app);
            let dot_w = width(dot) + 1;
            if dot_w + width(&text) <= widths.inline_room {
                out.push(SettingVisual::Inline { index, setting });
            } else {
                // The state beside the dot, the last problem under it, wrapped and never
                // cut: what failed is what one opens this for.
                out.push(SettingVisual::WrappedLabel { index, setting });
                let (state, problem) = text
                    .split_once(" · ")
                    .map_or((text.as_str(), None), |(state, problem)| {
                        (state, Some(problem))
                    });
                let mut states =
                    crate::text::wrap_at_spaces(state, widths.wrap_w.saturating_sub(dot_w))
                        .into_iter();
                out.push(SettingVisual::WrappedConnection {
                    index,
                    dot,
                    dot_role,
                    text: states.next().unwrap_or_default(),
                    text_role,
                });
                // Under the dot, as the other wrapped rows: a phone's narrow column keeps
                // a DOMException's long name whole.
                let problems = problem
                    .map(|problem| crate::text::wrap_at_spaces(problem, widths.wrap_w))
                    .unwrap_or_default();
                for part in states.chain(problems) {
                    out.push(SettingVisual::WrappedText {
                        index,
                        text: part,
                        role: text_role,
                    });
                }
            }
        }
        SettingKind::State => {
            let role = state_role(app, setting, &value);
            if width(&value) <= widths.inline_room {
                out.push(SettingVisual::Inline { index, setting });
            } else {
                out.push(SettingVisual::WrappedLabel { index, setting });
                for part in crate::text::wrap_at_spaces(&value, widths.wrap_w) {
                    out.push(SettingVisual::WrappedText {
                        index,
                        text: part,
                        role,
                    });
                }
            }
        }
    }
}

pub(super) fn cycle_spans(
    app: &mut App,
    theme: &Theme,
    index: usize,
    at: Position,
    value: &str,
    max_w: usize,
) -> Vec<Span<'static>> {
    let shown = truncate(value, max_w.saturating_sub(4));
    let arrow = theme.style(Role::StatusKey);
    let end = at.x + 2 + width(&shown) as u16;
    app.hits
        .add(Rect::new(at.x, at.y, 2, 1), HitId::Setting(index, -1));
    app.hits
        .add(Rect::new(end, at.y, 2, 1), HitId::Setting(index, 1));
    vec![
        Span::styled("◂ ", arrow),
        Span::styled(shown, theme.style(Role::Text)),
        Span::styled(" ▸", arrow),
    ]
}

pub(super) fn notify_spans(
    app: &mut App,
    theme: &Theme,
    index: usize,
    at: Position,
    text: String,
    role: Role,
    allow_btn: Option<(usize, &'static str)>,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let state_w = width(&text);
    if !text.is_empty() {
        spans.push(Span::styled(text, theme.style(role)));
    }
    if let Some((gap, allow)) = allow_btn {
        let allow_x = at.x + (state_w + gap) as u16;
        if gap > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
        }
        spans.push(Span::styled(allow, theme.style(Role::StatusKey)));
        app.hits.add(
            Rect::new(allow_x, at.y, width(allow) as u16, 1),
            HitId::Setting(index, 1),
        );
    }
    spans
}
