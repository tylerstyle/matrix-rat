//! The pages behind the lines of a room's settings: who may join, encryption, a new version of
//! the room, spaces, its picture, its addresses and who may do what.

use super::{draw_pill_buttons, draw_slot_buttons, draw_subview_status, fit, hit, info_rect};
use crate::app::App;
use crate::app::question::About;
use crate::manage::{
    Click, InfoPopup, OnTop, PermAction, RoomSetting, SettingSubview, SpaceChoice, UNKNOWN_SPACE,
    address_entries, validate_permissions_draft,
};
use crate::matrix::{RoomAllow, RoomGuestAccess, RoomHistory, RoomJoinRule};
use crate::rowguard::{CHOOSE_ANOTHER, RowGuard};
use crate::text::{sanitize_line, truncate, width, wrap, wrap_at_spaces};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::image::{Avatar, avatar_tile, draw_avatar};
use crate::ui::modal::{centered, field, popup, row};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

/// The spaces a join rule lets the members of in, for one line: the first two by name,
/// and apart from them how many more there are.
pub(super) fn allowed_spaces(allow: &RoomAllow) -> Option<(String, String)> {
    let alone = |text: &str| Some((text.to_owned(), String::new()));
    match allow.locked {
        Some(crate::matrix::AllowLock::TooLong) => return alone("too many to show"),
        Some(crate::matrix::AllowLock::Unreadable) => return alone("can't be read"),
        None => {}
    }
    let mut names: Vec<&str> = allow
        .spaces
        .iter()
        .take(2)
        .map(|space| space.name.as_deref().unwrap_or(UNKNOWN_SPACE))
        .collect();
    // Two that read the same are one name, and one more.
    names.dedup();
    let more = allow.spaces.len() - names.len() + allow.others;
    match (names.is_empty(), more) {
        (true, 0) => None,
        (true, _) => alone(&other_conditions(allow.others)),
        (false, 0) => alone(&names.join(", ")),
        (false, more) => Some((names.join(", "), format!(" (+{more})"))),
    }
}

/// How many conditions of a join rule are none this client knows.
fn other_conditions(others: usize) -> String {
    if others == 1 {
        "1 other condition".to_owned()
    } else {
        format!("{others} other conditions")
    }
}

pub(super) fn draw_setting_subview(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    info: &mut InfoPopup,
) {
    if info.on_top.page().is_none() {
        return;
    }
    // (Out of the window while it is drawn, and back at the end.)
    let OnTop::Page(mut subview) = std::mem::take(&mut info.on_top) else {
        return;
    };
    let theme = app.theme.clone();
    match &mut subview {
        SettingSubview::JoinRule { selected } => {
            let current = info.details.as_ref().and_then(|d| d.join_rule);
            draw_setting_picker(
                frame,
                app,
                &theme,
                area,
                info,
                "Who can join",
                "↑↓ choose · Enter apply · Esc back",
                &RoomJoinRule::EDITABLE,
                *selected,
                |r| Some(*r) == current,
                |r| r.label(),
                |r| info.join_rule_refused(*r),
                "Anyone can join a Public room; Knock lets people ask to join.",
                false,
            );
        }
        SettingSubview::JoinSpaces {
            rule,
            rows,
            selected,
            focus,
            error,
        } => {
            draw_spaces_subview(
                frame,
                app,
                &theme,
                area,
                info,
                *rule,
                rows,
                *selected,
                *focus,
                error.as_deref(),
            );
        }
        SettingSubview::GuestAccess { selected } => {
            let current = info.guests.known().copied();
            draw_setting_picker(
                frame,
                app,
                &theme,
                area,
                info,
                "Guest access",
                "↑↓ choose · Enter apply · Esc back",
                &RoomGuestAccess::ALL,
                *selected,
                |g| Some(*g) == current,
                |g| g.label(),
                |_| None,
                "Guests are people without an account of their own. Who can join holds for them too.",
                false,
            );
        }
        SettingSubview::ListConfirm { focus, scroll } => {
            draw_list_subview(frame, app, &theme, area, info, *focus, scroll);
        }
        SettingSubview::History { selected } => {
            let current = info.details.as_ref().and_then(|d| d.history_visibility);
            draw_setting_picker(
                frame,
                app,
                &theme,
                area,
                info,
                "Who can read history",
                "↑↓ choose · Enter apply · Esc back",
                &RoomHistory::ALL,
                *selected,
                |h| Some(*h) == current,
                |h| h.label(),
                |_| None,
                "WARNING: Changing history visibility only affects future messages.",
                true,
            );
        }
        SettingSubview::UpgradeConfirm {
            focus,
            error,
            scroll,
        } => {
            draw_upgrade_subview(
                frame,
                app,
                &theme,
                area,
                info,
                *focus,
                error.as_deref(),
                scroll,
            );
        }
        SettingSubview::EncryptConfirm {
            confirm,
            focus,
            error,
        } => {
            draw_encrypt_subview(
                frame,
                app,
                &theme,
                area,
                info,
                confirm,
                *focus,
                error.as_deref(),
            );
        }
        SettingSubview::Picture {
            path,
            focus,
            error,
            notice,
            ..
        } => {
            draw_picture_subview(
                frame,
                app,
                &theme,
                area,
                info,
                path,
                *focus,
                error.as_deref(),
                notice.as_deref(),
            );
        }
        SettingSubview::Addresses {
            input,
            focus,
            selected,
            error,
            notice,
        } => {
            let mut guard = std::mem::take(&mut info.address_guard);
            draw_addresses_subview(
                frame,
                app,
                &theme,
                area,
                info,
                &mut guard,
                input,
                *focus,
                selected,
                error.as_deref(),
                notice.as_deref(),
            );
            info.address_guard = guard;
        }
        SettingSubview::Permissions {
            draft,
            selected,
            error,
        } => {
            draw_permissions_subview(
                frame,
                app,
                &theme,
                area,
                info,
                draft,
                *selected,
                error.as_deref(),
            );
        }
    }
    info.on_top = OnTop::Page(subview);
}

