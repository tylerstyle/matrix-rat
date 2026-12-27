//! Popups: login, recovery key, emoji picker.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use super::hit::{HitId, InputTarget};
use crate::action::Action;
use crate::app::App;
use crate::app::question::About;
use crate::emoji::EmojiCategory;
use crate::images::EMOTE_CELLS;
use crate::keymap::Context;
use crate::lineedit::LineEdit;
use crate::matrix::ReauthKind;
use crate::modal::{
    CUSTOM_CELL, CUSTOM_CELL_TOUCH, EMOJI_CELL, EMOJI_CELL_TOUCH, EMOJI_ROW_HEIGHT_TOUCH,
    EmojiPicker, GridRowKind, IgnoredUsersPopup, LoginForm, Modal, Pick, PinnedPopup,
    ReasonConfirmKind, ReasonConfirmPopup, RecoveryForm, ReportForm, Setting, SettingKind,
    SettingsMenu, ToastPopup,
};
use crate::notify::NotificationPermission;
use crate::rowguard::CHOOSE_ANOTHER;
use crate::scroll::{self, Drawn};
use crate::text::{sanitize, sanitize_line, split_at_width, truncate, width};
use crate::theme::{Role, Theme};

pub(super) const FIELD_LABEL: usize = 13;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    // Taken out while drawing so the popup state and the rest of the app can be
    // borrowed independently.
    let Some(mut modal) = app.modal.take() else {
        return;
    };
    match &mut modal {
        Modal::Login(form) => login(frame, app, area, form),
        Modal::Recovery(form) => recovery(frame, app, area, form),
        Modal::Emoji(picker) => emoji(frame, app, area, picker),
        Modal::QuickReact(popup) => {
            if !super::menu::draw_quick_react_pill(
                frame,
                app,
                area,
                &popup.slots,
                Some(popup.selected),
                popup.anchor,
                None,
            ) {
                let Some(mut picker) = app.promote_quick_react_for_draw(&popup.target) else {
                    return;
                };
                emoji(frame, app, area, &mut picker);
                modal = Modal::Emoji(picker);
            }
        }
        Modal::Settings(menu) => settings(frame, app, area, menu),
        Modal::Verify(popup) => super::verify::draw(frame, app, area, popup),
        Modal::Palette(palette) => super::palette::draw(frame, app, area, palette),
        Modal::Search(bar) => super::search::draw(frame, app, area, bar),
        Modal::GlobalSearch(search) => super::global_search::draw(frame, app, area, search),
        Modal::New(form) => super::roominfo::draw_new(frame, app, area, form),
        Modal::RoomInfo(info) => super::roominfo::draw_info(frame, app, area, info),
        Modal::UserInfo(popup) => super::people::draw_user_info(frame, app, area, popup),
        Modal::OwnProfile(popup) => super::people::draw_own_profile(frame, app, area, popup),
        Modal::Menu(menu) => super::menu::draw(frame, app, area, menu),
        Modal::Keybinds(editor) => super::keybinds::draw(frame, app, area, editor),
        Modal::IgnoredUsers(popup) => ignored_users(frame, app, area, popup),
        Modal::Report(form) => report(frame, app, area, form),
        Modal::Pinned(popup) => pinned(frame, app, area, popup),
        Modal::ReasonConfirm(confirm) => reason_confirm(frame, app, area, confirm),
        Modal::Sessions(popup) => super::devices::draw_sessions(frame, app, area, popup),
        Modal::Keys(popup) => super::devices::draw_keys(frame, app, area, popup),
        Modal::PollForm(form) => super::poll::draw_form(frame, app, area, form),
        Modal::PollVote(vote) => super::poll::draw_vote(frame, app, area, vote),
        Modal::Stickers(picker) => super::stickers::draw(frame, app, area, picker),
        Modal::Details(details) => super::details::draw(frame, app, area, details),
        Modal::Threads(list) => super::threads::draw(frame, app, area, list),
        Modal::Keywords(popup) => super::keywords::draw(frame, app, area, popup),
        Modal::Identities(popup) => super::identity::draw(frame, app, area, popup),
        Modal::Doctor(popup) => super::doctor::draw(frame, app, area, popup),
        Modal::CrashNote(popup) => super::crash::draw(frame, app, area, popup),
        Modal::Saved(popup) => super::saved::draw(frame, app, area, popup),
        Modal::Collect(popup) => super::collect::draw(frame, app, area, popup),
        Modal::Gallery(list) => super::gallery::draw(frame, app, area, list),
        Modal::Toast(popup) => toast(frame, app, area, popup),
    }
    app.modal = Some(modal);
}

/// Picks what to draw in a popup's right-aligned bottom border (`avail` columns between
/// the corners) and, if `footer` has a `·`-separated part naming `Esc`, returns the
/// column `(offset, width)` inside the returned `" {shown} "` string for
/// [`HitId::PopupEscape`].
///
/// Where the whole footer fits, it is drawn unchanged. Where it does not fit and an
/// `Esc` part exists, that part is drawn alone (truncated only if even it exceeds the
/// available columns), so narrow popups keep a readable, tappable way out.
pub(super) fn popup_footer(footer: &str, avail: usize) -> (String, Option<(usize, usize)>) {
    let esc_part = footer.split('·').map(str::trim).find(|part| {
        part.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "Esc")
    });

    let max_text = avail.saturating_sub(2);
    let (shown, esc_range) = if width(footer) <= max_text {
        let range = esc_part.and_then(|part| {
            let mut offset = 0usize;
            for raw in footer.split('·') {
                let trimmed = raw.trim();
                let lead = raw.len() - raw.trim_start().len();
                if trimmed == part {
                    let start = width(&footer[..offset + lead]);
                    let len = width(trimmed);
                    return Some((start, len));
                }
                offset += raw.len() + '·'.len_utf8();
            }
            None
        });
        (footer.to_owned(), range)
    } else if let Some(part) = esc_part {
        let shown = truncate(part, max_text);
        let len = width(&shown);
        (shown, (len > 0).then_some((0, len)))
    } else {
        (footer.to_owned(), None)
    };

    let title_text = format!(" {shown} ");
    let hit_span = esc_range.map(|(col, len)| {
        let shown_w = width(&shown);
        let left = if col == 0 { 0 } else { 1 + col };
        let right = if col + len == shown_w {
            shown_w + 2
        } else {
            1 + col + len
        };
        (left, right - left)
    });
    (title_text, hit_span)
}

/// Registers [`HitId::PopupEscape`] on the bottom border of `rect` for the span
/// returned by [`popup_footer`]. Must be called after `HitId::Overlay` so it wins hit
/// testing on the border row.
pub(super) fn register_popup_escape(
    app: &mut App,
    rect: Rect,
    footer_text: &str,
    hit_span: Option<(usize, usize)>,
) {
    let Some((offset, len)) = hit_span else {
        return;
    };
    if rect.height < 2 || rect.width < 3 || len == 0 {
        return;
    }
    let avail = rect.width.saturating_sub(2) as usize;
    let total_w = width(footer_text).min(avail);
    let title_x = rect.right().saturating_sub(1 + total_w as u16);
    let x = title_x.saturating_add(offset as u16);
    let max_w = rect.right().saturating_sub(1).saturating_sub(x);
    let w = (len as u16).min(max_w);
    if w > 0 {
        app.hits
            .add(Rect::new(x, rect.bottom() - 1, w, 1), HitId::PopupEscape);
    }
}

/// Dims the screen, registers the backdrop and draws an empty popup frame.
/// Returns the area inside the border, with one column of padding.
pub(super) fn popup(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    title: &str,
    footer: &str,
) -> Rect {
    let (footer_text, esc_span) = popup_footer(footer, rect.width.saturating_sub(2) as usize);
    super::dim_backdrop(frame, app, area, Some(rect));
    app.hits.add(area, HitId::Backdrop);
    app.hits.add(rect, HitId::Overlay);
    register_popup_escape(app, rect, &footer_text, esc_span);
    let theme = &app.theme;
    // A wide glyph immediately to the left of the popup's left border occupies two
    // columns; leaving it intact makes ratatui skip the border cell at `rect.x`.
    super::menu::clear_left_wide_glyph(frame, area, rect);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            theme.style(Role::TitleFocused),
        )))
        .title_bottom(
            Line::from(Span::styled(footer_text, theme.style(Role::Muted))).right_aligned(),
        );
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    )
}

pub(super) fn centered(area: Rect, width: u16, height: u16) -> Option<Rect> {
    let width = width.min(area.width.saturating_sub(2));
    let height = height.min(area.height.saturating_sub(1));
    (width >= 20 && height >= 5).then(|| {
        Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        )
    })
}

pub(super) fn row(inner: Rect, n: u16) -> Rect {
    if n < inner.height {
        Rect::new(inner.x, inner.y + n, inner.width, 1)
    } else {
        Rect::default()
    }
}