#[expect(clippy::too_many_arguments)]
fn draw_setting_picker<T>(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    title: &str,
    footer: &str,
    options: &[T],
    selected: usize,
    is_current: impl Fn(&T) -> bool,
    label_of: impl Fn(&T) -> &'static str,
    refused: impl Fn(&T) -> Option<&'static str>,
    note: &str,
    warning_bold: bool,
) {
    let body_of = |opt: &T| {
        let cur = if is_current(opt) { " (current)" } else { "" };
        let why = refused(opt).map_or_else(String::new, |why| format!(" · {why}"));
        format!("{}{cur}{why}", label_of(opt))
    };
    let est_room = 66u16
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(10) as usize;
    let est_note = wrap(note, est_room).len().min(3);
    let est_opts: usize = options
        .iter()
        .map(|opt| crate::ui::wrap_choice("▸ ", &body_of(opt), est_room).len())
        .sum();
    let desired_h = ((est_note + 1 + est_opts + 1 + 2) as u16).max(13);
    let Some(rect) = centered(area, 66, desired_h) else {
        return;
    };
    let inner = popup(frame, app, area, rect, title, footer);
    let room = inner.width as usize;
    if room < 10 || inner.height < 3 {
        return;
    }
    let note_style = if warning_bold {
        theme.style(Role::Error).add_modifier(Modifier::BOLD)
    } else {
        theme.style(Role::Muted)
    };
    let busy = info.busy.is_some();
    let status_row = inner.height - 1;
    let mut lines = Vec::new();
    for (idx, opt) in options.iter().enumerate() {
        let active = idx == selected;
        let style = theme.style(if active {
            Role::Pill
        } else if refused(opt).is_some() {
            Role::Muted
        } else {
            Role::Text
        });
        let prefix = if active { "▸ " } else { "  " };
        for (line_prefix, part) in crate::ui::wrap_choice(prefix, &body_of(opt), room) {
            lines.push((idx, style, format!("{line_prefix}{part}")));
        }
    }
    // Choices and the selected choice come first; the note and its gap give way.
    let min_choices = lines.len().clamp(1, 2);
    let note_lines: Vec<String> = wrap(note, room).into_iter().take(3).collect();
    let max_note = usize::from(status_row).saturating_sub(min_choices + 1);
    let mut y = 0u16;
    if max_note > 0 && !note_lines.is_empty() {
        for line in note_lines.into_iter().take(max_note) {
            frame.render_widget(Line::from(Span::styled(line, note_style)), row(inner, y));
            y += 1;
        }
        y += 1;
    }
    // Where they do not all fit, keep the selected choice visible; if it wraps taller
    // than the available rows, start at its first line so the `▸ ` label stays on screen.
    let shown = usize::from(status_row.saturating_sub(y));
    let sel_start = lines
        .iter()
        .position(|(idx, ..)| *idx == selected)
        .unwrap_or(0);
    let sel_end = lines
        .iter()
        .rposition(|(idx, ..)| *idx == selected)
        .map_or(0, |at| at + 1);
    let skip = if sel_end.saturating_sub(sel_start) > shown {
        sel_start
    } else {
        sel_end.saturating_sub(shown)
    };
    for (idx, style, line) in lines.iter().skip(skip).take(shown) {
        let r = row(inner, y);
        frame.buffer_mut().set_style(r, *style);
        frame.render_widget(Line::from(Span::styled(line.as_str(), *style)), r);
        if !busy {
            app.hits.add(r, hit(Click::SettingChoice(*idx)));
        }
        y += 1;
    }
    draw_subview_status(
        frame,
        theme,
        row(inner, status_row),
        info.busy,
        info.error.as_deref(),
        info.notice.as_deref(),
        "",
    );
}

#[expect(clippy::too_many_arguments)]
fn draw_encrypt_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    confirm: &mut crate::lineedit::LineEdit,
    focus: usize,
    error: Option<&str>,
) {
    const WARN1: &str = "Turning on encryption cannot be undone.";
    const WARN1_SHORT: &str = "This cannot be undone.";
    const WARN2: &str = "You will not be able to turn encryption off later.";
    const HINT: &str = "Type ENCRYPT in capitals, then press Enter.";

    let width = 66u16.min(area.width.saturating_sub(2));
    let pre_room = usize::from(width.saturating_sub(4)).max(1);
    let pre_warn = wrap(WARN1, pre_room).len() + wrap(WARN2, pre_room).len();
    let wanted = u16::try_from(pre_warn + 7).unwrap_or(u16::MAX).max(12);
    let Some(rect) = centered(area, width, wanted) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Turn encryption ON",
        "Tab switch · Enter confirm · Esc cancel",
    );
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    let room = inner.width as usize;
    let busy = info.busy.is_some();
    let w1 = wrap(WARN1, room);
    let w2 = wrap(WARN2, room);
    let both = w1.len() + w2.len();
    let h = inner.height as usize;
    let status_y = inner.height - 1;
    let (shown_w1, shown_w2, field_y, buttons_y, default_hint): (
        Vec<String>,
        Vec<String>,
        u16,
        u16,
        &str,
    ) = if h >= both + 5 {
        // Full wrapped warnings with both breathing gaps (matches tall desktop layout).
        (w1, w2, (both + 1) as u16, (both + 3) as u16, HINT)
    } else if h == both + 4 {
        // Full wrapped warnings + gap between field and buttons.
        (w1, w2, both as u16, (both + 2) as u16, HINT)
    } else if h >= both + 3 {
        // Full wrapped warnings tightly above field + buttons.
        (w1, w2, both as u16, (both + 1) as u16, HINT)
    } else if h >= w1.len() + 3 {
        // Full first warning; drop the second warning rather than cutting it mid-sentence.
        let spare = h - (w1.len() + 3);
        let field_y = (w1.len() + usize::from(spare >= 1)) as u16;
        let buttons_y = field_y + 1;
        (w1, Vec::new(), field_y, buttons_y, HINT)
    } else if h >= 4 {
        // Narrow 4+ row window where WARN1 wraps taller than `h - 3`: use the short form so
        // "cannot be undone." stays whole instead of being cut off mid-word.
        let keep = h - 3;
        let short = wrap(WARN1_SHORT, room);
        let lines = if short.len() <= keep {
            short
        } else {
            vec![fit(WARN1_SHORT, room)]
        };
        let used = lines.len() as u16;
        (lines, Vec::new(), used, used + 1, HINT)
    } else {
        // 3 inner rows: field, buttons, and the irreversible warning on the status row.
        let hint = if crate::text::width(WARN1) <= room {
            WARN1
        } else {
            WARN1_SHORT
        };
        (Vec::new(), Vec::new(), 0, 1, hint)
    };
    let mut y = 0u16;
    for line in shown_w1 {
        frame.render_widget(
            Line::from(Span::styled(
                line,
                theme.style(Role::Error).add_modifier(Modifier::BOLD),
            )),
            row(inner, y),
        );
        y += 1;
    }
    for line in shown_w2 {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(Role::Text))),
            row(inner, y),
        );
        y += 1;
    }
    let field_row = row(inner, field_y);
    let (cursor, input_rect) = field(
        frame,
        theme,
        field_row,
        "Type ENCRYPT",
        confirm,
        false,
        !busy && focus == 0,
    );
    if !busy {
        app.hits.add(
            field_row,
            HitId::InputLabel(InputTarget::RoomSettingEncrypt),
        );
        app.hits
            .add(input_rect, HitId::Input(InputTarget::RoomSettingEncrypt));
    }
    draw_slot_buttons(
        frame,
        app,
        theme,
        row(inner, buttons_y),
        focus,
        busy,
        &[(1, "[Turn encryption on]"), (2, "[Cancel]")],
    );
    draw_subview_status(
        frame,
        theme,
        row(inner, status_y),
        info.busy,
        error.or(info.error.as_deref()),
        None,
        default_hint,
    );
    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}

/// What upgrading the room does, said before it is done: a new room, the old one closed,
/// the members following by themselves.
#[expect(clippy::too_many_arguments)]
fn draw_upgrade_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    focus: usize,
    error: Option<&str>,
    scroll: &mut usize,
) {
    let version = info
        .details
        .as_ref()
        .and_then(|details| details.version.as_deref())
        .map_or_else(String::new, |version| {
            format!(" (this one is version {version})")
        });
    let paragraphs = [
        (
            "This makes a new room and closes this one for good.".to_owned(),
            theme.style(Role::Error).add_modifier(Modifier::BOLD),
        ),
        (
            format!(
                "The new room gets the server's current room version{version} and this \
                 room's name, topic, settings and permissions. The messages stay here."
            ),
            theme.style(Role::Text),
        ),
        (
            "Members have to follow by themselves: this room shows them the way. Bots and \
             integrations have to be added to the new room again."
                .to_owned(),
            theme.style(Role::Text),
        ),
    ];
    let text = ConfirmText {
        title: "Upgrade room",
        paragraphs: &paragraphs,
        go: "[Upgrade room]",
        hint: "The new room opens when ready.",
    };
    draw_confirm_text(frame, app, theme, area, info, &text, focus, error, scroll);
}

/// What the public directory shows of a room, said before the room is listed there.
fn draw_list_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    focus: usize,
    scroll: &mut usize,
) {
    let details = info.details.as_ref();
    let server = details
        .and_then(|details| details.own_homeserver.as_deref())
        .map_or_else(
            || "your homeserver".to_owned(),
            |server| truncate(&sanitize_line(server), 60),
        );
    let what = if info.space { "space" } else { "room" };
    let plain = theme.style(Role::Text);
    let mut paragraphs = vec![
        (
            format!("This makes the {what} public in the directory of {server}."),
            plain.add_modifier(Modifier::BOLD),
        ),
        (
            format!(
                "Anyone on the server can then find the {what}'s name, topic and picture \
                 there, and how many people are in it. Some servers show their directory \
                 to everyone."
            ),
            plain,
        ),
        ("Who can join stays as it is.".to_owned(), plain),
    ];
    if details.and_then(|details| details.encrypted) == Some(true) {
        paragraphs.push((
            "The messages stay encrypted; the name, the topic and the picture are not.".to_owned(),
            plain,
        ));
    }
    let text = ConfirmText {
        title: "Public directory",
        paragraphs: &paragraphs,
        go: if info.space {
            "[List space]"
        } else {
            "[List room]"
        },
        hint: "It can be taken off again later.",
    };
    draw_confirm_text(frame, app, theme, area, info, &text, focus, None, scroll);
}

/// A question that takes some explaining: what is drawn by [`draw_confirm_text`].
struct ConfirmText<'a> {
    title: &'a str,
    paragraphs: &'a [(String, ratatui::style::Style)],
    /// The button that does it; the other one cancels.
    go: &'a str,
    /// The status line while there is nothing else to say.
    hint: &'a str,
}

/// What something does, said before it is done, then its buttons and a status line.
/// The popup is as high as its text needs, up to the window's height; lower than that
/// (a short terminal) the text scrolls (↑↓, Page Up/Down, the wheel) and the buttons,
/// the status line and the hint stay where they are.
#[expect(clippy::too_many_arguments)]
fn draw_confirm_text(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    text: &ConfirmText<'_>,
    focus: usize,
    error: Option<&str>,
    scroll: &mut usize,
) {
    let ConfirmText {
        title,
        paragraphs,
        go,
        hint,
    } = *text;
    let lines = |room: usize| {
        let mut out = Vec::new();
        for (n, (text, style)) in paragraphs.iter().enumerate() {
            if n > 0 {
                out.push((String::new(), *style));
            }
            out.extend(wrap(text, room).into_iter().map(|line| (line, *style)));
        }
        out
    };
    // The border and the padding take four columns, and two rows; under the text an
    // empty row, the buttons, an empty row and the status line take four more.
    let width = CONFIRM_WIDTH.min(area.width.saturating_sub(2));
    let room = usize::from(width.saturating_sub(4)).max(1);
    let mut text = lines(room);
    let wanted = u16::try_from(text.len())
        .unwrap_or(u16::MAX)
        .saturating_add(6);
    let Some(rect) = centered(area, width, wanted) else {
        return;
    };
    let confirm_layout = |inner_h: u16| -> (u16, usize) {
        match inner_h {
            0..=3 => (1, 1),
            4 => (2, 2),
            5 => (3, 2),
            h => {
                let buttons_at = h - 3;
                (buttons_at, usize::from(buttons_at - 1))
            }
        }
    };
    let (_, pre_shown) = confirm_layout(rect.height.saturating_sub(2));
    let scrolls = text.len() > pre_shown;
    if scrolls {
        // A column kept free for the marks that say there is more.
        text = lines(room.saturating_sub(1).max(1));
    }
    let inner = popup(
        frame,
        app,
        area,
        rect,
        title,
        if scrolls {
            "↑↓ scroll · Tab switch · Enter confirm · Esc cancel"
        } else {
            "Tab switch · Enter confirm · Esc cancel"
        },
    );
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    let busy = info.busy.is_some();
    let (buttons_at, shown) = confirm_layout(inner.height);
    *scroll = (*scroll).min(text.len().saturating_sub(shown));
    for (at, (line, style)) in text.iter().skip(*scroll).take(shown).enumerate() {
        frame.render_widget(
            Line::from(Span::styled(fit(line, inner.width as usize), *style)),
            row(inner, at as u16),
        );
    }
    let marks = [
        (*scroll > 0, 0, "▲"),
        (*scroll + shown < text.len(), shown.saturating_sub(1), "▼"),
    ];
    for (more, at, mark) in marks {
        if more {
            let line = row(inner, at as u16);
            frame.render_widget(
                Line::from(Span::styled(mark, theme.style(Role::Muted))),
                Rect::new(line.right().saturating_sub(1), line.y, 1, 1),
            );
        }
    }
    draw_slot_buttons(
        frame,
        app,
        theme,
        row(inner, buttons_at),
        focus,
        busy,
        &[(1, go), (2, "[Cancel]")],
    );
    draw_subview_status(
        frame,
        theme,
        row(inner, inner.height - 1),
        info.busy,
        error.or(info.error.as_deref()),
        None,
        hint,
    );
}