/// A labelled one-line input. Returns where the cursor belongs (when focused) and
/// the rectangle of the editable value area for pointer hit-testing.
pub(super) fn field(
    frame: &mut Frame,
    theme: &Theme,
    rect: Rect,
    label: &str,
    value: &mut LineEdit,
    masked: bool,
    focused: bool,
) -> (Option<Position>, Rect) {
    if rect.width == 0 {
        return (None, Rect::default());
    }
    let room = (rect.width as usize).saturating_sub(FIELD_LABEL + 1);
    let view = value.view(room, masked);
    let label_style = if focused {
        theme.style(Role::TitleFocused)
    } else {
        theme.style(Role::Muted)
    };
    let cursor = Position::new(
        rect.x + (FIELD_LABEL + view.cursor_col).min(rect.width as usize - 1) as u16,
        rect.y,
    );
    let underline = "_".repeat(room.saturating_sub(width(&view.text)));
    let line = Line::from(vec![
        Span::styled(format!("{label:<FIELD_LABEL$}"), label_style),
        Span::raw(view.text),
        Span::styled(underline, theme.style(Role::Border)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
    let value_rect = Rect::new(
        rect.x + FIELD_LABEL as u16,
        rect.y,
        rect.width.saturating_sub(FIELD_LABEL as u16),
        1,
    );
    (focused.then_some(cursor), value_rect)
}

pub(super) fn button(frame: &mut Frame, theme: &Theme, rect: Rect, label: &str, focused: bool) {
    let style = if focused {
        theme.style(Role::Pill)
    } else {
        theme.style(Role::StatusKey)
    };
    frame.render_widget(Line::from(Span::styled(label.to_owned(), style)), rect);
}

pub(super) fn draw_paste_text(frame: &mut Frame, app: &mut App, row_rect: Rect) {
    if row_rect.width == 0 || row_rect.height == 0 {
        return;
    }
    const PASTE: &str = " Paste text ";
    let w = (width(PASTE) as u16).min(row_rect.width);
    let paste_rect = Rect::new(row_rect.x, row_rect.y, w, row_rect.height);
    button(frame, &app.theme, paste_rect, PASTE, false);
    app.hits.add(paste_rect, HitId::PasteText);
}

/// The question before a logout, for its row.
///
/// The way out goes where it all does not fit in one line of `room` columns: the window's last
/// line and the key bar name it, too.
pub(super) fn logout_again(touch: bool, room: usize) -> &'static str {
    let (whole, short) = match touch {
        true => ("Tap again logs out · Esc stays", "Tap again logs out"),
        false => ("Enter again logs out · Esc stays", "Enter again logs out"),
    };
    if width(whole) <= room { whole } else { short }
}

/// What a logout to confirm says below the settings, `width` columns wide: the question
/// itself where its row has no room for it, what is lost ([`App::logout_losses`], or in
/// `short`) where that is more than the hint says, and after it what is not, if the messages
/// are `caught`. And how many of these lines, from the first on, somebody has to have read who
/// says yes: the question, and all that is lost.
fn logout_words(
    app: &App,
    short: bool,
    in_row: bool,
    caught: bool,
    width: usize,
) -> (Vec<(String, Role)>, usize) {
    let lines = |text: &str, role: Role| {
        let lines = crate::text::wrap_at_spaces(text, width);
        lines.into_iter().map(move |line| (line, role))
    };
    let mut words = Vec::new();
    if !in_row {
        words.extend(lines(logout_again(app.key_bar, width), Role::Error));
    }
    let mut needed = words.len();
    let losses = match short {
        true => app.logout_losses_in_short(),
        false => app.logout_losses(),
    };
    match losses {
        Some(losses) => {
            words.extend(lines(&losses, Role::Muted));
            needed = words.len();
        }
        None => words.extend(lines(Setting::Logout.hint_for(app.platform), Role::Muted)),
    }
    if caught {
        words.extend(lines(crate::app::LOGOUT_CAUGHT, Role::Muted));
    }
    (words, needed)
}

/// What the selected row does, for the bottom of the settings. In the browser the
/// notifications row also says what the browser answered, and the row for
/// notifications when closed why it cannot be used.
fn settings_hint(app: &App, menu: &SettingsMenu) -> std::borrow::Cow<'static, str> {
    let setting = menu.current();
    if setting == Setting::PushWhenClosed
        && let Some(why) = app.push_shown().why
    {
        return why.into();
    }
    if setting != Setting::Notifications || !app.platform.is_browser() {
        return setting.hint_with(app.platform, &app.keymap);
    }
    let hint = match app.notification_permission {
        NotificationPermission::Default => setting.hint_for(app.platform),
        NotificationPermission::Granted => {
            "Browser notifications while the app is open. Allowed by this browser."
        }
        NotificationPermission::Denied => {
            "Notifications are blocked in this browser. Allow them in the browser's site settings."
        }
        NotificationPermission::Unavailable => {
            "This browser does not offer notifications here (on iPhone, add the app to the Home Screen)."
        }
    };
    hint.into()
}

/// The settings' label column: room for the labels that fit beside their values
/// ("Notification keywords") and a space.
const SETTING_LABEL: u16 = 22;

#[derive(Clone, Copy)]
struct SettingWidths {
    inline_room: usize,
    wrap_w: usize,
}

enum SettingVisual {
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

fn connection_visual_parts(app: &App) -> (&'static str, Role, String, Role) {
    let (dot, dot_role, _) = super::status::sync_status_label(app.sync.as_ref());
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

fn connection_spans(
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

fn toggle_dot_role(app: &App, setting: Setting, value: &str) -> (&'static str, Role, bool) {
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

fn allow_button_fit(state_w: usize, avail: usize) -> Option<(usize, &'static str)> {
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
fn state_role(app: &App, setting: Setting, value: &str) -> Role {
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

fn push_setting_visuals(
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

fn cycle_spans(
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

fn notify_spans(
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

fn settings(frame: &mut Frame, app: &mut App, area: Rect, menu: &mut SettingsMenu) {
    const LABEL: u16 = SETTING_LABEL;
    /// Indentation for wrapped values on continuation lines.
    const CONT_INDENT: u16 = 4;

    let visible_settings: Vec<(usize, Setting)> = Setting::ALL
        .into_iter()
        .enumerate()
        .filter(|(_, s)| menu.shows(*s))
        .collect();
    let mut headings = 0u16;
    let mut last_group: Option<&'static str> = None;
    for &(_, setting) in &visible_settings {
        let group = setting.group();
        if last_group != Some(group) {
            headings += 1;
            last_group = Some(group);
        }
    }
    let popup_w = (40 + LABEL).min(area.width.saturating_sub(2));
    if popup_w < 20 || area.height.saturating_sub(1) < 5 {
        return;
    }
    let inner_w = popup_w.saturating_sub(4);
    let widths = SettingWidths {
        inline_room: usize::from(inner_w.saturating_sub(2 + LABEL)),
        // Leave 1 column on the right so ▲/▼ scroll markers never overwrite wrapped text.
        wrap_w: usize::from(inner_w.saturating_sub(CONT_INDENT + 1)).max(1),
    };

    let mut compact_lines = Vec::with_capacity(visible_settings.len() + headings as usize);
    let mut current_group: Option<&'static str> = None;
    for &(index, setting) in &visible_settings {
        let group = setting.group();
        if current_group != Some(group) {
            compact_lines.push(SettingVisual::Heading(group));
            current_group = Some(group);
        }
        push_setting_visuals(app, index, setting, widths, &mut compact_lines);
    }

    let rows = compact_lines.len() as u16;
    // Blank lines between the groups only where there is room for them.
    let airy = area.height >= rows + headings + 6;
    let height = rows + if airy { headings + 1 } else { 0 } + 4;
    // The values keep their room however wide the label column is.
    let Some(rect) = centered(area, 40 + LABEL, height) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Settings",
        "↑↓ select · ←→ change · Enter · Esc close",
    );

    let mut lines =
        Vec::with_capacity(compact_lines.len() + if airy { headings as usize } else { 0 });
    let mut selected_first = 0usize;
    let mut selected_last = 0usize;
    let mut seen_heading = false;
    for visual in compact_lines {
        if matches!(visual, SettingVisual::Heading(_)) {
            if airy && seen_heading {
                lines.push(SettingVisual::Blank);
            }
            seen_heading = true;
        }
        let line_idx = lines.len();
        let row_index = match &visual {
            SettingVisual::Inline { index, .. }
            | SettingVisual::WrappedLabel { index, .. }
            | SettingVisual::WrappedCycle { index, .. }
            | SettingVisual::WrappedNotify { index, .. }
            | SettingVisual::WrappedText { index, .. }
            | SettingVisual::WrappedConnection { index, .. } => Some(*index),
            SettingVisual::Heading(_) | SettingVisual::Blank => None,
        };
        if row_index == Some(menu.selected) {
            if matches!(
                visual,
                SettingVisual::Inline { .. } | SettingVisual::WrappedLabel { .. }
            ) {
                selected_first = line_idx;
            }
            selected_last = line_idx;
        }
        lines.push(visual);
    }

    let theme = app.theme.clone();
    // A logout to confirm asks on its row, where it was pressed: beside the label, or on the
    // lines below it that show the account otherwise. Else the question stands with the words.
    let asking = app.question() == Some(&About::Logout);
    // The last lines belong to what the selected row does: they are kept free also
    // where the rows alone would fill the popup, and the rows scroll instead.
    let hint_width = inner.width.max(1) as usize;
    let hint: Vec<(String, Role)> =
        crate::text::wrap_at_spaces(&settings_hint(app, menu), hint_width)
            .into_iter()
            .map(|line| (line, Role::Muted))
            .collect();
    let hint_rows = |lines: usize| -> u16 {
        let lines = u16::try_from(lines).unwrap_or(u16::MAX);
        match inner.height {
            0..=5 => 0,
            6..=9 => lines.min(inner.height.saturating_sub(5)).max(1),
            // Keep at least 4 visible list rows on short screens while giving long wrapped
            // hints at narrow phone widths the rows they need.
            _ => lines.max(2).min(inner.height.saturating_sub(4)),
        }
    };
    let mut hint_lines = hint_rows(hint.len());
    let fits = lines.len() as u16 + hint_lines <= inner.height;
    let inline = matches!(
        lines.get(selected_first),
        Some(SettingVisual::Inline { .. })
    );
    // (Where the rows scroll, the last column of a row may have the mark for that.)
    let question_room = match inline {
        true => widths.inline_room.saturating_sub(usize::from(!fits)),
        false => widths.wrap_w,
    };
    let question = logout_again(app.key_bar, question_room);
    let question = crate::text::wrap_at_spaces(question, question_room);
    // The lines of the list that it takes there, if they have room for it.
    let question_lines = match inline {
        true => (question.len() == 1).then(|| selected_first..selected_first + 1),
        false => (question.len() <= selected_last - selected_first)
            .then(|| selected_first + 1..selected_first + 1 + question.len()),
    };
    // Where the rows scroll, the question before a logout has its lines before it is asked:
    // asking moves nothing.
    if !fits && menu.current() == Setting::Logout && app.worker_live() {
        let caught = menu.logout_caught || app.may_catch();
        let its_lines = (selected_last - selected_first + 1) as u16;
        let others = inner.height.saturating_sub(its_lines);
        // In full, if all rows but its own have room for that, else in short.
        let words = [false, true].into_iter().find_map(|short| {
            let in_row = question_lines.is_some();
            let (words, needed) = logout_words(app, short, in_row, caught, hint_width);
            let needed = u16::try_from(needed).unwrap_or(u16::MAX);
            (needed <= others).then_some((words.len(), needed))
        });
        if let Some((lines, needed)) = words {
            hint_lines = hint_lines.max(hint_rows(lines));
            // The words stand below its row, which is the last one, or above it. Where neither
            // has room for what must be read, the other rows give way to it.
            if hint_lines.max(others.saturating_sub(hint_lines)) < needed {
                hint_lines = needed;
            }
        }
    }
    let visible = if fits {
        lines.len()
    } else {
        inner.height.saturating_sub(hint_lines) as usize
    };
    let max_scroll = lines.len().saturating_sub(visible);
    // Seen in the last draw, the selected row stays in sight: in a window of another size, when
    // the rows above it take more lines, and when it was clicked and says more at the bottom
    // than the row before. (`drawn` is empty once the user has scrolled.)
    let follow = menu.seen.contains(&menu.selected)
        && menu.drawn.is_some_and(|last| {
            last.inner != inner || !(menu.scroll..menu.scroll + visible).contains(&selected_first)
        });
    if fits {
        menu.scroll = 0;
        menu.reveal = false;
    } else {
        if menu.reveal || menu.editing.is_some() || follow {
            menu.reveal = false;
            if selected_first < menu.scroll {
                menu.scroll = selected_first;
            } else if selected_last >= menu.scroll + visible {
                menu.scroll = (selected_last + 1)
                    .saturating_sub(visible)
                    .min(selected_first);
            }
        }
        menu.scroll = menu.scroll.min(max_scroll);
    }
    let scrolled = Drawn {
        inner,
        first: menu.scroll,
        blank: 0,
        rows: visible,
        asked: None,
    };
    let in_sight = |drawn: &Drawn| {
        let rows = drawn.rows.saturating_sub(usize::from(drawn.blank));
        drawn.first..drawn.first + rows
    };
    // (Pressed at the lower edge, the row may have its label in sight and not the lines
    // below it.)
    let in_row = |drawn: &Drawn| {
        let shown = in_sight(drawn);
        let its = question_lines.as_ref();
        its.is_some_and(|its| its.start >= shown.start && its.end <= shown.end)
    };
    // What the selected row does, at the bottom.
    let hint_top = |drawn: &Drawn| {
        let shown = in_sight(drawn);
        let listed = shown.len().min(lines.len().saturating_sub(shown.start)) as u16;
        drawn.blank + listed + u16::from(airy && fits)
    };
    // The words of the question, and the rows they stand on. It asks while a line of its row is
    // in sight, and leaves those lines free. Where the question or a part of what is lost
    // cannot be read, also not in short, it does not ask.
    let asks = |drawn: &Drawn| {
        let shown = in_sight(drawn);
        let start = selected_first.max(shown.start);
        let end = (selected_last + 1).min(shown.end).min(lines.len());
        [false, true].into_iter().find_map(|short| {
            if !asking || start >= end {
                return None;
            }
            let caught = menu.logout_caught;
            let (words, needed) = logout_words(app, short, in_row(drawn), caught, hint_width);
            let rows = words.len() as u16;
            let top = hint_top(drawn);
            let at = if top + rows <= inner.height {
                top..top + rows
            } else {
                let row = |line: usize| drawn.blank + (line - shown.start) as u16;
                scroll::question_rows(inner.height, row(start)..row(end), words.len())
            };
            (at.len() >= needed).then_some((words, at))
        })
    };
    // Where asking takes more, or the hint of the row before took less, the rows stay as they
    // were, and the words stand over some of them. Where these have no room so, the rows
    // scroll to where the highlighted row and its words have it.
    let stay = menu.drawn.filter(|_| asking).and_then(|last| {
        let stay = Drawn::stay(Some(last), inner, Some(selected_first))?;
        Some(Drawn {
            first: stay.first,
            blank: stay.blank,
            ..last
        })
    });
    let (mut drawn, asked) = match stay {
        None => (scrolled, asks(&scrolled)),
        Some(stay) => {
            let its = selected_first..selected_last + 1;
            let anew = Drawn {
                first: scroll::to_show(menu.scroll, its, visible, lines.len()),
                ..scrolled
            };
            let mut layouts = [stay, anew].into_iter();
            match layouts.find_map(|drawn| Some((drawn, asks(&drawn)?))) {
                Some((drawn, asked)) => (drawn, Some(asked)),
                None => (stay, None),
            }
        }
    };
    // Where it does not ask, the question is over, and the second press does not count.
    drawn.asked = asked.as_ref().and_then(|_| drawn.row_of(selected_first));
    let asks_in_row = asked.is_some() && in_row(&drawn);
    let hint_top = hint_top(&drawn);
    let (scroll, blank, visible) = (drawn.first, drawn.blank, in_sight(&drawn).len());
    menu.scroll = scroll;
    menu.selected_visible = visible > 0
        && selected_first >= scroll
        && (selected_last < scroll + visible || selected_first == scroll);
    if asks_in_row {
        for (at, line) in lines[selected_first..=selected_last].iter_mut().enumerate() {
            if let (SettingVisual::WrappedText { text, role, .. }, Some(part)) =
                (line, at.checked_sub(1))
            {
                *text = question.get(part).cloned().unwrap_or_default();
                *role = Role::Error;
            }
        }
    }
    if asked.is_some() {
        app.question_is_shown();
    }
    let (words, words_at) = asked.unwrap_or((hint, hint_top..inner.height));
    menu.drawn = Some(drawn);
    let label = |line: &SettingVisual| match line {
        SettingVisual::Inline { index, .. } | SettingVisual::WrappedLabel { index, .. } => {
            Some(*index)
        }
        SettingVisual::Heading(_)
        | SettingVisual::Blank
        | SettingVisual::WrappedCycle { .. }
        | SettingVisual::WrappedNotify { .. }
        | SettingVisual::WrappedText { .. }
        | SettingVisual::WrappedConnection { .. } => None,
    };
    let shown = lines.iter().skip(scroll).take(visible);
    menu.seen = shown.filter_map(label).collect();
    menu.page = menu.seen.len();
    // Where rows are out of sight, the edge they are beyond says so.
    let (above, below) = (scroll > 0, scroll + visible < lines.len());
    let mut y = blank;
    for line in lines.iter().skip(scroll).take(visible) {
        let rect = row(inner, y);
        y += 1;
        if words_at.contains(&(y - 1)) {
            continue;
        }
        match line {
            SettingVisual::Blank => continue,
            SettingVisual::Heading(heading) => {
                frame.render_widget(
                    Line::from(Span::styled(*heading, theme.style(Role::Muted))),
                    rect,
                );
                continue;
            }
            SettingVisual::WrappedLabel { index, setting } => {
                if rect.width < 4 {
                    continue;
                }
                let selected = menu.selected == *index;
                let label_style = if selected {
                    theme.style(Role::TitleFocused)
                } else {
                    theme.style(Role::Text)
                };
                let marker = if selected { "› " } else { "  " };
                let label_text = truncate(setting.label(), rect.width.saturating_sub(2) as usize);
                app.hits.add(rect, HitId::Setting(*index, 0));
                crate::ui::draw_line(
                    frame.buffer_mut(),
                    rect,
                    &Line::from(vec![
                        Span::styled(marker, theme.style(Role::TitleFocused)),
                        Span::styled(label_text, label_style),
                    ]),
                );
                continue;
            }
            SettingVisual::WrappedCycle { index, value } => {
                app.hits.add(rect, HitId::Setting(*index, 0));
                let mut spans = vec![Span::raw(" ".repeat(CONT_INDENT as usize))];
                spans.extend(cycle_spans(
                    app,
                    &theme,
                    *index,
                    Position::new(rect.x + CONT_INDENT, rect.y),
                    value,
                    widths.wrap_w,
                ));
                crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                continue;
            }
            SettingVisual::WrappedNotify {
                index,
                text,
                role,
                allow_btn,
            } => {
                app.hits.add(rect, HitId::Setting(*index, 0));
                let mut spans = vec![Span::raw(" ".repeat(CONT_INDENT as usize))];
                spans.extend(notify_spans(
                    app,
                    &theme,
                    *index,
                    Position::new(rect.x + CONT_INDENT, rect.y),
                    text.clone(),
                    *role,
                    *allow_btn,
                ));
                crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                continue;
            }
            SettingVisual::WrappedText { index, text, role } => {
                app.hits.add(rect, HitId::Setting(*index, 0));
                crate::ui::draw_line(
                    frame.buffer_mut(),
                    rect,
                    &Line::from(vec![
                        Span::raw(" ".repeat(CONT_INDENT as usize)),
                        Span::styled(text.clone(), theme.style(*role)),
                    ]),
                );
                continue;
            }
            SettingVisual::WrappedConnection {
                index,
                dot,
                dot_role,
                text,
                text_role,
            } => {
                app.hits.add(rect, HitId::Setting(*index, 0));
                let mut spans = vec![Span::raw(" ".repeat(CONT_INDENT as usize))];
                spans.extend(connection_spans(
                    &theme,
                    dot,
                    *dot_role,
                    text,
                    *text_role,
                    widths.wrap_w,
                ));
                crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                continue;
            }
            SettingVisual::Inline { index, setting } => {
                let index = *index;
                let setting = *setting;
                if rect.width < 4 {
                    continue;
                }
                let selected = menu.selected == index;
                let value = app.setting_value(setting);
                let label_style = if selected {
                    theme.style(Role::TitleFocused)
                } else {
                    theme.style(Role::Text)
                };
                let marker = if selected { "› " } else { "  " };
                let label_col = if rect.width >= 2 + LABEL {
                    format!("{:<width$}", setting.label(), width = LABEL as usize)
                } else {
                    truncate(setting.label(), rect.width.saturating_sub(2) as usize)
                };
                let mut spans = vec![
                    Span::styled(marker, theme.style(Role::TitleFocused)),
                    Span::styled(label_col, label_style),
                ];
                let value_x = rect.x + 2 + LABEL;
                let room = rect.right().saturating_sub(value_x) as usize;
                app.hits.add(rect, HitId::Setting(index, 0));
                match setting.kind() {
                    // The reason in place of the arrows.
                    SettingKind::Choice
                        if setting == Setting::PlaybackSpeed
                            && app.audio_speed_refused().is_some() =>
                    {
                        spans.push(Span::styled(
                            truncate(&value, room),
                            theme.style(Role::Muted),
                        ));
                    }
                    SettingKind::Choice => {
                        spans.extend(cycle_spans(
                            app,
                            &theme,
                            index,
                            Position::new(value_x, rect.y),
                            &value,
                            room,
                        ));
                    }
                    SettingKind::Switch => {
                        let (dot, role, wants_allow) = toggle_dot_role(app, setting, &value);
                        let state = truncate(&format!("{dot}{value}"), room);
                        let allow_btn = wants_allow
                            .then(|| allow_button_fit(width(&state), room))
                            .flatten();
                        spans.extend(notify_spans(
                            app,
                            &theme,
                            index,
                            Position::new(value_x, rect.y),
                            state,
                            role,
                            allow_btn,
                        ));
                    }
                    SettingKind::Text(_) => match (&mut menu.editing, selected) {
                        (Some(typed), true) => {
                            let view = typed.view(room.saturating_sub(1), false);
                            frame.set_cursor_position(Position::new(
                                (value_x + view.cursor_col as u16)
                                    .min(rect.right().saturating_sub(1)),
                                rect.y,
                            ));
                            let rest = "_".repeat(room.saturating_sub(width(&view.text)));
                            spans.push(Span::styled(view.text, theme.style(Role::Text)));
                            spans.push(Span::styled(rest, theme.style(Role::Border)));
                            app.hits.add(
                                Rect::new(rect.x, rect.y, value_x.saturating_sub(rect.x), 1),
                                HitId::InputLabel(InputTarget::DownloadDir),
                            );
                            app.hits.add(
                                Rect::new(value_x, rect.y, room as u16, 1),
                                HitId::Input(InputTarget::DownloadDir),
                            );
                        }
                        _ => spans.push(Span::styled(
                            truncate(&value, room),
                            theme.style(Role::Text),
                        )),
                    },
                    SettingKind::Page => {
                        if width(&value) <= room {
                            spans.push(Span::styled(value, theme.style(Role::Muted)));
                        }
                    }
                    SettingKind::State if setting == Setting::Connection => {
                        let (dot, dot_role, text, text_role) = connection_visual_parts(app);
                        spans.extend(connection_spans(
                            &theme, dot, dot_role, &text, text_role, room,
                        ));
                    }
                    SettingKind::State => {
                        let (text, role) = if asks_in_row && setting == Setting::Logout {
                            (question.concat(), Role::Error)
                        } else {
                            let role = state_role(app, setting, &value);
                            (value, role)
                        };
                        spans.push(Span::styled(truncate(&text, room), theme.style(role)));
                    }
                }
                crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
            }
        }
    }
    for (more, at, mark) in [(above, 0, "▲"), (below, y.saturating_sub(1), "▼")] {
        if more && inner.width > 2 && y > 0 && !words_at.contains(&at) {
            let rect = row(inner, at);
            let mark_rect = Rect::new(rect.right().saturating_sub(1), rect.y, 1, 1);
            frame.render_widget(
                Line::from(Span::styled(mark, theme.style(Role::Muted))),
                mark_rect,
            );
        }
    }
    for ((line, role), y) in words.into_iter().zip(words_at) {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(role))),
            row(inner, y),
        );
    }
}

fn fixed_field(frame: &mut Frame, theme: &Theme, rect: Rect, label: &str, value: &str) {
    if rect.width == 0 {
        return;
    }
    const LABEL: usize = 13;
    let room = (rect.width as usize).saturating_sub(LABEL + 1);
    let shown = truncate(&sanitize_line(value), room);
    let line = Line::from(vec![
        Span::styled(format!("{label:<LABEL$}"), theme.style(Role::Muted)),
        Span::raw(shown),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
}

fn login_button(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    label: &str,
    slot: usize,
    action: Action,
    form: &LoginForm,
) -> u16 {
    let busy = form.busy.is_some();
    let w = (width(label) as u16).min(area.width);
    let rect = Rect::new(area.x, area.y, w, area.height);
    button(frame, &app.theme, rect, label, !busy && form.focus == slot);
    if !busy {
        app.hits.add(rect, HitId::Do(action));
    }
    area.x + w + 2
}

/// The label of "Try again" on the login screen of a start that could not open the
/// saved session.
const TRY_AGAIN: &str = " Try again ";

/// A button of the login screen: its label, its place in the focus order, what it does.
type LoginBtn = (&'static str, usize, Action);

const LOG_IN: LoginBtn = (" Log in ", LoginForm::PASSWORD_BUTTON, Action::LoginSubmit);
const WITH_BROWSER: LoginBtn = (
    " Log in with browser ",
    LoginForm::BROWSER_BUTTON,
    Action::LoginBrowser,
);
const WITH_CODE: LoginBtn = (
    " Log in with a QR code ",
    LoginForm::CODE_BUTTON,
    Action::LoginQr,
);

const LOG_OUT: LoginBtn = (" Log out ", LoginForm::LOGOUT_BUTTON, Action::LoginLogout);

/// The button that logs in to a session again.
fn login_again(kind: ReauthKind) -> LoginBtn {
    match kind {
        ReauthKind::Password => LOG_IN,
        ReauthKind::Browser => WITH_BROWSER,
    }
}

const LOGIN_WIDTH: u16 = 64;

/// The ways to log in that the form offers for a new device, after "Try again" where the
/// saved session may open now.
fn ways_in(app: &App, form: &LoginForm) -> Vec<LoginBtn> {
    let mut ways = Vec::with_capacity(4);
    if form.can_try_again() {
        ways.push((TRY_AGAIN, LoginForm::TRY_AGAIN_BUTTON, Action::LoginRetry));
    }
    if form.offers_login() {
        ways.push(LOG_IN);
    }
    if form.allows_browser() {
        ways.push(WITH_BROWSER);
    }
    if form.allows_code() && Action::LoginQr.available_on(app.platform) {
        ways.push(WITH_CODE);
    }
    ways
}

/// The line under a homeserver on plain http ([`LoginForm::plain_http`]), in `room`
/// columns.
fn plain_http_line(app: &App, form: &LoginForm, room: usize) -> Option<&'static str> {
    if !form.plain_http() {
        return None;
    }
    // The browser app's page lets no request to such a server out (its content security
    // policy); a page that came over plain http itself may have its own server there, and
    // only such a page can have a session to log in again there.
    let elsewhere = form.no_browser.is_none() && !form.is_reauth();
    let (long, short) = if app.platform.is_browser() && elsewhere {
        (
            "The browser app can only reach https:// servers.",
            "Needs an https:// server.",
        )
    } else {
        (
            "http:// lets others read your password and who you write to.",
            "Others can read your password.",
        )
    };
    Some(if width(long) <= room { long } else { short })
}

/// What the login form asks before it logs out: as it is said where there is room, else in
/// few words. `None`: it asks nothing, or there is no room in `area` for either with the
/// control that has the focus and "Log out", which answers.
pub(super) fn logout_question(app: &App, form: &LoginForm, area: Rect) -> Option<String> {
    let reauth = form.reauth.as_ref()?;
    if app.question() != Some(&About::LogoutAtLogin) {
        return None;
    }
    let window = centered(area, LOGIN_WIDTH, u16::MAX)?;
    let columns = usize::from(window.width.saturating_sub(4));
    let rows = usize::from(window.height.saturating_sub(2));
    let (label, primary, _) = login_again(reauth.kind);
    let beside = width(label) + 2 + width(LOG_OUT.0) <= columns;
    let one_row = form.focus == LoginForm::LOGOUT_BUTTON || form.focus == primary && beside;
    let controls = if one_row { 1 } else { 2 };
    let fits =
        |words: &String| crate::text::wrap_at_spaces(words, columns).len() + controls <= rows;
    [app.logout_offer(), app.logout_offer_in_short()]
        .into_iter()
        .find(fits)
}

fn login(frame: &mut Frame, app: &mut App, area: Rect, form: &mut LoginForm) {
    if let Some(code) = &mut form.code {
        return super::qr_login::draw(frame, app, area, code);
    }
    let question = logout_question(app, form, area);
    let asks = question.is_some();
    let mut urgent_lines = match (question, &form.browser_url, &form.busy) {
        (Some(question), ..) => vec![(question, Role::Error)],
        (None, Some(url), _) => vec![(
            format!("Approve the login in your browser. If it did not open, visit:\n{url}"),
            Role::Muted,
        )],
        (None, None, Some(busy)) => vec![(sanitize(busy), Role::Muted)],
        (None, None, None) => match &form.error {
            Some(error) => vec![(sanitize(error), Role::Error)],
            None => Vec::new(),
        },
    };
    let mut note_lines = Vec::new();
    // After a start that could not open the saved session, what a login would do stays
    // said under whatever else is.
    if (urgent_lines.is_empty() || form.can_try_again())
        && let Some(note) = &form.note
    {
        note_lines.push((sanitize(note), Role::Muted));
    }
    // Why there is no login by the browser here goes with whatever else is said.
    if form.busy.is_none()
        && form.browser_url.is_none()
        && !asks
        && form.offers_login()
        && let Some(why) = form.no_browser
    {
        note_lines.push((why.to_owned(), Role::Muted));
    }
    if urgent_lines.is_empty() && note_lines.is_empty() {
        note_lines.push((
            "Use the browser login for matrix.org and other servers with single sign-on."
                .to_owned(),
            Role::Muted,
        ));
    }
    let box_w = LOGIN_WIDTH.min(area.width.saturating_sub(2));
    let inner_w = box_w.saturating_sub(4).max(1) as usize;
    let ways = ways_in(app, form);
    let labels: Vec<&str> = ways.iter().map(|(label, ..)| *label).collect();
    // Those that do not fit beside the others go on the lines under them (a narrow
    // window, or "Try again" first).
    let placed = super::devices::button_rows(&labels, inner_w);
    let reauth_buttons: Option<[LoginBtn; 2]> = form
        .reauth
        .as_ref()
        .map(|reauth| [login_again(reauth.kind), LOG_OUT]);
    let reauth_placed = reauth_buttons
        .as_ref()
        .map(|btns| super::devices::button_rows(&btns.map(|(label, ..)| label), inner_w));
    let reauth_btn_rows = reauth_placed
        .as_ref()
        .and_then(|p| p.last().map(|(row, _)| *row + 1))
        .unwrap_or(1);
    let msg_start_est: u16 = match &form.reauth {
        Some(reauth) if matches!(reauth.kind, ReauthKind::Browser) => 6 + reauth_btn_rows,
        _ if !form.offers_login() => 3,
        Some(_) => 8 + reauth_btn_rows,
        // The first line under the buttons, with a gap above it where there is room.
        None => 9.max(8 + placed.last().map_or(0, |(row, _)| *row)),
    };
    let wrap_lines = |lines: Vec<(String, Role)>| -> Vec<(String, Role)> {
        lines
            .into_iter()
            .flat_map(|(text, role)| {
                crate::text::wrap_at_spaces(&text, inner_w)
                    .into_iter()
                    .map(move |line| (line, role))
            })
            .collect()
    };
    let wrapped_urgent = wrap_lines(std::mem::take(&mut urgent_lines));
    let wrapped_notes = wrap_lines(note_lines);
    let msg_rows =
        u16::try_from(wrapped_urgent.len().saturating_add(wrapped_notes.len())).unwrap_or(u16::MAX);
    let show_paste = app.platform.is_browser()
        && form.busy.is_none()
        && form.offers_login()
        && !matches!(&form.reauth, Some(r) if r.kind == ReauthKind::Browser);
    let paste_rows = u16::from(show_paste);
    let desired_h = msg_start_est
        .saturating_add(msg_rows)
        .saturating_add(paste_rows)
        .saturating_add(2)
        .max(15);
    let Some(rect) = centered(area, LOGIN_WIDTH, desired_h) else {
        return;
    };
    if asks {
        app.question_is_shown();
    }
    let quit = Action::Quit.available_on(app.platform).then(|| {
        app.keymap
            .label_in(Context::Global, Action::Quit)
            .or_else(|| app.keymap.label_for(Action::Quit))
            .unwrap_or("Ctrl-Q")
    });
    let footer = match (form.busy.is_some(), quit) {
        // Opening the saved session again cannot be stopped, nor a login being saved.
        (true, Some(quit)) if form.cannot_stop() => format!("{quit} quit"),
        (true, None) if form.cannot_stop() => "Wait a moment".to_owned(),
        (true, Some(quit)) => format!("Esc cancel · {quit} quit"),
        (true, None) => "Esc cancel".to_owned(),
        (false, quit) => {
            // On "Log out", with what it loses shown, Enter is that.
            let enter = if form.focus == LoginForm::LOGOUT_BUTTON && asks {
                "Enter log out"
            } else {
                "Enter continue"
            };
            let mut footer = format!("Tab next · {enter}");
            if form.is_reauth() {
                footer.push_str(if asks {
                    " · Esc back"
                } else {
                    " · Esc log out"
                });
            }
            if let Some(quit) = quit {
                footer.push_str(&format!(" · {quit} quit"));
            }
            footer
        }
    };
    let title = if form.is_reauth() {
        "Re-authenticate session"
    } else if form.can_try_again() {
        "Your session did not open"
    } else {
        "Log in to Matrix"
    };
    let inner = popup(frame, app, area, rect, title, &footer);
    let busy = form.busy.is_some();

    if inner.height
        < msg_start_est
            .saturating_add(msg_rows)
            .saturating_add(paste_rows)
    {
        let plain = plain_http_line(app, form, usize::from(inner.width));
        let notes = plain
            .map(|line| (line.to_owned(), Role::Error))
            .into_iter()
            .chain(wrapped_notes)
            .collect();
        login_short(frame, app, inner, form, (asks, wrapped_urgent), notes);
        return;
    }

    let mut cursor = None;
    let msg_start = if let Some(reauth) = &form.reauth {
        fixed_field(
            frame,
            &app.theme,
            row(inner, 1),
            "Homeserver",
            &form.homeserver,
        );
        // In the gap between the two, as on the login screen.
        if let Some(line) = plain_http_line(app, form, usize::from(inner.width)) {
            frame.render_widget(
                Line::from(Span::styled(line, app.theme.style(Role::Error))),
                row(inner, 2),
            );
        }
        fixed_field(frame, &app.theme, row(inner, 3), "Account", &reauth.user_id);
        let base_y = match reauth.kind {
            ReauthKind::Password => {
                let pw_rect = row(inner, 5);
                let (at, value_rect) = field(
                    frame,
                    &app.theme,
                    pw_rect,
                    "Password",
                    &mut form.password,
                    true,
                    !busy && form.focus == 2,
                );
                cursor = at;
                app.hits.add(pw_rect, HitId::Field(2));
                if !busy {
                    app.hits
                        .add(value_rect, HitId::Input(InputTarget::Login(2)));
                }
                7
            }
            ReauthKind::Browser => 5,
        };
        if let Some((btns, reauth_placed)) = reauth_buttons.zip(reauth_placed) {
            for ((label, slot, action), (at, x)) in btns.into_iter().zip(reauth_placed) {
                let line = row(inner, base_y + at);
                let x = line.x.saturating_add(x);
                let slice = Rect::new(x, line.y, line.right().saturating_sub(x), line.height);
                login_button(frame, app, slice, label, slot, action, form);
            }
        }
        base_y + reauth_btn_rows + 1
    } else if !form.offers_login() {
        // A newer matrix-rat's profile: trying again is all there is.
        login_button(
            frame,
            app,
            row(inner, 1),
            TRY_AGAIN,
            LoginForm::TRY_AGAIN_BUTTON,
            Action::LoginRetry,
            form,
        );
        3
    } else {
        let fields = [
            (0usize, "Homeserver", &mut form.homeserver, false),
            (1usize, "Username", &mut form.username, false),
            (2usize, "Password", &mut form.password, true),
        ];
        for (n, label, value, masked) in fields {
            let rect = row(inner, 1 + n as u16 * 2);
            let (at, value_rect) = field(
                frame,
                &app.theme,
                rect,
                label,
                value,
                masked,
                !busy && form.focus == n,
            );
            cursor = cursor.or(at);
            app.hits.add(rect, HitId::Field(n));
            if !busy {
                app.hits
                    .add(value_rect, HitId::Input(InputTarget::Login(n)));
            }
        }
        // In the gap under the homeserver, so that nothing moves while it is typed.
        if let Some(line) = plain_http_line(app, form, usize::from(inner.width)) {
            frame.render_widget(
                Line::from(Span::styled(line, app.theme.style(Role::Error))),
                row(inner, 2),
            );
        }

        for ((label, slot, action), (at, x)) in ways.into_iter().zip(placed) {
            let line = row(inner, 7 + at);
            let x = line.x.saturating_add(x);
            let slice = Rect::new(x, line.y, line.right().saturating_sub(x), line.height);
            login_button(frame, app, slice, label, slot, action, form);
        }
        msg_start_est
    };

    let theme = &app.theme;

    let avail_msg = usize::from(inner.height.saturating_sub(msg_start + paste_rows));
    for (i, (line, role)) in wrapped_urgent
        .into_iter()
        .chain(wrapped_notes)
        .take(avail_msg)
        .enumerate()
    {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(role))),
            row(inner, msg_start + i as u16),
        );
    }
    if show_paste && inner.height > msg_start {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// Priority-based short-screen layout for [`login`]: keeps the focused field (never
/// hidden), then errors/status, then the primary button, then the other fields, then the
/// secondary button and notes. Where it `asks` whether to log out, all of that and "Log out"
/// come right after the focus: there is room for them ([`logout_question`]).
fn login_short(
    frame: &mut Frame,
    app: &mut App,
    inner: Rect,
    form: &mut LoginForm,
    (asks, wrapped_urgent): (bool, Vec<(String, Role)>),
    wrapped_notes: Vec<(String, Role)>,
) {
    #[derive(Clone, Copy)]
    enum FieldSlot {
        HomeserverEdit,
        UsernameEdit,
        PasswordEdit,
        HomeserverFixed,
        AccountFixed,
    }
    impl FieldSlot {
        fn focus_slot(self) -> Option<usize> {
            match self {
                Self::HomeserverEdit => Some(0),
                Self::UsernameEdit => Some(1),
                Self::PasswordEdit => Some(2),
                Self::HomeserverFixed | Self::AccountFixed => None,
            }
        }
    }

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let busy = form.busy.is_some();
    let show_paste = app.platform.is_browser()
        && !busy
        && form.offers_login()
        && !matches!(&form.reauth, Some(r) if r.kind == ReauthKind::Browser);
    let try_again: LoginBtn = (TRY_AGAIN, LoginForm::TRY_AGAIN_BUTTON, Action::LoginRetry);
    let (fields, primary, secondary): (Vec<FieldSlot>, LoginBtn, Option<LoginBtn>) =
        if !form.offers_login() {
            (Vec::new(), try_again, None)
        } else if form.can_try_again() {
            // Trying again first; a login after it: by password, or the way that has the
            // focus (there is room for one of them only).
            let login = match form.focus {
                LoginForm::BROWSER_BUTTON => WITH_BROWSER,
                LoginForm::CODE_BUTTON => WITH_CODE,
                _ => LOG_IN,
            };
            (
                vec![
                    FieldSlot::HomeserverEdit,
                    FieldSlot::UsernameEdit,
                    FieldSlot::PasswordEdit,
                ],
                try_again,
                Some(login),
            )
        } else if let Some(reauth) = &form.reauth {
            match reauth.kind {
                ReauthKind::Password => (
                    vec![
                        FieldSlot::HomeserverFixed,
                        FieldSlot::AccountFixed,
                        FieldSlot::PasswordEdit,
                    ],
                    LOG_IN,
                    Some(LOG_OUT),
                ),
                ReauthKind::Browser => (
                    vec![FieldSlot::HomeserverFixed, FieldSlot::AccountFixed],
                    WITH_BROWSER,
                    Some(LOG_OUT),
                ),
            }
        } else {
            (
                vec![
                    FieldSlot::HomeserverEdit,
                    FieldSlot::UsernameEdit,
                    FieldSlot::PasswordEdit,
                ],
                LOG_IN,
                // The second one is the browser, or the code while that has the focus.
                ways_in(app, form)
                    .into_iter()
                    .filter(|(_, slot, _)| *slot != LoginForm::PASSWORD_BUTTON)
                    .find(|(_, slot, _)| {
                        form.focus != LoginForm::CODE_BUTTON || *slot == LoginForm::CODE_BUTTON
                    }),
            )
        };

    let buttons_same_row = secondary
        .is_some_and(|(sec, _, _)| width(primary.0) + 2 + width(sec) <= usize::from(inner.width));

    let mut rem = usize::from(inner.height);
    let mut show_field = vec![false; fields.len()];
    let mut show_primary = false;
    let mut show_secondary = false;
    let mut show_urgent = 0usize;

    // 1. Focused control (the focused field is never hidden).
    let focused_field_idx = if busy {
        None
    } else {
        fields
            .iter()
            .position(|f| f.focus_slot() == Some(form.focus))
    };
    if let Some(idx) = focused_field_idx {
        show_field[idx] = true;
        rem -= 1;
    } else if !busy && form.focus == primary.1 {
        show_primary = true;
        rem -= 1;
    } else if !busy && secondary.is_some_and(|(_, slot, _)| form.focus == slot) {
        show_secondary = true;
        rem -= 1;
    } else if !busy && let Some(idx) = fields.iter().position(|f| f.focus_slot().is_some()) {
        show_field[idx] = true;
        rem -= 1;
    }

    // 2. The question with its answer, or the first line of any error / active status ahead of
    //    the primary button.
    if asks {
        if !show_secondary && !(show_primary && buttons_same_row) {
            rem = rem.saturating_sub(1);
        }
        show_secondary = true;
        show_urgent = wrapped_urgent.len().min(rem);
        rem -= show_urgent;
    } else if !wrapped_urgent.is_empty() && rem > 0 {
        show_urgent = 1;
        rem -= 1;
    }

    // 3. Primary button (skipped while busy: buttons are inert and status/URL lines take
    //    priority on short terminals).
    if !busy && !show_primary {
        if show_secondary && buttons_same_row {
            show_primary = true;
        } else if rem > 0 {
            show_primary = true;
            rem -= 1;
        }
    }

    // 3b. In reauth, keep the secondary button ("Log out") visible ahead of extra urgent
    //     lines and read-only fixed fields so the user is never stranded without a way
    //     out on narrow, low screens where the two buttons wrap onto separate rows.
    if !busy && form.is_reauth() && secondary.is_some() && !show_secondary {
        if show_primary && buttons_same_row {
            show_secondary = true;
        } else if rem > 0 {
            show_secondary = true;
            rem -= 1;
        }
    }

    // 4. Remaining lines of error / active status.
    let extra_urgent = wrapped_urgent.len().saturating_sub(show_urgent).min(rem);
    show_urgent += extra_urgent;
    rem -= extra_urgent;

    // 5. Other editable fields first (ordered by proximity to the focused field so e.g.
    //    Username stays above Password when only one extra field fits, while rendering
    //    in natural order). Read-only fixed fields wait until after the secondary button.
    let anchor = focused_field_idx.unwrap_or(fields.len().saturating_sub(1));
    let mut other_editable: Vec<usize> = (0..fields.len())
        .filter(|&i| !show_field[i] && fields[i].focus_slot().is_some())
        .collect();
    other_editable.sort_by_key(|&i| (i.abs_diff(anchor), i));
    for idx in other_editable {
        if rem == 0 {
            break;
        }
        show_field[idx] = true;
        rem -= 1;
    }

    // 6. Secondary button (free if it fits beside primary on the same row; skipped while busy).
    if !busy && secondary.is_some() && !show_secondary {
        if show_primary && buttons_same_row {
            show_secondary = true;
        } else if rem > 0 {
            show_secondary = true;
            rem -= 1;
        }
    }

    // 6b. Read-only fixed fields (Homeserver / Account) if room remains.
    for (idx, slot) in fields.iter().enumerate() {
        if !show_field[idx] && slot.focus_slot().is_none() {
            if rem == 0 {
                break;
            }
            show_field[idx] = true;
            rem -= 1;
        }
    }

    // 7. Browser-only "Paste text" row if room remains after fields, errors, and buttons.
    let show_paste_row = show_paste && rem > 0;
    if show_paste_row {
        rem -= 1;
    }

    // 8. Muted notes if room remains.
    let show_notes = wrapped_notes.len().min(rem);
    rem -= show_notes;

    // 9. Optional blank breathing rows from any remaining slack.
    let has_fields = show_field.iter().any(|&b| b);
    let has_buttons = show_primary || show_secondary;
    let has_msg = show_urgent + show_notes > 0;
    let gap_fb = usize::from(has_fields && has_buttons && rem > 0);
    rem -= gap_fb;
    let gap_bm = usize::from((has_fields || has_buttons) && has_msg && rem > 0);

    let mut y = 0u16;
    let mut cursor = None;
    for (idx, slot) in fields.into_iter().enumerate() {
        if !show_field[idx] {
            continue;
        }
        let rect = row(inner, y);
        y += 1;
        match slot {
            FieldSlot::HomeserverEdit => {
                let (at, value_rect) = field(
                    frame,
                    &app.theme,
                    rect,
                    "Homeserver",
                    &mut form.homeserver,
                    false,
                    !busy && form.focus == 0,
                );
                cursor = cursor.or(at);
                app.hits.add(rect, HitId::Field(0));
                if !busy {
                    app.hits
                        .add(value_rect, HitId::Input(InputTarget::Login(0)));
                }
            }
            FieldSlot::UsernameEdit => {
                let (at, value_rect) = field(
                    frame,
                    &app.theme,
                    rect,
                    "Username",
                    &mut form.username,
                    false,
                    !busy && form.focus == 1,
                );
                cursor = cursor.or(at);
                app.hits.add(rect, HitId::Field(1));
                if !busy {
                    app.hits
                        .add(value_rect, HitId::Input(InputTarget::Login(1)));
                }
            }
            FieldSlot::PasswordEdit => {
                let (at, value_rect) = field(
                    frame,
                    &app.theme,
                    rect,
                    "Password",
                    &mut form.password,
                    true,
                    !busy && form.focus == 2,
                );
                cursor = cursor.or(at);
                app.hits.add(rect, HitId::Field(2));
                if !busy {
                    app.hits
                        .add(value_rect, HitId::Input(InputTarget::Login(2)));
                }
            }
            FieldSlot::HomeserverFixed => {
                fixed_field(frame, &app.theme, rect, "Homeserver", &form.homeserver);
            }
            FieldSlot::AccountFixed => {
                if let Some(reauth) = &form.reauth {
                    fixed_field(frame, &app.theme, rect, "Account", &reauth.user_id);
                }
            }
        }
    }

    y += gap_fb as u16;
    if show_primary && show_secondary && buttons_same_row {
        let buttons = row(inner, y);
        y += 1;
        let x = login_button(frame, app, buttons, primary.0, primary.1, primary.2, form);
        if let Some((sec_label, sec_slot, sec_action)) = secondary {
            let slice = Rect::new(
                x,
                buttons.y,
                buttons.right().saturating_sub(x),
                buttons.height,
            );
            login_button(frame, app, slice, sec_label, sec_slot, sec_action, form);
        }
    } else {
        if show_primary {
            let buttons = row(inner, y);
            y += 1;
            login_button(frame, app, buttons, primary.0, primary.1, primary.2, form);
        }
        if show_secondary && let Some((sec_label, sec_slot, sec_action)) = secondary {
            let buttons = row(inner, y);
            y += 1;
            login_button(frame, app, buttons, sec_label, sec_slot, sec_action, form);
        }
    }

    y += gap_bm as u16;
    let theme = &app.theme;
    let msg_limit = if show_paste_row {
        inner.height.saturating_sub(1)
    } else {
        inner.height
    };
    for (line, role) in wrapped_urgent
        .into_iter()
        .take(show_urgent)
        .chain(wrapped_notes.into_iter().take(show_notes))
    {
        if y >= msg_limit {
            break;
        }
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(role))),
            row(inner, y),
        );
        y += 1;
    }
    if show_paste_row {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

fn recovery(frame: &mut Frame, app: &mut App, area: Rect, form: &mut RecoveryForm) {
    // The key of the identity before opens nothing that would verify this device.
    let explanation = if app.verify.security.is_some_and(|now| now.replaced) {
        "Your account's identity was replaced. Enter the recovery key (or passphrase) made after \
         that: the one from before does not fit any more."
    } else {
        "This is a new device. Enter your recovery key (or passphrase) so it can read your \
         encrypted messages."
    };
    let box_w = 70u16.min(area.width.saturating_sub(2));
    let inner_w = box_w.saturating_sub(4).max(1) as usize;
    let expl_lines = crate::text::wrap_at_spaces(explanation, inner_w);
    let full_expl = u16::try_from(expl_lines.len()).unwrap_or(u16::MAX);
    // Spacious layout: top blank(1) + explanation + blank(1) + field(1) + blank(1) +
    // buttons(1) + blank(1) + status(3) + 2 borders = 11 + full_expl (13 on desktop).
    let desired_h = full_expl.saturating_add(11);
    let Some(rect) = centered(area, 70, desired_h) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Unlock encrypted history",
        "Enter unlock · Esc later",
    );
    let theme = &app.theme;
    let show_paste = app.platform.is_browser() && !form.busy;
    let has_status = form.busy || form.error.is_some();
    let status_min = u16::from(has_status);
    let paste_min = u16::from(show_paste && inner.height >= 3 + status_min);
    let paste_y = (paste_min == 1).then(|| inner.height - 1);
    let body_h = inner.height.saturating_sub(paste_min);
    // On short screens, the explanation gives way first so the field, buttons, and any
    // error/status remain visible.
    let (top_pad, expl_h, field_y, btn_y, err_y) = if inner.height >= full_expl.saturating_add(9) {
        let fy = 1 + full_expl + 1;
        (1u16, full_expl, fy, fy + 2, fy + 4)
    } else {
        let fb_gap = u16::from(body_h >= 4 + status_min);
        let bs_gap = u16::from(has_status && body_h >= 5);
        let controls = 1 + fb_gap + 1 + bs_gap + status_min;
        let spare = body_h.saturating_sub(controls);
        let (eh, egap) = if spare >= 2 {
            (full_expl.min(spare - 1), 1)
        } else {
            (0, 0)
        };
        let fy = eh + egap;
        let by = fy + 1 + fb_gap;
        let ey = by + 1 + bs_gap;
        (0u16, eh, fy, by, ey)
    };
    for (i, line) in expl_lines.into_iter().take(usize::from(expl_h)).enumerate() {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(Role::Muted))),
            row(inner, top_pad + i as u16),
        );
    }
    let field_row = row(inner, field_y);
    let (cursor, value_rect) = field(
        frame,
        theme,
        field_row,
        "Recovery key",
        &mut form.key,
        false,
        !form.busy,
    );
    if !form.busy {
        app.hits
            .add(field_row, HitId::InputLabel(InputTarget::Recovery));
        app.hits
            .add(value_rect, HitId::Input(InputTarget::Recovery));
    }
    let buttons = row(inner, btn_y);
    if !form.busy {
        let mut x = buttons.x;
        for (label, action, primary) in [
            (" Unlock ", Action::RecoverySubmit, true),
            (" Later ", Action::CloseModal, false),
        ] {
            let w = (width(label) as u16).min(buttons.right().saturating_sub(x));
            let rect = Rect::new(x, buttons.y, w, buttons.height);
            button(frame, theme, rect, label, primary);
            app.hits.add(rect, HitId::Do(action));
            x += w + 2;
        }
    }
    let (text, role) = match (&form.error, form.busy) {
        (_, true) => ("Unlocking…".to_owned(), Role::Muted),
        (Some(error), false) => (error.clone(), Role::Error),
        (None, false) => (String::new(), Role::Muted),
    };
    let err_end = paste_y.unwrap_or(inner.height);
    frame.render_widget(
        Paragraph::new(text)
            .style(theme.style(role))
            .wrap(Wrap { trim: false }),
        Rect::new(
            inner.x,
            inner.y + err_y.min(err_end),
            inner.width,
            err_end.saturating_sub(err_y),
        ),
    );
    if let Some(py) = paste_y {
        draw_paste_text(frame, app, row(inner, py));
    }
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// Maximum desktop outer width for the emoji picker: `inner.width = 51` gives 17 emoji
/// columns (`17 * EMOJI_CELL == 51`) and fits all 11 category tabs (`Recent`, `Custom`,
/// 9 Unicode groups) plus the longest category label (`"Smileys & Emotion"`) without
/// truncation.
pub(crate) const EMOJI_POPUP_MAX_WIDTH: u16 = 55;
/// Maximum desktop outer height for the emoji picker: `inner.height = 14` gives room for
/// the search row, category tabs, hairline rule, continuous sectioned grid, and preview
/// footer while bounding a desktop page cleanly.
pub(crate) const EMOJI_POPUP_MAX_HEIGHT: u16 = 16;

/// Responsive outer size `(width, height)` for the emoji picker popup, or `None` when
/// the viewport is too small to draw it meaningfully.
pub(crate) fn emoji_popup_size(area: Rect, touch: bool) -> Option<(u16, u16)> {
    let width = if touch {
        area.width.saturating_sub(2).min(72)
    } else {
        ((u32::from(area.width) * 60) / 100)
            .clamp(48, u32::from(EMOJI_POPUP_MAX_WIDTH))
            .min(u32::from(area.width.saturating_sub(2))) as u16
    };
    let height = if touch {
        area.height.saturating_sub(1).min(24)
    } else {
        ((u32::from(area.height) * 60) / 100)
            .clamp(15, u32::from(EMOJI_POPUP_MAX_HEIGHT))
            .min(u32::from(area.height.saturating_sub(1))) as u16
    };
    (width >= 12 && height >= 3).then_some((width, height))
}

/// Computes the visible category-bar pills inside `width` columns, scrolling when needed
/// so `active` stays in view. Returns `(left_overflow, right_overflow, pills)` where each
/// pill is `(category, rel_x, pill_width)`.
pub(crate) fn category_bar_layout(
    cats: &[EmojiCategory],
    active: EmojiCategory,
    width: u16,
    touch: bool,
) -> (bool, bool, Vec<(EmojiCategory, u16, u16)>) {
    if cats.is_empty() || width == 0 {
        return (false, false, Vec::new());
    }
    let pill_w = |cat: EmojiCategory| -> u16 {
        let icon_w = crate::text::width(cat.icon()) as u16;
        if touch { icon_w.max(3) } else { icon_w }
    };
    let gap: u16 = if width >= 32 || touch { 1 } else { 0 };
    let span_width = |start: usize, end: usize| -> u16 {
        let mut total = 0u16;
        for (i, &cat) in cats[start..end].iter().enumerate() {
            if i > 0 {
                total = total.saturating_add(gap);
            }
            total = total.saturating_add(pill_w(cat));
        }
        total
    };
    if span_width(0, cats.len()) <= width {
        let mut x = 0u16;
        let mut items = Vec::with_capacity(cats.len());
        for &cat in cats {
            let w = pill_w(cat);
            items.push((cat, x, w));
            x = x.saturating_add(w).saturating_add(gap);
        }
        return (false, false, items);
    }

    let active_idx = cats.iter().position(|&c| c == active).unwrap_or(0);
    // Pick the earliest start index whose visible slice still includes `active_idx`,
    // reserving 1 column for `‹` when `start > 0` and 1 column for `›` when `end < len`.
    let mut chosen: Option<(usize, usize)> = None;
    for start in 0..=active_idx {
        let left_res = u16::from(start > 0);
        let mut end = start;
        while end < cats.len() {
            let next_end = end + 1;
            let right_res = u16::from(next_end < cats.len());
            let avail = width.saturating_sub(left_res + right_res);
            if span_width(start, next_end) <= avail {
                end = next_end;
            } else {
                break;
            }
        }
        if end > active_idx {
            chosen = Some((start, end));
            break;
        }
    }

    let Some((start, end)) = chosen else {
        // Ultra-narrow fallback: show the active tab alone if it fits without arrows.
        let w = pill_w(cats[active_idx]);
        if w <= width {
            return (false, false, vec![(cats[active_idx], 0, w)]);
        }
        return (false, false, Vec::new());
    };

    let left_more = start > 0;
    let right_more = end < cats.len();
    let mut x = u16::from(left_more);
    let mut items = Vec::with_capacity(end - start);
    for &cat in &cats[start..end] {
        let w = pill_w(cat);
        items.push((cat, x, w));
        x = x.saturating_add(w).saturating_add(gap);
    }
    (left_more, right_more, items)
}

fn emoji(frame: &mut Frame, app: &mut App, area: Rect, picker: &mut EmojiPicker) {
    // On the browser, the native HTML `#emoji-overlay` replaces the ASCII box; keep the
    // dimmed backdrop, swallow clicks outside, and request only the custom pack pictures
    // reported as visible (or near view) by the browser DOM.
    if app.platform.is_browser() {
        super::dim_backdrop(frame, app, area, None);
        app.hits.add(area, HitId::Backdrop);
        if let Some(visible) = &picker.browser_visible_emotes {
            app.images.request_emotes(
                visible
                    .iter()
                    .take(crate::modal::MAX_BROWSER_PICKER_EMOTE_REQUESTS)
                    .filter_map(|&idx| {
                        let Pick::Custom(at) = picker.results.get(idx).copied()? else {
                            return None;
                        };
                        Some(picker.custom.get(at)?.url.as_str())
                    }),
            );
        }
        return;
    }
    // Sits above the composer's right end, next to the button that opens it.
    // Clean Option A top-tab TUI: keeps 55×16 cap on desktop and fits 80×24 with its hint
    // line, with underline active tabs, hairline rule, continuous sectioned grid, per-pack
    // `[● all rooms]` headers, soft highlight, slim scrollbar, and 1-line preview footer.
    let touch = app.coarse_pointer;
    let anchor = app.composer_view.area;
    let Some((width, height)) = emoji_popup_size(area, touch) else {
        return;
    };
    let right = if anchor.width > 0 {
        (anchor.right() + 5).min(area.right())
    } else {
        area.right()
    };
    let bottom = if anchor.height > 0 {
        anchor
            .y
            .saturating_sub(1)
            .max(area.y + height)
            .min(area.bottom())
    } else {
        area.bottom()
    };
    let rect = Rect::new(
        right.saturating_sub(width).max(area.x),
        bottom.saturating_sub(height).max(area.y),
        width,
        height,
    );
    let has_global_target = picker.selected_global_target().is_some();
    let footer = match (picker.react_to.is_some(), has_global_target) {
        (true, true) => "Enter react · Tab all rooms · Esc close",
        (true, false) => "Alt-←→ section · Enter react · Esc close",
        (false, true) => "Enter insert · Tab all rooms · Esc close",
        (false, false) => "Enter insert · Shift+Enter more · Esc close",
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        if picker.react_to.is_some() {
            "React"
        } else {
            "Emoji"
        },
        footer,
    );
    let theme = &app.theme;
    if inner.height == 0 || inner.width < EMOJI_CELL {
        return;
    }

    // Row 0: search field.
    let search = row(inner, 0);
    let max_cols = (search.width as usize).saturating_sub(3);
    let view = picker.query.view(max_cols, false);
    let line = if picker.query.is_empty() {
        Line::from(vec![
            Span::styled("⌕ ", theme.style(Role::StatusKey)),
            Span::styled("Search…", theme.style(Role::Placeholder)),
        ])
    } else {
        Line::from(vec![
            Span::styled("⌕ ", theme.style(Role::StatusKey)),
            Span::raw(view.text),
        ])
    };
    crate::ui::draw_line(frame.buffer_mut(), search, &line);
    frame.set_cursor_position(Position::new(
        (search.x + 2 + view.cursor_col as u16).min(search.right().saturating_sub(1)),
        search.y,
    ));
    app.hits.add(
        Rect::new(search.x, search.y, 2.min(search.width), 1),
        HitId::InputLabel(InputTarget::EmojiQuery),
    );
    app.hits.add(
        Rect::new(search.x + 2, search.y, search.width.saturating_sub(2), 1),
        HitId::Input(InputTarget::EmojiQuery),
    );

    let cat_h: u16 = if touch { EMOJI_ROW_HEIGHT_TOUCH } else { 1 };
    let min_grid_h: u16 = if touch { EMOJI_ROW_HEIGHT_TOUCH } else { 1 };
    let show_info = inner.height >= 3;
    let show_cats = inner.height >= 1 + cat_h + min_grid_h + u16::from(show_info);
    let show_rule = show_cats && inner.height >= 1 + cat_h + 1 + min_grid_h + u16::from(show_info);
    if show_cats {
        // Category bar: underline + accent active tab (never solid Role::Pill fill).
        let cat_bar = Rect::new(inner.x, inner.y + 1, inner.width, cat_h);
        let cats = picker.categories();
        let (left_more, right_more, tabs) =
            category_bar_layout(cats, picker.category, cat_bar.width, touch);
        if left_more {
            frame.render_widget(
                Line::from(Span::styled("‹", theme.style(Role::Muted))),
                Rect::new(cat_bar.x, cat_bar.y, 1, 1),
            );
        }
        let mut tabs_right = cat_bar.x;
        for (cat, rel_x, pill_w) in tabs {
            let tab_rect = Rect::new(cat_bar.x + rel_x, cat_bar.y, pill_w, cat_h);
            let draw_row = Rect::new(tab_rect.x, tab_rect.y, tab_rect.width, 1);
            let active = !picker.is_searching() && cat == picker.category;
            let style = if active {
                theme
                    .style(Role::TitleFocused)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                theme.style(Role::Muted)
            };
            let icon = cat.icon();
            let icon_w = crate::text::width(icon) as u16;
            let text = if pill_w > icon_w && icon_w == 1 {
                format!(" {icon} ")
            } else {
                icon.to_owned()
            };
            crate::ui::draw_line(
                frame.buffer_mut(),
                draw_row,
                &Line::from(Span::styled(text, style)),
            );
            // After drawing: rendering a wide glyph resets the style of its second column.
            if active {
                frame.buffer_mut().set_style(draw_row, style);
            }
            if let Some(all_idx) = EmojiCategory::ALL.iter().position(|&c| c == cat) {
                app.hits.add(tab_rect, HitId::EmojiCategory(all_idx));
            }
            tabs_right = tab_rect.right();
        }
        if right_more {
            frame.render_widget(
                Line::from(Span::styled("›", theme.style(Role::Muted))),
                Rect::new(cat_bar.right().saturating_sub(1), cat_bar.y, 1, 1),
            );
        } else {
            // On wider viewports, show the active section name (or "Search" while
            // searching across all categories) beside the tabs.
            let active_label = if picker.is_searching() {
                "Search"
            } else {
                picker.category.label()
            };
            let label_w = crate::text::width(active_label) as u16;
            if tabs_right.saturating_add(2).saturating_add(label_w) <= cat_bar.right() {
                let label_rect = Rect::new(
                    cat_bar.right().saturating_sub(label_w),
                    cat_bar.y,
                    label_w,
                    1,
                );
                frame.render_widget(
                    Line::from(Span::styled(active_label, theme.style(Role::Muted))),
                    label_rect,
                );
            }
        }
    }

    if show_rule {
        let rule_row = row(inner, 1 + cat_h);
        frame.render_widget(
            Line::from(Span::styled(
                "─".repeat(usize::from(rule_row.width)),
                theme.style(Role::Border),
            )),
            rule_row,
        );
    }

    let grid_top = 1 + if show_cats { cat_h } else { 0 } + u16::from(show_rule);
    let grid_height = inner.height.saturating_sub(grid_top + u16::from(show_info));
    if grid_height == 0 {
        return;
    }
    let grid = Rect::new(inner.x, inner.y + grid_top, inner.width, grid_height);
    picker.kitty_custom_tiles = app.images.is_kitty();
    picker.emoji_cell = if touch { EMOJI_CELL_TOUCH } else { EMOJI_CELL };
    picker.custom_cell = if picker.kitty_custom_tiles {
        picker.emoji_cell
    } else if touch {
        CUSTOM_CELL_TOUCH
    } else {
        CUSTOM_CELL
    };
    picker.cell_height = if touch { EMOJI_ROW_HEIGHT_TOUCH } else { 1 };
    picker.columns = (grid.width / picker.emoji_cell).max(1) as usize;
    picker.custom_columns = (grid.width / picker.custom_cell).max(1) as usize;
    picker.grid_height = grid.height;
    picker.rows = (grid.height / picker.cell_height).max(1) as usize;

    let layout = picker.grid_layout();
    let max_scroll = picker.max_scroll_for_height(&layout, grid.height);
    if let Some(sec_idx) = picker.reveal_header.take() {
        picker.reveal = false;
        if let Some(header_row) = layout
            .iter()
            .position(|row| matches!(row.kind, GridRowKind::Header(idx) if idx == sec_idx))
        {
            picker.scroll = header_row.min(max_scroll);
        }
    } else if picker.reveal {
        picker.reveal = false;
        if let Some(sel_row) = layout.iter().position(|r| match r.kind {
            GridRowKind::Items { start, end, .. } => (start..end).contains(&picker.selected),
            GridRowKind::Header(_) => false,
        }) {
            if sel_row < picker.scroll {
                picker.scroll = if sel_row > 0
                    && matches!(
                        layout.get(sel_row - 1).map(|r| &r.kind),
                        Some(GridRowKind::Header(_))
                    ) {
                    sel_row - 1
                } else {
                    sel_row
                };
            } else {
                while picker.scroll < sel_row {
                    let span_h: u16 = layout[picker.scroll..=sel_row]
                        .iter()
                        .map(|r| r.height)
                        .fold(0u16, u16::saturating_add);
                    if span_h <= grid.height {
                        break;
                    }
                    picker.scroll += 1;
                }
            }
        }
    }
    picker.scroll = picker.scroll.min(max_scroll);

    if picker.results.is_empty() {
        frame.render_widget(
            Line::from(Span::styled("no emoji found", theme.style(Role::Muted))),
            grid,
        );
    }

    let mut pictures: Vec<(Rect, String)> = Vec::new();
    let mut wanted: Vec<String> = Vec::new();
    let mut y = grid.y;
    for vis_row in layout.iter().skip(picker.scroll) {
        if y >= grid.bottom() {
            break;
        }
        if y.saturating_add(vis_row.height) > grid.bottom() && y > grid.y {
            break;
        }
        let row_h = vis_row.height.min(grid.bottom().saturating_sub(y));
        match vis_row.kind {
            GridRowKind::Header(sec_idx) => {
                let header_rect = Rect::new(grid.x, y, grid.width, 1);
                if let Some(sec) = picker.sections().get(sec_idx) {
                    let title_style = theme.style(Role::Muted).add_modifier(Modifier::BOLD);
                    if let Some(target) = &sec.pack_target {
                        let toggle = if target.is_enabled_globally {
                            "[● all rooms]"
                        } else {
                            "[○ all rooms]"
                        };
                        let toggle_w = crate::text::width(toggle);
                        if usize::from(header_rect.width) >= toggle_w + 2 {
                            let title_max =
                                usize::from(header_rect.width).saturating_sub(toggle_w + 1);
                            let shown_title = truncate(&sec.title, title_max);
                            let gap = usize::from(header_rect.width)
                                .saturating_sub(crate::text::width(&shown_title) + toggle_w);
                            let toggle_style = if target.is_enabled_globally {
                                theme.style(Role::StatusKey)
                            } else {
                                theme.style(Role::Muted)
                            };
                            crate::ui::draw_line(
                                frame.buffer_mut(),
                                header_rect,
                                &Line::from(vec![
                                    Span::styled(shown_title, title_style),
                                    Span::raw(" ".repeat(gap)),
                                    Span::styled(toggle, toggle_style),
                                ]),
                            );
                            let pill_rect = Rect::new(
                                header_rect.right().saturating_sub(toggle_w as u16),
                                header_rect.y,
                                toggle_w as u16,
                                1,
                            );
                            app.hits.add(pill_rect, HitId::EmojiPackGlobal(sec_idx));
                        } else {
                            crate::ui::draw_line(
                                frame.buffer_mut(),
                                header_rect,
                                &Line::from(Span::styled(
                                    truncate(&sec.title, usize::from(header_rect.width)),
                                    title_style,
                                )),
                            );
                        }
                    } else {
                        crate::ui::draw_line(
                            frame.buffer_mut(),
                            header_rect,
                            &Line::from(Span::styled(
                                truncate(&sec.title, usize::from(header_rect.width)),
                                title_style,
                            )),
                        );
                    }
                }
            }
            GridRowKind::Items {
                start, end, cell, ..
            } => {
                for n in start..end {
                    let Some(pick) = picker.results.get(n) else {
                        continue;
                    };
                    let x = ((n - start) as u16).saturating_mul(cell);
                    let cell_rect =
                        Rect::new(grid.x + x, y, cell.min(grid.width.saturating_sub(x)), row_h);
                    if cell_rect.width == 0 || cell_rect.height == 0 {
                        continue;
                    }
                    let draw_row = Rect::new(cell_rect.x, cell_rect.y, cell_rect.width, 1);
                    match pick {
                        Pick::Unicode(emoji) => {
                            if touch && cell_rect.width >= 4 {
                                frame.render_widget(
                                    Line::from(format!(" {}", emoji.as_str())),
                                    draw_row,
                                );
                            } else {
                                crate::ui::draw_line(
                                    frame.buffer_mut(),
                                    draw_row,
                                    &Line::from(emoji.as_str()),
                                );
                            }
                        }
                        Pick::Custom(at) => {
                            let Some(custom) = picker.custom.get(*at) else {
                                continue;
                            };
                            if picker.kitty_custom_tiles {
                                let ready = app.images.emote_ready(&custom.url);
                                let draw_x = if touch && cell_rect.width >= 4 {
                                    cell_rect.x + 1
                                } else {
                                    cell_rect.x
                                };
                                let tile_rect = Rect::new(
                                    draw_x,
                                    cell_rect.y,
                                    EMOTE_CELLS.0.min(cell_rect.right().saturating_sub(draw_x)),
                                    EMOTE_CELLS.1,
                                );
                                if ready {
                                    crate::ui::draw_line(
                                        frame.buffer_mut(),
                                        tile_rect,
                                        &Line::from(crate::rich::EMOTE_BOX),
                                    );
                                    pictures.push((tile_rect, custom.url.clone()));
                                } else {
                                    let (fallback, _) = split_at_width(
                                        &custom.shortcode,
                                        usize::from(tile_rect.width),
                                    );
                                    let shown = if crate::text::width(fallback) == 0 {
                                        "▫"
                                    } else {
                                        fallback
                                    };
                                    crate::ui::draw_line(
                                        frame.buffer_mut(),
                                        tile_rect,
                                        &Line::from(Span::styled(shown, theme.style(Role::Muted))),
                                    );
                                }
                                wanted.push(custom.url.clone());
                            } else {
                                let name = format!(":{}:", custom.shortcode);
                                let room = usize::from(cell_rect.width.saturating_sub(1));
                                frame.render_widget(
                                    Line::from(Span::styled(
                                        truncate(&name, room),
                                        theme.style(Role::Text),
                                    )),
                                    draw_row,
                                );
                            }
                        }
                    }
                    // After drawing: rendering a wide glyph resets the style of its second column.
                    if n == picker.selected {
                        frame.buffer_mut().set_style(
                            cell_rect,
                            theme
                                .style(Role::MessageSelected)
                                .add_modifier(Modifier::BOLD),
                        );
                    }
                    app.hits.add(cell_rect, HitId::Emoji(n));
                }
            }
        }
        y = y.saturating_add(row_h);
    }

    // Slim vertical scrollbar in the right padding column when content exceeds viewport.
    if max_scroll > 0 && grid.height > 0 && inner.right() < rect.right().saturating_sub(1) {
        let bar_x = inner.right();
        let track_h = usize::from(grid.height);
        let thumb_h = (track_h * track_h / layout.len().max(1)).clamp(1, track_h);
        let thumb_pos = (picker.scroll * (track_h - thumb_h)) / max_scroll;
        for row_off in 0..track_h {
            let (glyph, role) = if (thumb_pos..thumb_pos + thumb_h).contains(&row_off) {
                ("┃", Role::Muted)
            } else {
                (" ", Role::Text)
            };
            frame.render_widget(
                Line::from(Span::styled(glyph, theme.style(role))),
                Rect::new(bar_x, grid.y + row_off as u16, 1, 1),
            );
        }
    }

    // Pictures last, over the highlight: it stays behind their transparent parts.
    for (tile_rect, url) in pictures {
        super::image::draw_emote(frame, &mut app.images, theme, &url, tile_rect, false);
    }
    if !wanted.is_empty() {
        app.images.request_emotes(wanted.iter().map(String::as_str));
    }

    if show_info && let Some(selected) = picker.selected() {
        let mut name = match selected {
            Pick::Unicode(emoji) => match emoji.shortcode() {
                Some(code) => format!("{} {}  :{code}:", emoji.as_str(), emoji.name()),
                None => format!("{} {}", emoji.as_str(), emoji.name()),
            },
            Pick::Custom(at) => picker
                .custom
                .get(at)
                .map(|custom| format!(":{}:  {}", custom.shortcode, custom.pack_name))
                .unwrap_or_default(),
        };
        if picker.is_recent(picker.selected) {
            name.push_str(" · recent");
        }
        let info_rect = row(inner, inner.height - 1);
        crate::ui::draw_line(
            frame.buffer_mut(),
            info_rect,
            &Line::from(Span::styled(
                truncate(&name, usize::from(info_rect.width)),
                theme.style(Role::Muted),
            )),
        );
    }
}

fn ignored_users(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    popup_state: &mut IgnoredUsersPopup,
) {
    let list_rows = popup_state.filtered.len().clamp(3, 12) as u16;
    let Some(rect) = centered(area, 64, list_rows + 6) else {
        popup_state.guard.hidden();
        return;
    };
    popup_state.guard.drawn();
    let highlighted = popup_state.guard.highlighted(popup_state.place.selected);
    let footer = if highlighted.is_none() && !popup_state.filtered.is_empty() {
        format!("{CHOOSE_ANOTHER} · Esc close")
    } else {
        "Enter / Del unignore · ↑↓ select · Esc close".to_owned()
    };
    let inner = popup(frame, app, area, rect, "Ignored users", &footer);
    let theme = app.theme.clone();
    let filter_row = row(inner, 0);
    let (cursor, filter_rect) = field(
        frame,
        &theme,
        filter_row,
        "Filter",
        &mut popup_state.filter,
        false,
        true,
    );
    app.hits
        .add(filter_row, HitId::InputLabel(InputTarget::IgnoredFilter));
    app.hits
        .add(filter_rect, HitId::Input(InputTarget::IgnoredFilter));

    let count_line = if popup_state.all.is_empty() {
        "No ignored users".to_owned()
    } else if popup_state.filter.as_str().trim().is_empty() {
        match popup_state.all.len() {
            1 => "1 ignored user".to_owned(),
            n => format!("{n} ignored users"),
        }
    } else {
        format!(
            "{} of {} matching",
            popup_state.filtered.len(),
            popup_state.all.len()
        )
    };
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&count_line, inner.width as usize),
            theme.style(Role::Muted),
        )),
        row(inner, 1),
    );

    let list_y = 2u16;
    let rows = inner.height.saturating_sub(list_y) as usize;
    popup_state.place.show(rows, 1, popup_state.filtered.len());
    if rows == 0 {
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
        return;
    }

    if popup_state.filtered.is_empty() {
        let empty = if popup_state.all.is_empty() {
            "Use the message menu or Room info to ignore someone."
        } else {
            "No matching users."
        };
        frame.render_widget(
            Line::from(Span::styled(
                truncate(empty, inner.width as usize),
                theme.style(Role::Muted),
            )),
            row(inner, list_y),
        );
    } else {
        let button_label = " unignore ";
        let button_w = width(button_label) as u16;
        for (offset, &all_idx) in popup_state
            .filtered
            .iter()
            .skip(popup_state.place.scroll)
            .take(rows)
            .enumerate()
        {
            let index = popup_state.place.scroll + offset;
            let rect = row(inner, list_y + offset as u16);
            if rect.width == 0 {
                continue;
            }
            popup_state.guard.row_at(rect, index);
            let selected = Some(index) == highlighted;
            let marker = if selected { "› " } else { "  " };
            let user = popup_state
                .all
                .get(all_idx)
                .map(|s| sanitize_line(s))
                .unwrap_or_default();
            let text_style = if selected {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Text)
            };
            let show_button = selected;
            let label_max = (rect.width as usize).saturating_sub(
                2 + if show_button {
                    button_w as usize + 1
                } else {
                    0
                },
            );
            let spans = vec![
                Span::styled(marker, theme.style(Role::TitleFocused)),
                Span::styled(truncate(&user, label_max), text_style),
            ];
            crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
            app.hits.add(rect, HitId::IgnoredRow(index));

            if show_button && rect.width > button_w + 4 {
                let btn_rect = Rect::new(rect.right() - button_w, rect.y, button_w, 1);
                frame.render_widget(
                    Line::from(Span::styled(button_label, theme.style(Role::Pill))),
                    btn_rect,
                );
                app.hits.add(btn_rect, HitId::IgnoredUnignore(index));
            }
        }
    }

    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