/// The widest a confirmation gets.
const CONFIRM_WIDTH: u16 = 66;

/// The spaces whose members may join, to be ticked, then the buttons and a status line.
/// The list scrolls with its selection where the window is too low for it.
#[expect(clippy::too_many_arguments)]
fn draw_spaces_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    rule: RoomJoinRule,
    spaces: &[SpaceChoice],
    selected: usize,
    focus: usize,
    error: Option<&str>,
) {
    let note = if rule == RoomJoinRule::KnockRestricted {
        "Members of the ticked spaces can join by themselves. Everyone else can ask to join."
    } else {
        "Members of the ticked spaces can join by themselves. Everyone else needs an invitation."
    };
    let others = info
        .details
        .as_ref()
        .map_or(0, |details| details.allow.others);
    let kept = match others {
        0 => None,
        1 => Some("1 other condition stays as it is.".to_owned()),
        n => Some(format!("{n} other conditions stay as is.")),
    };
    let width = CONFIRM_WIDTH.min(area.width.saturating_sub(2));
    let note = wrap(note, usize::from(width.saturating_sub(4)).max(1));
    // Border, note, an empty row, the list, what is kept, an empty row, the buttons, an
    // empty row and the status line.
    let around = 2 + note.len() + 1 + usize::from(kept.is_some()) + 4;
    let wanted = u16::try_from(around + spaces.len().max(1)).unwrap_or(u16::MAX);
    let Some(rect) = centered(area, width, wanted) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Spaces whose members may join",
        "↑↓ choose · Space tick · Enter save · Esc back",
    );
    if inner.width < 14 || inner.height < 3 {
        return;
    }
    let busy = info.busy.is_some();
    let (buttons_at, list_end, status_row) = match inner.height {
        3 => (1, 1, 2),
        4 => (2, 2, 3),
        5 => (3, 2, 4),
        h => {
            let status_row = h - 1;
            let buttons_at = h - 3;
            (buttons_at, buttons_at - 1, status_row)
        }
    };
    let mut y = 0;
    let need = 3.min(spaces.len().max(1) as u16) + u16::from(kept.is_some());
    if note.len() as u16 + 1 + need <= list_end {
        for line in &note {
            frame.render_widget(
                Line::from(Span::styled(line.as_str(), theme.style(Role::Muted))),
                row(inner, y),
            );
            y += 1;
        }
        y += 1;
    }
    let list_end = match kept {
        Some(kept) if y + 1 < list_end => {
            frame.render_widget(
                Line::from(Span::styled(
                    fit(&kept, inner.width as usize),
                    theme.style(Role::Muted),
                )),
                row(inner, list_end - 1),
            );
            list_end - 1
        }
        _ => list_end,
    };
    let shown = usize::from(list_end.saturating_sub(y));
    if spaces.is_empty() && shown > 0 {
        frame.render_widget(
            Line::from(Span::styled(
                fit("You are not in any space yet.", inner.width as usize),
                theme.style(Role::Muted),
            )),
            row(inner, y),
        );
    }
    let skip = (selected + 1).saturating_sub(shown);
    for (idx, space) in spaces.iter().enumerate().skip(skip).take(shown) {
        let r = row(inner, y);
        let active = idx == selected && focus == 0;
        let name = space.name.as_deref().unwrap_or(UNKNOWN_SPACE);
        let style = theme.style(if active {
            Role::Pill
        } else if space.name.is_none() {
            Role::Muted
        } else {
            Role::Text
        });
        let marker = if idx == selected { "▸ " } else { "  " };
        let mark = if space.on { "● " } else { "○ " };
        frame.buffer_mut().set_style(r, style);
        // One column stays free for the marks that say there is more.
        let name = truncate(name, (r.width as usize).saturating_sub(5));
        crate::ui::draw_line(
            frame.buffer_mut(),
            r,
            &Line::from(vec![
                Span::styled(marker, style),
                Span::styled(
                    mark,
                    if active || !space.on {
                        style
                    } else {
                        theme.style(Role::StatusOk)
                    },
                ),
                Span::styled(name, style),
            ]),
        );
        let more = (idx == skip && skip > 0)
            .then_some("▲")
            .or_else(|| (idx + 1 == skip + shown && idx + 1 < spaces.len()).then_some("▼"));
        if let Some(more) = more {
            frame.render_widget(
                Line::from(Span::styled(more, theme.style(Role::Muted))),
                Rect::new(r.right().saturating_sub(1), r.y, 1, 1),
            );
        }
        if !busy {
            app.hits.add(r, hit(Click::SettingChoice(idx)));
        }
        y += 1;
    }
    draw_slot_buttons(
        frame,
        app,
        theme,
        row(inner, buttons_at),
        focus,
        busy,
        &[(1, "[Save]"), (2, "[Back]")],
    );
    draw_subview_status(
        frame,
        theme,
        row(inner, status_row),
        info.busy,
        error.or(info.error.as_deref()),
        None,
        "At least one space is needed.",
    );
}

#[expect(clippy::too_many_arguments)]
fn draw_picture_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    path: &mut crate::lineedit::LineEdit,
    focus: usize,
    error: Option<&str>,
    notice: Option<&str>,
) {
    let Some(rect) = centered(area, 68, 13) else {
        return;
    };
    // In the browser the field is the file picker's: a tap or Enter opens it.
    let browser = app.platform.is_browser();
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Room picture",
        if browser {
            "Tab focus · Enter apply · Esc back"
        } else {
            "Tab path/focus · Enter apply · Esc back"
        },
    );
    if inner.width < 14 || inner.height < 3 {
        return;
    }
    let room = inner.width as usize;
    let busy = info.busy.is_some();
    let avatar_url = info.details.as_ref().and_then(|d| d.avatar_url.clone());
    let has_avatar = avatar_url.is_some();
    let (header_y, field_y, hint_y, buttons_y) = match inner.height {
        3 => (None, 0, None, 1),
        4 => (Some(0), 1, None, 2),
        5 => (Some(0), 1, Some(2), 3),
        6 => (Some(0), 1, Some(2), 4),
        _ => (Some(0), 2, Some(3), 5),
    };

    if let Some(hy) = header_y {
        let header_rect = row(inner, hy);
        let tile_rect = Rect::new(header_rect.x, header_rect.y, 2.min(header_rect.width), 1);
        let label = if has_avatar {
            format!("{} · Picture set", sanitize_line(&info.name))
        } else {
            format!("{} · No picture set", sanitize_line(&info.name))
        };
        crate::ui::draw_line(
            frame.buffer_mut(),
            header_rect,
            &Line::from(vec![
                avatar_tile(theme, &info.room_id, &info.name),
                Span::raw(" "),
                Span::styled(
                    truncate(&label, room.saturating_sub(3)),
                    theme.style(Role::Text),
                ),
            ]),
        );
        if let Some(url) = avatar_url.as_deref()
            && tile_rect.width >= 2
        {
            let direct = info.details.as_ref().is_some_and(|d| d.direct)
                || info.kind == crate::model::RoomKind::Person;
            let avatar = Avatar::whole(tile_rect, crate::images::AvatarKind::from_direct(direct));
            draw_avatar(frame, &mut app.images, theme, url, avatar, false);
        }
    }

    let field_row = row(inner, field_y);
    let (cursor, input_rect) = field(
        frame,
        theme,
        field_row,
        if browser { "Picture" } else { "Image path" },
        path,
        false,
        !busy && focus == 0,
    );
    // Nothing is typed into the picker's field.
    let cursor = cursor.filter(|_| !browser);
    if !busy {
        // In the browser the whole row, its label too, as the hint below says; the
        // terminal's field is its value, where a click places the cursor.
        let target = if browser { field_row } else { input_rect };
        if !browser {
            app.hits
                .add(field_row, HitId::InputLabel(InputTarget::RoomSettingAvatar));
        }
        app.hits
            .add(target, HitId::Input(InputTarget::RoomSettingAvatar));
    }
    if let Some(hy) = hint_y {
        frame.render_widget(
            Line::from(Span::styled(
                fit(
                    if browser {
                        "Tap Picture to choose an image, or drop one here."
                    } else {
                        "Drop an image file or press Tab inside Image path to complete."
                    },
                    room,
                ),
                theme.style(Role::Muted),
            )),
            row(inner, hy),
        );
    }
    // Tab goes to each of them: in shorter words where there is no room for all, as on a phone.
    let mut buttons = Vec::new();
    for (set, remove) in [
        ("[Set picture]", "[Remove picture]"),
        ("[Set picture]", "[Remove]"),
        ("[Set]", "[Remove]"),
    ] {
        buttons = vec![(1, set), (2, remove), (3, "[Back]")];
        buttons.retain(|(slot, _)| has_avatar || *slot != 2);
        if buttons.iter().map(|(_, l)| width(l) + 1).sum::<usize>() <= room + 1 {
            break;
        }
    }
    draw_slot_buttons(
        frame,
        app,
        theme,
        row(inner, buttons_y),
        focus,
        busy,
        &buttons,
    );
    draw_subview_status(
        frame,
        theme,
        row(inner, inner.height - 1),
        info.busy,
        error.or(info.error.as_deref()),
        notice.or(info.notice.as_deref()),
        "Enter submits · Esc goes back",
    );
    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}

fn address_tag_text(entry: &crate::manage::AddressEntry) -> String {
    let mut tags = Vec::new();
    if entry.is_canonical {
        tags.push("main");
    }
    if entry.is_alt {
        tags.push("alt");
    }
    if entry.is_local {
        tags.push("local");
    }
    if tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tags.join("·"))
    }
}

fn address_pills(
    entry: &crate::manage::AddressEntry,
    idx: usize,
    own_hs: Option<&str>,
    short: bool,
) -> Vec<(&'static str, Click)> {
    let local_on_own_hs =
        entry.is_local && own_hs.is_none_or(|hs| entry.alias.ends_with(&format!(":{hs}")));
    let mut pills = Vec::new();
    if !entry.is_canonical {
        pills.push((
            if short { "[Main]" } else { "[Make main]" },
            Click::AddressMakeMain(idx),
        ));
        if !entry.is_alt {
            pills.push((
                if short { "[Publish]" } else { "[Publish alt]" },
                Click::AddressPublishAlt(idx),
            ));
        }
    }
    if entry.is_canonical || entry.is_alt {
        pills.push(("[Unpublish]", Click::AddressUnpublish(idx)));
    }
    if local_on_own_hs {
        pills.push((
            if short { "[Delete]" } else { "[Delete local]" },
            Click::AddressDeleteLocal(idx),
        ));
    }
    pills
}

pub(super) fn tight_pills_width(pills: &[(&str, Click)]) -> usize {
    if pills.is_empty() {
        0
    } else {
        pills.iter().map(|(l, _)| width(l)).sum::<usize>() + pills.len() - 1
    }
}

/// The end of the question before an address goes, by itself where the whole has no room.
pub(in crate::ui) const SHORT_CONFIRM: &str = "Del or click again to confirm.";

const SHORT_CONFIRM_TOUCH: &str = "Tap again to confirm.";