fn report(frame: &mut Frame, app: &mut App, area: Rect, form: &mut ReportForm) {
    let prompt = format!(
        "Report {}'s message to the homeserver administrators.",
        sanitize_line(&form.sender_name)
    );
    let box_w = 64u16.min(area.width.saturating_sub(2));
    let inner_w = box_w.saturating_sub(4).max(1) as usize;
    let prompt_lines = crate::text::wrap_at_spaces(&prompt, inner_w);
    let full_prompt = u16::try_from(prompt_lines.len()).unwrap_or(u16::MAX);
    // Keep desktop identical when the prompt fits in 1–2 rows (`prompt_slot = 2`,
    // `height = 11` or `9`), and grow cleanly when a narrow viewport wraps to 3+ rows.
    let prompt_slot = if full_prompt <= 2 {
        2
    } else {
        full_prompt.saturating_add(1)
    };
    let controls_full = if form.can_ignore { 7u16 } else { 5u16 };
    let height = prompt_slot.saturating_add(controls_full).saturating_add(2);
    let Some(rect) = centered(area, 64, height) else {
        return;
    };
    let footer = if form.can_ignore {
        "Tab move · Space toggle · Enter send · Esc cancel"
    } else {
        "Tab move · Enter send · Esc cancel"
    };
    let inner = popup(frame, app, area, rect, "Report message", footer);
    let theme = app.theme.clone();

    let has_err = form.error.is_some();
    let (prompt_h, reason_y, show_toggle, toggle_y, submit_row, show_err) =
        if inner.height >= prompt_slot.saturating_add(controls_full) {
            let ry = prompt_slot;
            let ty = ry + 2;
            let sy = if form.can_ignore { ry + 4 } else { ry + 2 };
            (full_prompt, ry, form.can_ignore, ty, sy, has_err)
        } else {
            // Short screen: explanation gives way first; if even the controls + error
            // exceed `inner.height` (e.g. inner height 3 with toggle + error), drop the
            // toggle row unless it is focused or already enabled (in which case the
            // error gives way so the user never focuses, flips, or submits with an
            // unseen ignore toggle).
            let toggle_needed =
                form.can_ignore && (Some(form.focus) == form.toggle_slot() || form.also_ignore);
            let show_toggle =
                form.can_ignore && (inner.height >= 3 + u16::from(has_err) || toggle_needed);
            let show_err = has_err && inner.height >= if show_toggle { 4 } else { 3 };
            let err_rows = u16::from(show_err);
            let min_controls = if show_toggle { 3 } else { 2 } + err_rows;
            let gap_rt = u16::from(inner.height > min_controls);
            let gap_tb = u16::from(show_toggle && inner.height >= min_controls + 2);
            let controls = min_controls + gap_rt + gap_tb;
            let spare = inner.height.saturating_sub(controls);
            let (ph, pgap) = if spare >= 2 {
                (full_prompt.min(spare - 1), 1)
            } else {
                (full_prompt.min(spare), 0)
            };
            let ry = ph + pgap;
            let ty = ry + 1 + gap_rt;
            let sy = if show_toggle {
                ty + 1 + gap_tb
            } else {
                ry + 1 + gap_rt
            };
            (ph, ry, show_toggle, ty, sy, show_err)
        };

    for (i, line) in prompt_lines
        .into_iter()
        .take(usize::from(prompt_h))
        .enumerate()
    {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(Role::Muted))),
            row(inner, i as u16),
        );
    }

    let reason_rect = row(inner, reason_y);
    app.hits.add(reason_rect, HitId::Field(ReportForm::REASON));
    let (cursor, value_rect) = field(
        frame,
        &theme,
        reason_rect,
        "Reason",
        &mut form.reason,
        false,
        form.focus == ReportForm::REASON,
    );
    app.hits
        .add(value_rect, HitId::Input(InputTarget::ReportReason));

    if show_toggle && let Some(toggle_slot) = form.toggle_slot() {
        let rect = row(inner, toggle_y);
        if rect.width > 0 {
            let focused = form.focus == toggle_slot;
            let mark = if form.also_ignore { "[x]" } else { "[ ]" };
            let label_style = if focused {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Text)
            };
            crate::ui::draw_line(
                frame.buffer_mut(),
                rect,
                &Line::from(vec![
                    Span::styled(
                        format!("{mark} "),
                        theme.style(if form.also_ignore {
                            Role::StatusOk
                        } else {
                            Role::Muted
                        }),
                    ),
                    Span::styled("Also ignore this user", label_style),
                ]),
            );
            app.hits.add(rect, HitId::ReportIgnoreToggle);
        }
    }

    let btn_row = row(inner, submit_row);
    let label = " Send report ";
    if btn_row.width > 0 {
        let w = (width(label) as u16).min(btn_row.width);
        let btn_rect = Rect::new(btn_row.x, btn_row.y, w, 1);
        let btn_focused = form.focus == form.submit_slot();
        button(frame, &theme, btn_rect, label, btn_focused);
        app.hits.add(btn_rect, HitId::ReportSubmit);
    }

    if show_err && let Some(error) = &form.error {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&sanitize_line(error), inner.width as usize),
                theme.style(Role::Error),
            )),
            row(inner, submit_row + 1),
        );
    }

    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

fn pinned(frame: &mut Frame, app: &mut App, area: Rect, popup_state: &mut PinnedPopup) {
    let w = area.width.saturating_sub(4).clamp(24, 72);
    let h = area.height.saturating_sub(2).clamp(8, 22);
    let Some(rect) = centered(area, w, h) else {
        popup_state.guard.hidden();
        return;
    };
    popup_state.guard.drawn();
    let room = sanitize_line(&popup_state.room_name);
    let title = format!(
        " Pinned — {} ",
        truncate(&room, w.saturating_sub(14) as usize)
    );
    let choose = format!("{CHOOSE_ANOTHER} · Esc close");
    let footer = if popup_state.guard.nobody() && !popup_state.items.is_empty() {
        &choose
    } else if popup_state.can_pin {
        "Enter jump · Del/u unpin · Esc close"
    } else {
        "Enter jump · Esc close"
    };
    let inner = popup(frame, app, area, rect, &title, footer);
    let theme = &app.theme;
    if inner.width < 10 || inner.height < 2 {
        return;
    }

    if popup_state.loading {
        frame.render_widget(
            Line::from(Span::styled(
                "Loading pinned messages…",
                theme.style(Role::Muted),
            )),
            row(inner, 0),
        );
        return;
    }
    if let Some(error) = &popup_state.error {
        frame.render_widget(
            Paragraph::new(sanitize(error))
                .style(theme.style(Role::Error))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }
    if popup_state.items.is_empty() {
        frame.render_widget(
            Line::from(Span::styled("No pinned messages", theme.style(Role::Muted))),
            row(inner, 0),
        );
        return;
    }

    let rows_per_item = 2usize;
    let visible = ((inner.height as usize) / rows_per_item).max(1);
    popup_state
        .place
        .show(visible, rows_per_item, popup_state.items.len());
    let start = popup_state.place.scroll;
    let end = (start + visible).min(popup_state.items.len());

    for (vis, index) in (start..end).enumerate() {
        let item = &popup_state.items[index];
        let y = inner.y + (vis * rows_per_item) as u16;
        let selected = popup_state.guard.highlighted(popup_state.place.selected) == Some(index);
        let row_area = Rect::new(inner.x, y, inner.width, rows_per_item as u16);
        popup_state.guard.row_at(row_area, index);

        let bg_style = if selected {
            theme.style(Role::Pill)
        } else {
            theme.style(Role::Text)
        };
        let on_row = |role| theme.on_row(selected, role);
        frame.buffer_mut().set_style(row_area, bg_style);
        app.hits.add(row_area, HitId::PinnedRow(index));

        let sender = sanitize_line(&item.sender);
        // Named on the day it is drawn: the list may have been loaded the day before.
        let day = match item.date {
            Some(date) => crate::dates::day_line(date, app.today),
            None => sanitize_line(&item.day),
        };
        let date = if !day.is_empty() && !item.time.is_empty() {
            format!("{day} {}", sanitize_line(&item.time))
        } else if !item.time.is_empty() {
            sanitize_line(&item.time)
        } else {
            day
        };
        let unpin_label = " unpin ";
        let unpin_w = if popup_state.can_pin {
            width(unpin_label) as u16
        } else {
            0
        };
        let header_w = inner.width.saturating_sub(unpin_w + 1) as usize;
        let sender_w = header_w.saturating_sub(width(&date) + 3);
        let sender_shown = crate::model::fit_name(&sender, sender_w);
        let mut head_spans = vec![Span::styled(
            sender_shown,
            on_row(Role::TitleFocused).add_modifier(Modifier::BOLD),
        )];
        if !date.is_empty() {
            head_spans.push(Span::styled(format!(" · {date}"), on_row(Role::Muted)));
        }
        crate::ui::draw_line(
            frame.buffer_mut(),
            Rect::new(inner.x, y, inner.width.saturating_sub(unpin_w), 1),
            &Line::from(head_spans),
        );

        if popup_state.can_pin && inner.width > unpin_w + 4 {
            let ux = inner.right() - unpin_w;
            let urect = Rect::new(ux, y, unpin_w, 1);
            frame.render_widget(
                Line::from(Span::styled(unpin_label, on_row(Role::Error))),
                urect,
            );
            app.hits.add(urect, HitId::PinnedUnpin(index));
        }

        if y + 1 < inner.bottom() {
            let snippet_raw = if item.redacted {
                "[message deleted]".to_owned()
            } else {
                sanitize_line(&item.snippet)
            };
            let snippet = truncate(&snippet_raw, inner.width.saturating_sub(2) as usize);
            let sstyle = if item.redacted {
                on_row(Role::Muted).add_modifier(Modifier::ITALIC)
            } else {
                on_row(Role::Text)
            };
            crate::ui::draw_line(
                frame.buffer_mut(),
                Rect::new(inner.x, y + 1, inner.width, 1),
                &Line::from(vec![Span::raw("  "), Span::styled(snippet, sstyle)]),
            );
        }
    }
}

fn reason_confirm(frame: &mut Frame, app: &mut App, area: Rect, form: &mut ReasonConfirmPopup) {
    let w = area.width.saturating_sub(4).clamp(28, 60);
    let h = 11u16.min(area.height.saturating_sub(2)).max(7);
    let Some(rect) = centered(area, w, h) else {
        return;
    };
    let (title, question, detail, action_label): (&str, &str, String, &str) = match &form.kind {
        ReasonConfirmKind::Redact {
            sender_name,
            preview,
            ..
        } => {
            let detail = if preview.is_empty() {
                sender_name.clone()
            } else {
                format!("{sender_name}: {preview}")
            };
            (
                " Delete message ",
                "Delete this message from the room?",
                detail,
                "Delete",
            )
        }
        ReasonConfirmKind::Ban {
            user_id, user_name, ..
        } => (
            " Ban user ",
            "Ban this user from the room?",
            if user_name.is_empty() {
                user_id.clone()
            } else {
                user_name.clone()
            },
            "Ban",
        ),
        ReasonConfirmKind::Kick {
            user_id, user_name, ..
        } => (
            " Remove from room ",
            "Remove this member from the room?",
            if user_name.is_empty() {
                user_id.clone()
            } else {
                user_name.clone()
            },
            "Remove",
        ),
        ReasonConfirmKind::Unban {
            user_id, user_name, ..
        } => (
            " Unban user ",
            "Let this user back into the room?",
            if user_name.is_empty() {
                user_id.clone()
            } else {
                user_name.clone()
            },
            "Unban",
        ),
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        title,
        "Tab move · Enter confirm · Esc cancel",
    );
    let theme = &app.theme;
    if inner.width < 12 || inner.height < 3 {
        return;
    }

    frame.render_widget(
        Line::from(Span::styled(
            truncate(question, inner.width as usize),
            theme.style(Role::Text).add_modifier(Modifier::BOLD),
        )),
        row(inner, 0),
    );
    if inner.height >= 4 {
        let detail_line = sanitize_line(&detail);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&detail_line, inner.width as usize),
                theme.style(Role::Muted),
            )),
            row(inner, 1),
        );
    }

    let reason_y = if inner.height >= 7 {
        3
    } else if inner.height >= 4 {
        2
    } else {
        1
    };
    if let Some(error) = &form.error {
        // Between the field and the buttons. Where it does not fit there and there is more room
        // above the field, it takes the place of what stands there.
        let width = inner.width as usize;
        let mut lines = crate::text::wrap_at_spaces(&sanitize_line(error), width);
        let (above, below) = (reason_y, inner.height.saturating_sub(reason_y + 2));
        let (top, room) = match lines.len() <= below as usize || below >= above {
            true => (reason_y + 1, below),
            false => (0, above),
        };
        let cut = lines.len() > room as usize;
        lines.truncate(room as usize);
        if let Some(last) = lines.last_mut()
            && cut
        {
            *last = truncate(&format!("{last}…"), width);
        }
        for y in top..top + room {
            let text = lines.get((y - top) as usize).map_or("", String::as_str);
            let line = super::roominfo::fit(text, width);
            frame.render_widget(
                Line::from(Span::styled(line, theme.style(Role::Error))),
                row(inner, y),
            );
        }
    }
    let reason_rect = row(inner, reason_y);
    app.hits
        .add(reason_rect, HitId::Field(ReasonConfirmPopup::REASON));
    let on_reason = form.on_reason();
    let label = "Reason";
    let input_x = reason_rect.x + FIELD_LABEL as u16;
    let input_w = reason_rect.width.saturating_sub(FIELD_LABEL as u16) as usize;
    let label_style = if on_reason {
        theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD)
    } else {
        theme.style(Role::Muted)
    };
    let (shown, cursor_col) = if form.reason.is_empty() && !on_reason {
        ("(optional)".to_owned(), 0)
    } else if form.reason.is_empty() {
        (String::new(), 0)
    } else {
        let v = form.reason.view(input_w.saturating_sub(1), false);
        (v.text, v.cursor_col)
    };
    let val_style = if form.reason.is_empty() && !on_reason {
        theme.style(Role::Placeholder)
    } else {
        theme.style(Role::Text)
    };
    crate::ui::draw_line(
        frame.buffer_mut(),
        reason_rect,
        &Line::from(vec![
            Span::styled(format!("{label:<FIELD_LABEL$}"), label_style),
            Span::styled(shown, val_style),
        ]),
    );
    if input_w > 0 {
        let input_rect = Rect::new(input_x, reason_rect.y, input_w as u16, 1);
        app.hits
            .add(input_rect, HitId::Input(InputTarget::ReasonConfirm));
        if on_reason {
            frame.set_cursor_position(Position::new(
                (input_x + cursor_col as u16).min(reason_rect.right().saturating_sub(1)),
                reason_rect.y,
            ));
        }
    }

    let btn_y = inner.bottom().saturating_sub(1);
    let submit_text = format!(" [{action_label}] ");
    let cancel_text = " [Cancel] ";
    let submit_w = width(&submit_text) as u16;
    let cancel_w = width(cancel_text) as u16;
    if inner.width > submit_w + cancel_w {
        let submit_rect = Rect::new(inner.x, btn_y, submit_w, 1);
        let cancel_rect = Rect::new(inner.x + submit_w + 1, btn_y, cancel_w, 1);
        let submit_focused = form.on_submit();
        let cancel_focused = form.on_cancel();
        let submit_style = if submit_focused {
            theme
                .style(Role::Error)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            theme.style(Role::Error)
        };
        let cancel_style = if cancel_focused {
            theme.style(Role::Pill).add_modifier(Modifier::BOLD)
        } else {
            theme.style(Role::Muted)
        };
        frame.render_widget(
            Line::from(Span::styled(submit_text, submit_style)),
            submit_rect,
        );
        frame.render_widget(
            Line::from(Span::styled(cancel_text, cancel_style)),
            cancel_rect,
        );
        app.hits.add(submit_rect, HitId::ReasonConfirmBtn(true));
        app.hits.add(cancel_rect, HitId::ReasonConfirmBtn(false));
    }
}