pub(in crate::ui) fn short_confirm(touch: bool) -> &'static str {
    if touch {
        SHORT_CONFIRM_TOUCH
    } else {
        SHORT_CONFIRM
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_addresses_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    guard: &mut RowGuard,
    input: &mut crate::lineedit::LineEdit,
    focus: usize,
    selected: &mut usize,
    error: Option<&str>,
    notice: Option<&str>,
) {
    let Some(rect) = info_rect(app, frame, area, 74, 12, 24) else {
        guard.hidden();
        return;
    };
    guard.drawn();
    let can_edit = info.setting_editable(RoomSetting::Addresses);
    let highlighted = guard.highlighted(*selected);
    let gone = highlighted.is_none()
        && (info.details.as_ref()).is_some_and(|details| !address_entries(details).is_empty());
    let choose = format!("{CHOOSE_ANOTHER} · Esc back");
    let footer = if gone {
        &choose
    } else if can_edit {
        if app.key_bar {
            "↑↓ list · Tab focus · Tap actions · Esc back"
        } else {
            "↑↓ list · Tab focus · m main · u unpublish · Del delete · Esc back"
        }
    } else {
        "↑↓ list · Read-only · Esc back"
    };
    let inner = popup(frame, app, area, rect, "Room addresses", footer);
    if inner.width < 18 || inner.height < 3 {
        return;
    }
    let asked = match app.question() {
        Some(About::Address(address)) => Some(address.clone()),
        _ => None,
    };
    let room = inner.width as usize;
    let busy = info.busy.is_some();
    let Some(details) = &info.details else {
        frame.render_widget(
            Line::from(Span::styled("Loading…", theme.style(Role::Muted))),
            row(inner, 0),
        );
        return;
    };
    let entries = address_entries(details);
    *selected = (*selected).min(entries.len().saturating_sub(1));
    let status_row = inner.height - 1;
    let main_text = details
        .canonical_alias
        .as_deref()
        .map_or_else(|| "none".to_owned(), sanitize_line);
    let draw_main = |frame: &mut Frame, y: u16| {
        crate::ui::draw_line(
            frame.buffer_mut(),
            row(inner, y),
            &Line::from(vec![
                Span::styled("Main address: ", theme.style(Role::Muted)),
                Span::styled(
                    truncate(&main_text, room.saturating_sub(14)),
                    theme.style(if details.canonical_alias.is_some() {
                        Role::Text
                    } else {
                        Role::Muted
                    }),
                ),
            ]),
        );
    };
    let mut buttons = vec![(1, "[Create local]"), (2, "[Publish alt]")];
    if details.canonical_alias.is_some() {
        buttons.push((3, "[Clear main]"));
    }
    let buttons_wide: usize =
        buttons.iter().map(|(_, l)| width(l)).sum::<usize>() + buttons.len().saturating_sub(1) * 2;
    if buttons_wide > room {
        buttons = vec![(1, "[Create]"), (2, "[Publish]")];
        if details.canonical_alias.is_some() {
            buttons.push((3, "[No main]"));
        }
    }
    let draw_addr_field =
        |frame: &mut Frame, app: &mut App, input: &mut crate::lineedit::LineEdit, y: u16| {
            let field_row = row(inner, y);
            let (at, input_rect) = field(
                frame,
                theme,
                field_row,
                "Address",
                input,
                false,
                !busy && focus == 0,
            );
            if !busy {
                app.hits
                    .add(field_row, HitId::InputLabel(InputTarget::RoomSettingAlias));
                app.hits
                    .add(input_rect, HitId::Input(InputTarget::RoomSettingAlias));
            }
            at
        };
    let short = short_confirm(app.key_bar);
    let confirm_full = asked.as_deref().map(|target| {
        if app.key_bar {
            format!("Delete local {target}? {short}")
        } else {
            format!("Delete local {target}? Press {short}")
        }
    });
    let confirm_line1 = |target: &str| {
        if room >= 15 {
            format!("Delete local {}?", truncate(target, room - 14))
        } else {
            truncate(&format!("Delete local {target}?"), room)
        }
    };
    let mut cursor = None;
    let mut confirm_status_text: Option<String> = None;
    let mut local_err_on_status = false;
    // Compute header row positions independent of what is asked so the list and its
    // action buttons never shift under the user's finger between the first and second tap.
    // The confirmation never covers the Address field, the action buttons, or the selected
    // row (with its inline/wrapped pills).
    let mut field_y = None;
    let mut buttons_y = None;
    let mut spacer_row = None;
    let mut heading_row = None;
    let mut y = 0u16;
    if can_edit && inner.height <= 6 {
        local_err_on_status = details.local_aliases_error.is_some();
        match inner.height {
            3 => {
                if entries.is_empty() {
                    field_y = Some(0);
                    buttons_y = Some(1);
                    cursor = draw_addr_field(frame, app, input, 0);
                    draw_slot_buttons(frame, app, theme, row(inner, 1), focus, busy, &buttons);
                    y = 2;
                } else if focus == 0 {
                    field_y = Some(0);
                    cursor = draw_addr_field(frame, app, input, 0);
                    y = 1;
                } else {
                    buttons_y = Some(0);
                    draw_slot_buttons(frame, app, theme, row(inner, 0), focus, busy, &buttons);
                    y = 1;
                }
            }
            4 | 5 => {
                field_y = Some(0);
                buttons_y = Some(1);
                cursor = draw_addr_field(frame, app, input, 0);
                draw_slot_buttons(frame, app, theme, row(inner, 1), focus, busy, &buttons);
                y = 2;
            }
            _ => {
                draw_main(frame, 0);
                field_y = Some(1);
                buttons_y = Some(2);
                cursor = draw_addr_field(frame, app, input, 1);
                draw_slot_buttons(frame, app, theme, row(inner, 2), focus, busy, &buttons);
                y = 3;
            }
        }
    } else if !can_edit && inner.height == 3 {
        local_err_on_status = details.local_aliases_error.is_some();
        draw_main(frame, 0);
        y = 1;
    } else {
        draw_main(frame, y);
        y += 1;
        if let Some(err) = &details.local_aliases_error {
            if y + 1 < status_row {
                frame.render_widget(
                    Line::from(Span::styled(truncate(err, room), theme.style(Role::Error))),
                    row(inner, y),
                );
                y += 1;
            } else {
                local_err_on_status = true;
            }
        }
        if can_edit {
            field_y = Some(y);
            cursor = draw_addr_field(frame, app, input, y);
            y += 1;
            buttons_y = Some(y);
            draw_slot_buttons(frame, app, theme, row(inner, y), focus, busy, &buttons);
            y += 1;
        }
        // Keep at least one entry row: drop the blank spacer and/or heading when tight.
        if status_row.saturating_sub(y) >= 3 {
            spacer_row = Some(y);
            y += 1;
        }
        if status_row.saturating_sub(y) >= 2 {
            heading_row = Some(y);
            y += 1;
        }
    }

    if let Some(y) = buttons_y {
        // One of them takes the main address away, which is the first of the list.
        guard.row_at(row(inner, y), 0);
    }
    let list_top = y;
    let avail = status_row.saturating_sub(list_top) as usize;
    let own_hs = details.own_homeserver.as_deref();
    let sel_pills =
        if !entries.is_empty() && avail > 0 && can_edit && !busy && highlighted.is_some() {
            address_pills(&entries[*selected], *selected, own_hs, false)
        } else {
            Vec::new()
        };
    let sel_pills_w: usize = sel_pills.iter().map(|(l, _)| width(l) + 1).sum();
    let inline_ok = if !entries.is_empty() && avail > 0 {
        let sel_tag_text = address_tag_text(&entries[*selected]);
        let need_alias = width(&entries[*selected].alias).min(16);
        sel_pills.is_empty() || 2 + need_alias + width(&sel_tag_text) + sel_pills_w <= room
    } else {
        true
    };
    let extra_row = !inline_ok && avail >= 2;
    let visible = if extra_row {
        avail.saturating_sub(1)
    } else {
        avail
    };
    let skip = (*selected + 1).saturating_sub(visible);
    let selected_row_span: Option<(u16, u16)> = if !entries.is_empty() && avail > 0 {
        selected.checked_sub(skip).and_then(|offset| {
            (offset < visible).then(|| {
                let start = list_top + offset as u16;
                (start, start + u16::from(extra_row))
            })
        })
    } else {
        None
    };

    let confirm_style = theme.style(Role::Error).add_modifier(Modifier::BOLD);
    let short_lines = wrap_at_spaces(short, room);
    let mut heading_drawn = false;
    let mut wrapped_confirm: Option<std::ops::Range<u16>> = None;
    if let (Some(target), Some(full)) = (asked.as_deref(), confirm_full.as_deref()) {
        let mut in_full = true;
        if width(full) <= room {
            match (spacer_row, heading_row) {
                (Some(sy), _) => {
                    frame.render_widget(
                        Line::from(Span::styled(full.to_owned(), confirm_style)),
                        row(inner, sy),
                    );
                }
                (None, Some(hy)) => {
                    frame.render_widget(
                        Line::from(Span::styled(full.to_owned(), confirm_style)),
                        row(inner, hy),
                    );
                    heading_drawn = true;
                }
                (None, None) => {
                    confirm_status_text = Some(full.to_owned());
                }
            }
        } else if short_lines.len() <= 1 {
            match (spacer_row, heading_row) {
                (Some(sy), Some(hy)) => {
                    frame.render_widget(
                        Line::from(Span::styled(confirm_line1(target), confirm_style)),
                        row(inner, sy),
                    );
                    frame.render_widget(
                        Line::from(Span::styled(truncate(short, room), confirm_style)),
                        row(inner, hy),
                    );
                    heading_drawn = true;
                }
                (None, Some(hy)) => {
                    frame.render_widget(
                        Line::from(Span::styled(confirm_line1(target), confirm_style)),
                        row(inner, hy),
                    );
                    confirm_status_text = Some(truncate(short, room));
                    heading_drawn = true;
                }
                _ => {
                    confirm_status_text = Some(truncate(short, room));
                }
            }
        } else {
            let need = u16::try_from(short_lines.len()).unwrap_or(u16::MAX);
            let span = if let (Some(sy), Some(hy)) = (spacer_row, heading_row)
                && need == 2
                && hy == sy + 1
            {
                Some(sy..sy + 2)
            } else {
                let first_interactive = match (field_y, buttons_y) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => inner.height,
                };
                let after_header = match (field_y, buttons_y) {
                    (Some(a), Some(b)) => a.max(b) + 1,
                    (Some(a), None) | (None, Some(a)) => a + 1,
                    (None, None) => 0,
                };
                let (sel_start, below_sel) = match selected_row_span {
                    Some((s, e)) => (s, e + 1),
                    None => (inner.height, after_header),
                };
                // Prefer free rows below the selected entry (anchored to the bottom), then
                // between header and selected entry, then non-interactive rows above header.
                if inner.height.saturating_sub(below_sel) >= need {
                    Some(inner.height - need..inner.height)
                } else if sel_start.saturating_sub(after_header) >= need {
                    Some(after_header..after_header + need)
                } else if first_interactive >= need {
                    Some(0..need)
                } else {
                    None
                }
            };
            if let Some(span) = span {
                if heading_row.is_some_and(|hy| span.contains(&hy)) {
                    heading_drawn = true;
                }
                if !span.contains(&status_row) {
                    confirm_status_text = Some(confirm_line1(target));
                }
                wrapped_confirm = Some(span);
            } else {
                // `SHORT_CONFIRM` cannot fit without covering the field, buttons, or
                // confirmed row.
                in_full = false;
            }
        }
        if in_full {
            app.question_is_shown();
        }
    }
    if let Some(hy) = heading_row
        && !heading_drawn
    {
        frame.render_widget(
            Line::from(Span::styled(
                "Published & local addresses",
                theme.style(Role::SidebarSection),
            )),
            row(inner, hy),
        );
    }

    if entries.is_empty() && avail > 0 {
        if !wrapped_confirm
            .as_ref()
            .is_some_and(|span| span.contains(&y))
        {
            frame.render_widget(
                Line::from(Span::styled(
                    "  No published or local addresses yet.",
                    theme.style(Role::Muted),
                )),
                row(inner, y),
            );
        }
    } else if avail > 0 {
        for (idx, entry) in entries.iter().enumerate().skip(skip).take(visible) {
            let r = row(inner, y);
            let is_sel = Some(idx) == highlighted;
            if !is_sel
                && wrapped_confirm
                    .as_ref()
                    .is_some_and(|span| span.contains(&y))
            {
                y += 1;
                continue;
            }
            guard.row_at(r, idx);
            let row_hit = hit(Click::AddressRow(idx));
            let tag_text = address_tag_text(entry);
            let inline_pills = if is_sel && inline_ok {
                sel_pills.as_slice()
            } else {
                &[]
            };
            let pills_w = if inline_pills.is_empty() {
                0
            } else {
                sel_pills_w
            };
            let alias_room = (r.width as usize).saturating_sub(2 + width(&tag_text) + pills_w);
            let line_style = if is_sel {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Text)
            };
            let marker = if is_sel { "› " } else { "  " };
            crate::ui::draw_line(
                frame.buffer_mut(),
                r,
                &Line::from(vec![
                    Span::styled(marker, theme.style(Role::TitleFocused)),
                    Span::styled(truncate(&entry.alias, alias_room), line_style),
                    Span::styled(tag_text, theme.style(Role::Muted)),
                ]),
            );
            if !busy {
                app.hits.add(r, row_hit);
                if !inline_pills.is_empty() {
                    draw_pill_buttons(frame, app, theme, r, pills_w, inline_pills);
                }
            }
            y += 1;
            if is_sel && extra_row {
                let btn_r = row(inner, y);
                guard.row_at(btn_r, idx);
                let short_pills = address_pills(entry, idx, own_hs, true);
                let (pills, pill_rect) = if 2 + tight_pills_width(&sel_pills) <= room {
                    (
                        sel_pills.as_slice(),
                        Rect::new(btn_r.x + 2, btn_r.y, btn_r.width.saturating_sub(2), 1),
                    )
                } else if 2 + tight_pills_width(&short_pills) <= room {
                    (
                        short_pills.as_slice(),
                        Rect::new(btn_r.x + 2, btn_r.y, btn_r.width.saturating_sub(2), 1),
                    )
                } else {
                    (short_pills.as_slice(), btn_r)
                };
                draw_pill_buttons(
                    frame,
                    app,
                    theme,
                    pill_rect,
                    pill_rect.width as usize,
                    pills,
                );
                y += 1;
            }
        }
    }

    let status_covered = wrapped_confirm
        .as_ref()
        .is_some_and(|span| span.contains(&status_row));
    if let Some(span) = wrapped_confirm {
        for (line, y_rel) in short_lines.iter().zip(span) {
            let r = row(inner, y_rel);
            frame.render_widget(
                Line::from(Span::styled(" ".repeat(r.width as usize), confirm_style)),
                r,
            );
            frame.render_widget(Line::from(Span::styled(line.as_str(), confirm_style)), r);
        }
    }
    if status_covered {
        // The wrapped confirmation already occupies `status_row`.
    } else if let Some(msg) = confirm_status_text
        && info.busy.is_none()
    {
        frame.render_widget(
            Line::from(Span::styled(msg, confirm_style)),
            row(inner, status_row),
        );
    } else if local_err_on_status
        && info.busy.is_none()
        && error.or(info.error.as_deref()).is_none()
        && notice.or(info.notice.as_deref()).is_none()
        && let Some(err) = details.local_aliases_error.as_deref()
    {
        frame.render_widget(
            Line::from(Span::styled(truncate(err, room), theme.style(Role::Error))),
            row(inner, status_row),
        );
    } else {
        draw_subview_status(
            frame,
            theme,
            row(inner, status_row),
            info.busy,
            error.or(info.error.as_deref()),
            notice.or(info.notice.as_deref()),
            if gone {
                "That address is gone."
            } else if can_edit {
                "Use #name (your homeserver) or #name:server."
            } else {
                "Read-only: you do not have permission to edit room addresses."
            },
        );
    }
    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_permissions_subview(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    info: &InfoPopup,
    draft: &crate::matrix::PermissionsEdit,
    selected: usize,
    error: Option<&str>,
) {
    let Some(rect) = centered(area, 74, 15) else {
        return;
    };
    let editable = info.setting_editable(RoomSetting::Permissions);
    let footer = if editable {
        "↑↓ row · ←→ level (0 / 50 / 100) · Enter save · Esc back"
    } else {
        "Read-only · Esc back"
    };
    let inner = popup(frame, app, area, rect, "Room permissions", footer);
    if inner.width < 20 || inner.height < 3 {
        return;
    }
    let room = inner.width as usize;
    let busy = info.busy.is_some();
    let Some(details) = &info.details else {
        frame.render_widget(
            Line::from(Span::styled("Loading…", theme.style(Role::Muted))),
            row(inner, 0),
        );
        return;
    };
    let live_err = if editable {
        validate_permissions_draft(details, draft).err()
    } else {
        None
    };
    let status_row = inner.height - 1;
    let full_needed = 2 + PermAction::ALL.len() as u16 + 3;
    let (show_banner, list_y, avail, skip, btn_y) = if inner.height >= full_needed {
        (
            true,
            2u16,
            PermAction::ALL.len(),
            0usize,
            2 + PermAction::ALL.len() as u16 + 1,
        )
    } else {
        let btn_y = status_row - 1;
        let show_banner = btn_y >= 3;
        let list_y = u16::from(show_banner);
        let avail = usize::from(btn_y.saturating_sub(list_y));
        let sel_row = selected.min(PermAction::ALL.len().saturating_sub(1));
        let skip = (sel_row + 1).saturating_sub(avail);
        (show_banner, list_y, avail, skip, btn_y)
    };

    if show_banner {
        let (banner, banner_role) = if !editable {
            (
                "Read-only: you do not have permission to edit room permissions.".to_owned(),
                Role::Muted,
            )
        } else if details.own_is_creator {
            (
                "You hold creator infinite power in this room.".to_owned(),
                Role::StatusOk,
            )
        } else {
            (
                format!(
                    "Your power level: {} · edits cannot exceed it or lock you out.",
                    details.own_power_level
                ),
                Role::Muted,
            )
        };
        frame.render_widget(
            Line::from(Span::styled(fit(&banner, room), theme.style(banner_role))),
            row(inner, 0),
        );
    }

    for (offset, (row_idx, action)) in PermAction::ALL
        .iter()
        .enumerate()
        .skip(skip)
        .take(avail)
        .enumerate()
    {
        let r = row(inner, list_y + offset as u16);
        let is_sel = selected == row_idx;
        let val = action.get(&draft.next);
        let mut x = r.x;
        let marker = if is_sel { "› " } else { "  " };
        let label = format!("{:<17}", action.label());
        crate::ui::draw_line(
            frame.buffer_mut(),
            Rect::new(x, r.y, r.width.min(19), 1),
            &Line::from(vec![
                Span::styled(marker, theme.style(Role::TitleFocused)),
                Span::styled(
                    label,
                    theme.style(if is_sel {
                        Role::TitleFocused
                    } else {
                        Role::Text
                    }),
                ),
            ]),
        );
        x += 19;
        for &(level, level_label) in &PermAction::LEVELS {
            let pill = format!("[{level_label}]");
            let pw = width(&pill) as u16;
            if x + pw > r.right() {
                break;
            }
            let pr = Rect::new(x, r.y, pw, 1);
            let hit_id = hit(Click::PermSet(row_idx, level));
            let active = val == level;
            let role = if active && editable {
                Role::Pill
            } else if active {
                Role::TitleFocused
            } else if editable {
                Role::StatusKey
            } else {
                Role::Muted
            };
            frame.render_widget(Line::from(Span::styled(pill, theme.style(role))), pr);
            if editable && !busy {
                app.hits.add(pr, hit_id);
            }
            x += pw + 1;
        }
        if !PermAction::LEVELS.iter().any(|(l, _)| *l == val) && x + 6 <= r.right() {
            let custom = format!("({val})");
            let cw = width(&custom) as u16;
            frame.render_widget(
                Line::from(Span::styled(custom, theme.style(Role::Muted))),
                Rect::new(x, r.y, cw.min(r.right() - x), 1),
            );
        }
    }

    let btn_row = row(inner, btn_y);
    let mut buttons = Vec::new();
    let btn_focus = if selected >= PermAction::ALL.len() {
        selected - PermAction::ALL.len()
    } else {
        usize::MAX
    };
    if editable {
        buttons.push((0, "[Save]"));
        buttons.push((1, "[Back]"));
    } else {
        buttons.push((1, "[Back]"));
    }
    draw_slot_buttons(frame, app, theme, btn_row, btn_focus, busy, &buttons);

    draw_subview_status(
        frame,
        theme,
        row(inner, status_row),
        info.busy,
        error.or(live_err.as_deref()).or(info.error.as_deref()),
        info.notice.as_deref(),
        if editable {
            "Pick Default (0), Moderator (50), or Admin (100), then Save."
        } else {
            "Read-only view of the room's action power levels."
        },
    );
}

#[cfg(test)]
mod tests;