fn toast(frame: &mut Frame, app: &mut App, area: Rect, notice: &mut ToastPopup) {
    let text = sanitize(&notice.text);
    let box_width = 56u16.min(area.width.saturating_sub(2)).max(20);
    let inner_width = box_width.saturating_sub(4).max(1) as usize;
    let lines = crate::text::wrap(&text, inner_width);
    let desired_h = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(3)
        .max(5);
    let Some(rect) = centered(area, box_width, desired_h) else {
        return;
    };
    let page = usize::from(rect.height.saturating_sub(2)).max(1);
    let title = notice.lines.drawn(page, lines.len(), "Notice");
    let keys = if lines.len() > page {
        "↑↓ scroll · Esc close"
    } else {
        "Enter · Esc close"
    };
    let inner = popup(frame, app, area, rect, &title, keys);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let theme = &app.theme;
    frame.render_widget(
        Paragraph::new(Text::from(
            lines
                .into_iter()
                .skip(notice.lines.scroll)
                .take(page)
                .map(|line| Line::from(Span::styled(line, theme.style(Role::Text))))
                .collect::<Vec<_>>(),
        ))
        .wrap(Wrap { trim: false }),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice_span(text: &str, span: (usize, usize)) -> String {
        let (start, len) = span;
        let mut col = 0usize;
        let mut out = String::new();
        for ch in text.chars() {
            let cw = width(&ch.to_string());
            if col >= start && col < start + len {
                out.push(ch);
            }
            col += cw;
        }
        out
    }

    #[test]
    fn popup_footer_wide_unchanged_and_spans_only_the_esc_part() {
        // Esc part at the start.
        let (text, span) = popup_footer("Esc close · Enter open", 40);
        assert_eq!(text, " Esc close · Enter open ");
        assert_eq!(slice_span(&text, span.unwrap()), " Esc close");

        // Esc part in the middle.
        let (text, span) = popup_footer("↑↓ move · Esc back · Enter ok", 40);
        assert_eq!(text, " ↑↓ move · Esc back · Enter ok ");
        assert_eq!(slice_span(&text, span.unwrap()), "Esc back");

        // Esc part at the end.
        let (text, span) = popup_footer("↑↓ move · Enter pick · Esc close", 40);
        assert_eq!(text, " ↑↓ move · Enter pick · Esc close ");
        assert_eq!(slice_span(&text, span.unwrap()), "Esc close ");
    }

    #[test]
    fn popup_footer_narrow_draws_esc_part_alone_and_truncates_when_even_it_overflows() {
        // Whole footer (32 cols + 2 spaces = 34) does not fit in avail=20 -> Esc part alone.
        let (text, span) = popup_footer("↑↓ move · Enter pick · Esc close", 20);
        assert_eq!(text, " Esc close ");
        assert_eq!(span, Some((0, width(&text))));

        // Even the Esc part ("Enter or Esc close", 18 cols) overflows avail=12 (max_text=10).
        let (text, span) = popup_footer("↑↓ move · Enter or Esc close", 12);
        assert!(width(&text) <= 12, "{text:?}");
        assert!(!text.contains('·'), "{text:?}");
        assert_eq!(span, Some((0, width(&text))));
    }

    #[test]
    fn popup_footer_without_esc_part_stays_unchanged_with_no_hit_span() {
        assert_eq!(
            popup_footer("Enter close", 40),
            (" Enter close ".to_owned(), None)
        );
        assert_eq!(
            popup_footer("Enter close", 6),
            (" Enter close ".to_owned(), None)
        );
        assert_eq!(popup_footer("", 40), ("  ".to_owned(), None));
    }

    #[test]
    fn narrow_browser_reauth_wraps_login_and_logout_buttons() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::demo();
        let target = crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Browser,
            client_id: None,
        };
        app.modal = Some(Modal::Login(LoginForm::reauth(
            target,
            "Session expired. Sign in again.".into(),
        )));
        let mut terminal = Terminal::new(TestBackend::new(36, 23)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let login_rect = app
            .hits
            .last_rect_of(HitId::Do(Action::LoginBrowser))
            .unwrap();
        let logout_rect = app
            .hits
            .last_rect_of(HitId::Do(Action::LoginLogout))
            .unwrap();
        let text_at =
            |r: Rect| -> String { (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect() };
        assert_eq!(text_at(login_rect), " Log in with browser ");
        assert_eq!(text_at(logout_rect), " Log out ");
        assert_ne!(login_rect.y, logout_rect.y);
    }
}
